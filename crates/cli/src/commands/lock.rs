//! `aps lock` — refresh the source lock for an authoring program.

use crate::{Result, bun, cli};

/// # Errors
/// Returns an error if the compiler assets are unavailable or the update fails.
pub fn command(arguments: &cli::Lock) -> Result<()> {
    let mut command = bun::script("source-lock.ts")?;
    command
        .stdout(std::process::Stdio::inherit())
        .arg(std::path::absolute(&arguments.source)?);
    if arguments.refresh {
        command.arg("--refresh");
        if arguments.values_only {
            command.arg("--values-only");
        }
    }
    for module in &arguments.modules {
        command.arg(std::path::absolute(module)?);
    }
    if !command.status()?.success() {
        return Err("source lock update failed".into());
    }
    Ok(())
}
