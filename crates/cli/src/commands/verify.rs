//! `aps verify` — check local artifact integrity and recompute its plan.
//!
//! This checks the artifact `aps compile` or `aps build` wrote; it says
//! nothing about a cluster the program may be deployed to.

use crate::{Result, artifact, cli, report};

/// # Errors
/// Returns an error if the artifact is incomplete, or if any recorded digest
/// disagrees with the file it names.
pub fn command(arguments: &cli::Verify) -> Result<()> {
    report::emit(&artifact::verify(&arguments.artifact)?)
}
