//! `aps check` — validate a locked program or compiled IR without publishing an artifact.

use crate::{Result, cli, ir, report};
use serde_json::json;

/// # Errors
/// Returns an error if the IR is unreadable or does not validate.
pub fn command(arguments: &cli::Check) -> Result<()> {
    let plan = match (&arguments.source, &arguments.ir) {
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
