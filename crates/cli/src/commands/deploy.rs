//! `aps deploy` puts a program's controller on a cluster and cleans up what the
//! program no longer declares.
//!
//! The program itself is in the controller's image, so nothing here is written
//! to the cluster but the controller and the access it needs. The controller
//! applies the program. It cannot delete what a newer program dropped, because
//! its access covers its own program only, so that happens here, with the access
//! of the job that deploys.

mod cleanup;
mod controller;
mod live;
mod rollout;

use crate::{Result, artifact::input::verify_artifact_binding, cli, report};
use compiler_core::CompiledPlan;
use controller::Controller;
use kube::{Client, Config};
use release::ReleaseMode;
use serde_json::json;
use sha2::{Digest as _, Sha256};
use std::{fs, path::Path, time::Duration};

/// # Errors
/// Returns an error if the release is not sound, the cluster cannot run it, the
/// controller does not apply the whole program in time, or a dropped object
/// that should be deleted cannot be.
pub fn command(arguments: &cli::Deploy) -> Result<()> {
    tokio::runtime::Runtime::new()?.block_on(deploy(arguments))
}

async fn deploy(arguments: &cli::Deploy) -> Result<()> {
    platform::install_rustls_ring_provider()?;
    let artifact = crate::artifact::input::open(&arguments.release).await?;
    let release = open_release(
        artifact.path(),
        artifact.expected_digest(),
        arguments.trust_policy.as_deref(),
    )
    .await?;
    let plan = &release.plan;
    cleanup::check(plan, arguments.cleanup)?;
    let controller = Controller::new(plan, &release.image, &arguments.image_pull_secrets);

    let client = connect().await?;
    let compatibility = crate::compatibility::check(&client, plan).await?;
    rollout::require_unprotected(&client, plan).await?;
    rollout::require_namespaces(&client, &controller).await?;
    rollout::install(&client, &controller).await?;
    rollout::wait(&client, &controller, Duration::from_secs(arguments.timeout)).await?;

    let cleaned = cleanup::run(&client, plan, &controller, arguments.cleanup).await?;
    report::emit(&json!({
        "program": plan.ir.domain.id,
        "namespace": plan.ir.domain.control_namespace,
        "build": controller.name(),
        "image": release.image,
        "irDigest": plan.ir_digest,
        "releaseDigest": release.digest,
        "signature": if arguments.trust_policy.is_some() { "verified" } else { "not-checked" },
        "compatibility": compatibility,
        "cleanup": cleaned,
    }))?;
    let failed = cleaned.failed();
    if failed > 0 {
        return Err(format!(
            "the program is deployed, but {failed} objects could not be deleted; \
             the report names each one"
        )
        .into());
    }
    Ok(())
}

/// A release that may be deployed.
struct Release {
    plan: CompiledPlan,
    image: String,
    digest: String,
}

async fn open_release(
    root: &Path,
    expected_digest: Option<&str>,
    trust_policy: Option<&Path>,
) -> Result<Release> {
    let (manifest, plan, bytes) = release::read_release(root)?;
    let digest = format!("sha256:{:x}", Sha256::digest(&bytes));
    verify_artifact_binding(&bytes, &digest, expected_digest)?;
    if manifest.mode != ReleaseMode::Production || plan.ir.test_only {
        return Err("a fixture release cannot be deployed".into());
    }
    if compiler_core::environment_binding(&plan.ir)?.is_some() {
        return Err("environment-bound releases require aps fleet deploy".into());
    }
    if let Some(path) = trust_policy {
        let policy =
            serde_json::from_value(compiler_core::parse_strict(&fs::read_to_string(path)?)?)?;
        let verified = release::verify_candidate(root, &policy).await?;
        verify_artifact_binding(&bytes, verified.release_digest(), None)?;
    }
    Ok(Release {
        plan,
        image: manifest.image.reference,
        digest,
    })
}

/// Connect as whoever the environment says this job is. The release never
/// supplies credentials.
async fn connect() -> Result<Client> {
    let mut config = Config::infer().await?;
    if config.cluster_url.scheme_str() != Some("https") || config.accept_invalid_certs {
        return Err("deployment requires an authenticated TLS Kubernetes endpoint".into());
    }
    config.default_retry = false;
    config.connect_timeout = Some(Duration::from_secs(10));
    config.read_timeout = Some(Duration::from_secs(30));
    config.write_timeout = Some(Duration::from_secs(30));
    Ok(Client::try_from(config)?)
}
