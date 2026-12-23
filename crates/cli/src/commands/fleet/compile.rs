//! Augment only the declared, hash-checked source snapshot in a fresh directory.

use super::{bytes, document};
use crate::{Result, cli::Mode, commands::compile, report, source};
use compiler_core::{BuildInput, derive_surface, digest};
use fleet::{
    catalog::{Resolution, Target},
    target::MODULE,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest as _, Sha256};
use std::{
    fs,
    io::Write as _,
    path::{Path, PathBuf},
};

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Lock {
    pub(super) entry: String,
    inputs: Vec<BuildInput>,
    schema_version: String,
}

fn write(path: &Path, data: &[u8]) -> Result<()> {
    fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)?
        .write_all(data)?;
    Ok(())
}

fn declared(root: &Path, name: &str) -> Result<PathBuf> {
    let path = root.join(name);
    if name.is_empty()
        || name.len() > 512
        || !name.is_ascii()
        || name.split('/').any(|p| matches!(p, "" | "." | ".."))
        || name.contains(['\\', '?', '#'])
        || name == MODULE
        || !(name.ends_with(".values.json")
            || matches!(
                path.extension().and_then(|ext| ext.to_str()),
                Some("ts" | "tsx" | "js" | "mjs")
            ))
        || fs::canonicalize(&path)? != path
    {
        return Err("invalid, reserved or symlinked source path".into());
    }
    Ok(path)
}

/// Visit exactly the hash-checked modules. Both the compiler and the
/// rollback custodian must accept the same canonical, complete closure.
pub(super) fn locked_source(
    source: &Path,
    lock_digest: &str,
    mut visit: impl FnMut(&str, &[u8]) -> Result<()>,
) -> Result<Lock> {
    if !fs::symlink_metadata(source)?.is_file() {
        return Err("expected a regular source entry".into());
    }
    let source = source.canonicalize()?;
    let root = source.parent().ok_or("missing source root")?;
    let raw = bytes(&root.join("apsides.lock.json"), 128 * 1024)?;
    if format!("sha256:{:x}", Sha256::digest(&raw)) != lock_digest {
        return Err("source lock differs from the catalog pin".into());
    }
    let lock: Lock = fleet::decode(std::str::from_utf8(&raw)?, 128 * 1024, "source lock")?;
    if lock.schema_version != "apsides.dev/source-lock/v1"
        || Path::new(&lock.entry).extension().and_then(|e| e.to_str()) != Some("tsx")
        || declared(root, &lock.entry)? != source
        || !(1..128).contains(&lock.inputs.len())
        || !lock.inputs.iter().any(|i| i.path == lock.entry)
        || !lock.inputs.windows(2).all(|w| w[0].path < w[1].path)
        || format!("{}\n", serde_json::to_string_pretty(&lock)?).as_bytes() != raw
    {
        return Err("expected a canonical source lock with room for a target module".into());
    }
    for input in &lock.inputs {
        let data = bytes(&declared(root, &input.path)?, 1024 * 1024)?;
        if format!("{:x}", Sha256::digest(&data)) != input.sha256 {
            return Err("source module differs from lock".into());
        }
        visit(&input.path, &data)?;
    }
    Ok(lock)
}

fn prepare(
    source: &Path,
    destination: &Path,
    target: &Target,
    lock_digest: &str,
) -> Result<PathBuf> {
    fs::create_dir(destination)?;
    let mut lock = locked_source(source, lock_digest, |name, data| {
        let path = destination.join(name);
        fs::create_dir_all(path.parent().ok_or("missing module parent")?)?;
        write(&path, data)
    })?;
    write(&destination.join(MODULE), target.module()?.as_bytes())?;
    lock.inputs.push(BuildInput {
        path: MODULE.into(),
        sha256: target.module_hash()?,
    });
    lock.inputs.sort_by(|a, b| a.path.cmp(&b.path));
    write(
        &destination.join("apsides.lock.json"),
        format!("{}\n", serde_json::to_string_pretty(&lock)?).as_bytes(),
    )?;
    Ok(destination.join(lock.entry))
}

pub(super) fn command(plan: &Path, id: &str, source: &Path, output: &Path) -> Result<()> {
    let resolution: Resolution = document(plan, "resolution")?;
    let selected = resolution.checked_target(id)?;
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir(output)?;
    let lock_digest = &resolution
        .sources
        .get("application")
        .ok_or("application source missing")?
        .lock_digest;
    let entry = prepare(source, &output.join("source"), &selected.input, lock_digest)?;
    let artifact = output.join("artifact");
    let stage = compile::stage_source(&entry, &artifact, false)?;
    let compiled = source::plan(&stage, Mode::Production)?;
    selected.check(&compiled)?;
    check_provenance(&compiled, lock_digest, &stage, None)?;
    compile::emit(&compiled, &artifact, &stage)?;
    let review = json!({
        "schemaVersion":"apsides.dev/fleet-review/v1","target":id,"planDigest":digest(&resolution)?,
        "inputDigest":selected.input_digest,"candidateDigest":selected.candidate_digest, "sourceLockDigest":lock_digest,
        "irDigest":compiled.ir_digest,"surfaceDigest":digest(&derive_surface(&compiled))?,
        "route":selected.route,"requires":selected.requires,"productionReady":false
    });
    write(
        &output.join("review.json"),
        &serde_json::to_vec_pretty(&review)?,
    )?;
    report::emit(&review)
}

/// The signed build record fixes which TSX file was executed. The IR alone
/// only lists the set of reachable files.
pub(super) fn check_provenance(
    plan: &compiler_core::CompiledPlan,
    pin: &str,
    root: &Path,
    signed_inputs: Option<&str>,
) -> Result<()> {
    const LIMIT: usize = 8 * 1024 * 1024;
    let raw = bytes(&root.join("build-inputs.json"), LIMIT)?;
    let build =
        compiler_core::parse_bounded(std::str::from_utf8(&raw)?, LIMIT, "build-inputs.json")?;
    if let Some(expected) = signed_inputs
        && digest(&build)? != expected
    {
        return Err("release build record changed".into());
    }
    check_inputs(&plan.ir.provenance.inputs, pin, &build)
}

fn lock_hash(entry: &str, inputs: Vec<BuildInput>) -> Result<String> {
    let lock = Lock {
        entry: entry.into(),
        inputs,
        schema_version: "apsides.dev/source-lock/v1".into(),
    };
    let raw = format!("{}\n", serde_json::to_string_pretty(&lock)?);
    Ok(format!("{:x}", Sha256::digest(raw.as_bytes())))
}

fn check_inputs(inputs: &[BuildInput], pin: &str, build: &serde_json::Value) -> Result<()> {
    let entry = build["entry"].as_str().ok_or("missing build entry")?;
    if !(2..=128).contains(&inputs.len())
        || !inputs.windows(2).all(|pair| pair[0].path < pair[1].path)
        || !inputs.iter().any(|i| i.path == MODULE)
        || Path::new(entry).extension().and_then(|e| e.to_str()) != Some("tsx")
        || !inputs.iter().any(|i| i.path == entry)
        || build["schemaVersion"] != "apsides.dev/build-inputs/v1"
        || build["virtualRoot"] != "apsides:/source"
        || build["inputs"] != serde_json::to_value(inputs)?
        || build["lock"]
            != json!({
                "schemaVersion": "apsides.dev/source-lock/v1", "path": "apsides.lock.json",
                "sha256": lock_hash(entry, inputs.to_vec())?,
            })
    {
        return Err("build record differs from compiler inputs or target lock".into());
    }
    let original = inputs
        .iter()
        .filter(|i| i.path != MODULE)
        .cloned()
        .collect();
    if format!("sha256:{}", lock_hash(entry, original)?) != pin {
        return Err("release provenance differs from application lock".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_reachable_tsx_is_not_the_signed_entry() -> Result<()> {
        let files = [MODULE, "component.tsx", "program.tsx"].map(|name| BuildInput {
            path: name.into(),
            sha256: format!("{:x}", Sha256::digest(name.as_bytes())),
        });
        let pin = |name| -> Result<String> {
            Ok(format!("sha256:{}", lock_hash(name, files[1..].to_vec())?))
        };
        let mut build = json!({
            "schemaVersion": "apsides.dev/build-inputs/v1", "virtualRoot": "apsides:/source",
            "entry": "program.tsx", "inputs": files, "lock": {
                "path": "apsides.lock.json", "schemaVersion": "apsides.dev/source-lock/v1",
                "sha256": lock_hash("program.tsx", files.to_vec())?
            }
        });
        check_inputs(&files, &pin("program.tsx")?, &build)?;
        assert!(check_inputs(&files, &pin("component.tsx")?, &build).is_err());
        build["entry"] = json!("component.tsx");
        assert!(check_inputs(&files, &pin("component.tsx")?, &build).is_err());
        build["entry"] = json!("program.tsx");
        build["inputs"][1]["sha256"] = json!("0".repeat(64));
        assert!(check_inputs(&files, &pin("program.tsx")?, &build).is_err());
        Ok(())
    }
}
