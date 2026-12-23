//! Review local edits under the existing module allowlist. The candidate
//! lock, source copy, compiled output and policy report are temporary.

use crate::{Result, artifact, bun, cli, report, source};
use serde_json::json;

/// # Errors
/// Rejects an invalid source snapshot, artifact, compilation or policy result.
pub fn command(arguments: &cli::Preview) -> Result<()> {
    let base = arguments
        .base
        .as_deref()
        .map(artifact::verified_plan)
        .transpose()?;
    let directory = tempfile::tempdir()?;
    let root = directory.path().canonicalize()?;
    let entry = std::path::absolute(&arguments.source)?;
    let name = entry.file_name().ok_or("missing source entry")?;
    if !bun::script("source-lock.ts")?
        .arg(&entry)
        .arg("--snapshot")
        .arg(&root)
        .status()?
        .success()
    {
        return Err("unable to preview the declared source files".into());
    }

    let snapshot = source::document(&root.join("snapshot.json"))?;
    let plan = super::compile::plan(
        &root.join("project").join(name),
        arguments.policy.diagnostics,
    )?;
    let comparison = base
        .as_ref()
        .map(|(other, _)| super::diff::preview(other, &plan))
        .transpose()?;
    let (policy, denied) = super::check::evaluate(&plan, &arguments.policy)?;
    report::emit(&json!({
        "schemaVersion": "apsides.dev/preview/v1",
        "status": if denied { "denied" } else { "previewed" },
        "irDigest": plan.ir_digest,
        "sourceLock": snapshot,
        "resources": plan.ir.resources.len(),
        "comparison": comparison,
        "policy": policy,
        "productionReady": false,
    }))?;
    if denied {
        return Err("Kubernetes policy findings require review".into());
    }
    Ok(())
}
