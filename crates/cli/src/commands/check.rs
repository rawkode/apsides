//! `aps check` — validate a locked program or compiled IR without publishing an artifact.

use crate::{Result, artifact, bun, cli, ir, report, source};
use serde_json::json;
use std::path::Path;

/// # Errors
/// Returns an error if the IR is unreadable or does not validate.
pub fn command(arguments: &cli::Check) -> Result<()> {
    let plan = match (&arguments.source, &arguments.ir) {
        (Some(path), None) if arguments.fixture => {
            let temp = tempfile::tempdir()?;
            let stage = super::compile::stage_with_diagnostics(
                path,
                &temp.path().join("compile"),
                arguments.diagnostics,
            )?;
            let plan = source::plan(&stage, cli::Mode::Fixture)?;
            let cases = test_cluster::preflight(
                &plan,
                &source::document(&stage.join("fixtures.json"))?,
                &source::document(&stage.join("fixture-overlay.json"))?,
                &source::document(&stage.join("fixture-coverage.json"))?,
                &arguments.crds,
            )?;
            return report::emit(&json!({
                "status": "fixture-validated", "irDigest": plan.ir_digest,
                "testOnly": true, "productionReady": false, "coverageCases": cases,
                "clusterExecuted": false,
            }));
        }
        (Some(path), None) => super::compile::plan(path, arguments.diagnostics)?,
        (None, Some(path)) => ir::read_plan(path)?,
        _ => return Err("provide one of --source or --ir".into()),
    };
    report::emit(&json!({
        "status": "valid",
        "irDigest": plan.ir_digest,
        "productionReady": false,
    }))
}

/// # Errors
/// Rejects failed integrity checks, fixtures and any policy finding.
pub fn lint(arguments: &cli::Lint) -> Result<()> {
    let plan = match &arguments.artifact {
        Some(path) => artifact::verified_plan(path)?.0,
        None => super::compile::plan(
            arguments
                .source
                .as_deref()
                .unwrap_or_else(|| Path::new("program.tsx")),
            arguments.policy.diagnostics,
        )?,
    };
    if evaluate(&plan, &arguments.policy, std::process::Stdio::inherit())? {
        return Err("Kubernetes policy findings require review".into());
    }
    Ok(())
}

/// Send the verified plan to a separate rules process. Return whether it denied the plan.
pub(super) fn evaluate(
    plan: &compiler_core::CompiledPlan,
    arguments: &cli::PolicyOptions,
    output: std::process::Stdio,
) -> Result<bool> {
    if plan.ir.test_only {
        return Err("lint requires production desired objects".into());
    }
    let rules = arguments
        .rules
        .as_ref()
        .map(std::path::absolute)
        .transpose()?;
    let status = bun::with_json(
        bun::script("lint.ts")?.stdout(output),
        &json!({
            "profile": arguments.profile, "ir": plan.ir, "irDigest": plan.ir_digest,
            "rules": rules, "diagnostics": arguments.diagnostics,
        }),
    )?;
    match status.code() {
        Some(0) => Ok(false),
        Some(3) => Ok(true),
        _ => Err("Kubernetes policy evaluation failed".into()),
    }
}
