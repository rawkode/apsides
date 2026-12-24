//! Separate trusted discovery from unprivileged source compilation.
pub(crate) mod activation;
mod admission;
mod archive;
mod compile;
mod diagnosis;
mod discovery;
mod exchange;
mod journal;
mod protected;

use crate::{
    Result,
    cli::fleet::{Action, Inputs},
    report,
};
use fleet::catalog::{Catalog, Platform, Resolution, Snapshots};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs,
    io::Read as _,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

fn now() -> Result<i64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_secs()
        .try_into()?)
}

fn bytes(path: &Path, limit: usize) -> Result<Vec<u8>> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err("expected a regular file".into());
    }
    let mut buf = Vec::new();
    fs::File::open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut buf)?;
    if buf.len() > limit {
        return Err("input exceeds size limit".into());
    }
    Ok(buf)
}

fn document<T: DeserializeOwned + Serialize>(path: &Path, kind: &'static str) -> Result<T> {
    const LIMIT: usize = 8 * 1024 * 1024;
    Ok(fleet::decode(
        std::str::from_utf8(&bytes(path, LIMIT)?)?,
        LIMIT,
        kind,
    )?)
}

fn resolve(inputs: &Inputs) -> Result<Resolution> {
    let platform: Platform = document(&inputs.platform, "platform")?;
    let catalog: Catalog = document(&inputs.catalog, "catalog")?;
    resolve_catalog(&platform, &catalog, &inputs.snapshots)
}

fn resolve_catalog(platform: &Platform, catalog: &Catalog, folder: &Path) -> Result<Resolution> {
    platform.validate(now()?)?;
    let mut snapshots = Snapshots::new();
    for name in platform.clusters.keys() {
        let path = folder.join(format!("{name}.json"));
        snapshots.insert(
            name.clone(),
            document(&path, "signed cluster snapshot")
                .map_err(|_| format!("missing or invalid signed snapshot for {name}"))?,
        );
    }
    Ok(catalog.resolve(platform, &snapshots, now()?)?)
}

/// # Errors
/// Refuses invalid or stale discovery evidence and mismatched compiled targets.
pub fn command(action: &Action) -> Result<()> {
    match action {
        Action::Admission { config } => {
            tokio::runtime::Runtime::new()?.block_on(admission::run(config))
        }
        Action::AttestPlacement(args) => report::emit(&discovery::attest_placement(args)?),
        Action::Preflight { context } => activation::preflight(context),
        Action::Deploy {
            context,
            placement_digest,
            retention_digest,
        } => report::emit(&tokio::runtime::Runtime::new()?.block_on(activation::run(
            context,
            placement_digest.as_deref().zip(retention_digest.as_deref()),
        ))?),
        Action::Transition(arguments) => protected::command(arguments),
        Action::Inbox(lane) => journal::inbox(lane),
        Action::Waves(lane) => journal::waves(lane),
        Action::Fence(lane) => journal::fence(lane),
        Action::AuditWaves(store) => journal::audit(store),
        Action::ProposeCheckpoint(store) => journal::proposal(store),
        Action::Inspect { object } => report::emit(&discovery::inspect(object)?),
        Action::Capture {
            reader,
            signing_key,
        } => {
            let runtime = tokio::runtime::Runtime::new()?;
            report::emit(&runtime.block_on(discovery::capture(reader, signing_key))?)
        }
        Action::Project {
            reader,
            target,
            signing_key,
        } => report::emit(
            &tokio::runtime::Runtime::new()?.block_on(discovery::projection(
                reader,
                target,
                Some(signing_key),
            ))?,
        ),
        Action::Verify { reader, target } => report::emit(
            &tokio::runtime::Runtime::new()?
                .block_on(discovery::projection(reader, target, None))?,
        ),
        Action::Resolve(inputs) => report::emit(&resolve(inputs)?),
        Action::Archive(args) => report::emit(&archive::create(args)?),
        Action::Restore(args) => report::emit(&archive::restore(args)?),
        Action::Diagnose { inputs, store } => report::emit(&diagnosis::inspect(inputs, store)?),
        Action::Triage { inputs, previous } => {
            let previous: Resolution = document(previous, "previous plan")?;
            let current = resolve(inputs)?;
            let changes=current.targets.iter().filter(|(id,new)|previous.targets.get(*id)!=Some(*new))
                .map(|(id,new)|serde_json::json!({"target":id,"before":previous.targets.get(id),"after":new}))
                .collect::<Vec<_>>();
            let retirement = previous
                .targets
                .keys()
                .filter(|id| !current.targets.contains_key(*id))
                .collect::<Vec<_>>();
            report::emit(
                &serde_json::json!({"planChanged":current!=previous, "changes":changes,
                "retirementReviewRequired":retirement,"previousDigest":compiler_core::digest(&previous)?,
                "currentDigest":compiler_core::digest(&current)?}),
            )
        }
        Action::Compile {
            plan,
            target,
            source,
            output,
        } => compile::command(plan, target, source, output),
    }
}
