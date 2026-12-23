//! `aps check` — validate a locked program or compiled IR without publishing an artifact.

use crate::{Result, artifact, bun, cli, ir, report, source};
use compiler_core::CompiledPlan;
use serde_json::{Value, json};
use std::path::Path;

mod sarif;

/// # Errors
/// Returns an error if the IR is unreadable or does not validate.
pub fn command(arguments: &cli::Check) -> Result<()> {
    let plan = match (&arguments.source, &arguments.ir) {
        (Some(path), None) if arguments.fixture => {
            let temp = tempfile::tempdir()?;
            let stage = super::compile::stage_source(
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
    if arguments.source_root.is_some() && arguments.format != cli::LintFormat::Sarif {
        return Err("--source-root requires --format sarif".into());
    }
    let (policy, denied) = if let Some(file) = &arguments.file {
        super::manifests::lint(file, arguments)?
    } else {
        let plan = load_plan(
            arguments.source.as_deref(),
            arguments.artifact.as_deref(),
            arguments.policy.diagnostics,
        )?;
        evaluate(&plan, &arguments.policy)?
    };
    match arguments.format {
        cli::LintFormat::Json => report::emit(&policy)?,
        cli::LintFormat::Sarif => report::emit(&sarif::convert(policy, arguments)?)?,
    }
    if denied {
        return Err("Kubernetes policy findings require review".into());
    }
    Ok(())
}

pub(super) fn load_plan(
    entry: Option<&Path>,
    artifact: Option<&Path>,
    diagnostics: bool,
) -> Result<CompiledPlan> {
    match artifact {
        Some(path) => Ok(artifact::verified_plan(path)?.0),
        None => super::compile::plan(
            entry.unwrap_or_else(|| Path::new("program.tsx")),
            diagnostics,
        ),
    }
}

/// Bind the independent policy decision to the same plan the caller will use.
pub(super) fn evaluate(
    plan: &CompiledPlan,
    arguments: &cli::PolicyOptions,
) -> Result<(Value, bool)> {
    evaluate_at(plan, arguments, None)
}

pub(super) fn evaluate_at(
    plan: &CompiledPlan,
    arguments: &cli::PolicyOptions,
    manifest: Option<&Value>,
) -> Result<(Value, bool)> {
    if plan.ir.test_only {
        return Err("lint requires production desired objects".into());
    }
    let rules = arguments
        .rules
        .as_ref()
        .map(std::path::absolute)
        .transpose()?;
    let profile = arguments.profile.as_deref().unwrap_or("production");
    let directory = tempfile::tempdir()?;
    let output = directory.path().join("policy.json");
    let status = bun::with_json(
        bun::script("lint.ts")?.stdout(std::fs::File::create_new(&output)?),
        &json!({
            "profile": profile, "ir": plan.ir, "irDigest": plan.ir_digest,
            "rules": rules, "diagnostics": arguments.diagnostics, "manifest": manifest,
        }),
    )?;
    let denied = match status.code() {
        Some(0) => false,
        Some(3) => true,
        _ => return Err("Kubernetes policy evaluation failed".into()),
    };
    let policy = source::document(&output)?;
    if policy["schemaVersion"] != "apsides.dev/lint/v1"
        || policy["irDigest"] != plan.ir_digest
        || policy["profile"] != profile
        || policy["resources"] != plan.ir.resources.len()
        || policy["status"] != if denied { "denied" } else { "passed" }
        || policy["findings"]
            .as_array()
            .is_none_or(|findings| findings.is_empty() == denied)
        || policy["platform"].is_object() != rules.is_some()
    {
        return Err("policy report does not match the input plan or requested checks".into());
    }
    Ok((policy, denied))
}
