//! Content-addressed rollback storage. No signing keys, credentials, live
//! projections, checkpoints or authorization documents belong in a backup.
mod store;

use super::{bytes, compile, document, now, resolve_catalog};
use crate::{
    Result,
    cli::fleet::{Archive, Restore},
};
use compiler_core::{canonical_bytes, derive_surface, digest};
use fleet::{
    catalog::{Catalog, Platform, Resolved, Source},
    retention::{Artifact, Pin, Reference},
    signature::Signed,
    waves::Policy,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, path::Path};
use store::{Store, hash, write};

const MAX_INDEX: usize = 8 * 1024 * 1024;
const LOCK: &str = "apsides.lock.json";
type Files = BTreeMap<String, String>;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Release {
    artifact: Artifact,
    files: Files,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    catalog: Catalog,
    selected: Resolved,
    entry: String,
    source: Files,
    #[serde(skip_serializing_if = "Option::is_none")]
    release: Option<Release>,
}

fn application(catalog: &Catalog) -> Result<&Source> {
    catalog
        .sources
        .get("application")
        .ok_or_else(|| "application source missing".into())
}

fn verify_release(
    root: &Path,
    policy: &Path,
    selected: &Resolved,
    app: &Source,
) -> Result<Release> {
    if !fs::symlink_metadata(root)?.is_dir() {
        return Err("expected a regular release directory".into());
    }
    platform::install_rustls_ring_provider()?;
    let trust: release::TrustPolicy = document(policy, "release trust policy")?;
    let candidate =
        tokio::runtime::Runtime::new()?.block_on(release::verify_candidate(root, &trust))?;
    let manifest = candidate.manifest();
    if manifest.source.repository != format!("https://github.com/{}", app.repository)
        || manifest.source.commit != app.revision
    {
        return Err("archived release has a different source".into());
    }
    let compiled = candidate.compiled();
    selected.check(compiled)?;
    compile::check_provenance(
        compiled,
        &app.lock_digest,
        root,
        Some(&manifest.source.inputs_digest),
    )?;
    let mut files = manifest.files.clone();
    if files
        .insert("release.json".into(), candidate.release_digest().into())
        .is_some()
        || files
            .insert(
                release::PROVENANCE_BUNDLE.into(),
                candidate.provenance_digest().into(),
            )
            .is_some()
    {
        return Err("release has reserved payload names".into());
    }
    Ok(Release {
        artifact: Artifact {
            release_digest: candidate.release_digest().into(),
            trust_policy_digest: candidate.trust_policy_digest().into(),
            provenance_digest: candidate.provenance_digest().into(),
            ir_digest: compiled.ir_digest.clone(),
            surface_digest: digest(&derive_surface(compiled))?,
        },
        files,
    })
}

impl Manifest {
    fn reference(&self) -> Result<Reference> {
        let selected = &self.selected;
        Ok(Reference {
            manifest_digest: digest(self)?,
            target: selected.input.id.clone(),
            candidate_digest: selected.candidate_digest.clone(),
            input_digest: selected.input_digest.clone(),
            enrollment_digest: selected.enrollment_digest.clone(),
            sources_digest: digest(&self.catalog.sources)?,
            image: selected.input.image.clone(),
            artifact: self.release.as_ref().map(|r| r.artifact.clone()),
        })
    }

    fn recover_source(&self, store: &Store, root: &Path) -> Result<()> {
        if !(2..=128).contains(&self.source.len()) {
            return Err("invalid rollback source count".into());
        }
        for (name, address) in &self.source {
            write(root, name, &store.get(address, 1024 * 1024)?)?;
        }
        let app = application(&self.catalog)?;
        let mut count = 1; // The canonical lock is checked separately by locked_source.
        compile::locked_source(
            &store::path(root, &self.entry)?,
            &app.lock_digest,
            |_, _| {
                count += 1;
                Ok(())
            },
        )?;
        if count != self.source.len() {
            return Err("unexpected rollback source files".into());
        }
        Ok(())
    }

    fn recover_release(&self, store: &Store, root: &Path, policy: Option<&Path>) -> Result<()> {
        match (&self.release, policy) {
            (None, None) => Ok(()),
            (Some(release), Some(trust)) if release.files.len() <= 130 => {
                for (name, address) in &release.files {
                    let limit = release::payload_limit(name).try_into()?;
                    write(root, name, &store.get(address, limit)?)?;
                }
                let verified =
                    verify_release(root, trust, &self.selected, application(&self.catalog)?)?;
                if verified.files != release.files || verified.artifact != release.artifact {
                    return Err(
                        "restored release or current trust differs from retained evidence".into(),
                    );
                }
                Ok(())
            }
            _ => Err("rollback release requires the matching external trust policy".into()),
        }
    }
}

pub(super) fn create(args: &Archive) -> Result<Reference> {
    let store = Store::open(&args.store)?;
    let platform: Platform = document(&args.inputs.platform, "platform")?;
    let catalog: Catalog = document(&args.inputs.catalog, "catalog")?;
    let plan = resolve_catalog(&platform, &catalog, &args.inputs.snapshots)?;
    let selected = plan.checked_target(&args.target)?;
    let app = application(&catalog)?;
    let mut source = Files::new();
    let lock = compile::locked_source(&args.source, &app.lock_digest, |name, data| {
        store::path(Path::new("source"), name)?;
        let address = hash(data);
        store.put(data, &address)?;
        source.insert(name.into(), address);
        Ok(())
    })?;
    let raw = format!("{}\n", serde_json::to_string_pretty(&lock)?);
    store.put(raw.as_bytes(), &app.lock_digest)?;
    source.insert(LOCK.into(), app.lock_digest.clone());
    let release = match (args.release.as_deref(), args.trust_policy.as_deref()) {
        (None, None) => None,
        (Some(folder), Some(policy)) => {
            let release = verify_release(folder, policy, selected, app)?;
            let root = folder.canonicalize()?;
            for (name, address) in &release.files {
                let path = store::path(&root, name)?;
                if path.canonicalize()? != path {
                    return Err("rollback release contains links".into());
                }
                let data = bytes(&path, release::payload_limit(name).try_into()?)?;
                store.put(&data, address)?;
            }
            Some(release)
        }
        _ => return Err("archive needs both a release and its trust policy".into()),
    };
    let index = Manifest {
        schema_version: 1,
        catalog,
        selected: selected.clone(),
        entry: lock.entry,
        source,
        release,
    };
    let reference = index.reference()?;
    let raw = canonical_bytes(&index)?;
    if raw.len() > MAX_INDEX {
        return Err("rollback index too large".into());
    }
    store.flush()?;
    store.put(&raw, &reference.manifest_digest)?;
    store.flush()?;
    Ok(reference)
}

fn selected_catalog(args: &Restore, index: &Manifest) -> Result<Catalog> {
    let (Some(path), Some(approved)) = (&args.catalog, &args.catalog_digest) else {
        if args.catalog.is_some() || args.catalog_digest.is_some() || args.for_rebuild {
            return Err("a reviewed catalog and digest are required".into());
        }
        return Ok(index.catalog.clone());
    };
    let catalog: Catalog = document(path, "reviewed rollback catalog")?;
    if digest(&catalog)? != *approved {
        return Err("reviewed catalog digest mismatch".into());
    }
    if catalog.application != index.catalog.application
        || catalog.sources != index.catalog.sources
        || catalog.image != index.catalog.image
    {
        return Err("rollback catalog changed the archived source vector or image".into());
    }
    Ok(catalog)
}

fn same_destination(old: &Resolved, new: &Resolved) -> bool {
    let before = &old.input.profile;
    let after = &new.input.profile;
    old.stage == new.stage
        && old.candidate_digest == new.candidate_digest
        && old.requires == new.requires
        && old.preview == new.preview
        && before.target == after.target
        && before.domain == after.domain
        && before.cluster_binding == after.cluster_binding
        && before.namespace == after.namespace
        && before.namespace_uid == after.namespace_uid
}

pub(super) fn restore(args: &Restore) -> Result<serde_json::Value> {
    store::fresh(&args.output)?;
    let policy: Policy = document(&args.policy, "delivery policy")?;
    let pin: Signed<Pin> = document(&args.pin, "retention receipt")?;
    let reference = pin.archive(&policy, &args.target, now()?)?;
    if reference.manifest_digest != args.manifest_digest {
        return Err("rollback request differs from retained archive".into());
    }
    let store = Store::open(&args.store)?;
    let raw = store.get(&args.manifest_digest, MAX_INDEX)?;
    let index: Manifest = fleet::decode(std::str::from_utf8(&raw)?, MAX_INDEX, "rollback index")?;
    if index.schema_version != 1 || &index.reference()? != reference {
        return Err("rollback archive differs from custody evidence".into());
    }

    let parent = args
        .output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let tmp = tempfile::tempdir_in(parent)?;
    let root = tmp.path();
    index.recover_source(&store, &root.join("source"))?;
    if !args.for_rebuild {
        index.recover_release(&store, &root.join("release"), args.trust_policy.as_deref())?;
    }

    // Re-resolve after the expensive checks. Current trust and snapshots
    // must come from outside storage. Peer-only plan changes are allowed.
    let platform: Platform = document(&args.platform, "platform")?;
    policy.check_custody(&platform)?;
    let catalog = selected_catalog(args, &index)?;
    let plan = resolve_catalog(&platform, &catalog, &args.snapshots)?;
    let selected = plan.checked_target(&args.target)?;
    if !same_destination(&index.selected, selected)
        || (!args.for_rebuild && selected != &index.selected)
    {
        return Err("current enrollment or target differs from retained input".into());
    }
    let result = serde_json::json!({
        "archive": reference, "forRebuild": args.for_rebuild,
        "releaseRestored": index.release.is_some() && !args.for_rebuild,
        "resolutionDigest": digest(&plan)?,
    });
    write(root, "catalog.json", &canonical_bytes(&catalog)?)?;
    write(root, "resolution.json", &canonical_bytes(&plan)?)?;
    pin.archive(&policy, &args.target, now()?)?;
    store::fresh(&args.output)?;
    fs::rename(root, &args.output)?;
    Ok(result)
}
