//! `aps crds fetch` — import a custom resource definition into the model.

use crate::{Result, bun, cli};

/// # Errors
/// Returns an error if the compiler assets are unavailable or the import fails.
pub fn fetch(arguments: &cli::CrdsFetch) -> Result<()> {
    let mut command = bun::script("crds.ts")?;
    bun::network(&mut command);
    command
        .stdout(std::process::Stdio::inherit())
        .arg(&arguments.url)
        .arg(&arguments.kind)
        .arg(std::path::absolute(&arguments.output)?);
    if let Some(version) = &arguments.version {
        command.arg(version);
    }
    if !command.status()?.success() {
        return Err("CRD import failed".into());
    }
    Ok(())
}
