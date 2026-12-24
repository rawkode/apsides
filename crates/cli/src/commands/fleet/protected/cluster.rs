//! Connecting to the cluster and binding the release to protected trust policy.
//!
//! Authentication comes from the invoking environment's standard Kubernetes
//! configuration, never from files or executable hooks inside the release.

use crate::{Result, artifact::input::verify_artifact_binding};
use kube::{Client, Config};
use platform::{IssuedDeployment, PlatformClient};
use serde_json::Value;
use std::{path::Path, time::Duration};

pub(super) struct DeploymentContext {
    pub(super) issued: IssuedDeployment,
    pub(super) verified: release::IntegrityVerifiedCandidate,
    pub(super) compatibility: Value,
}

pub(super) async fn connect(
    root: &Path,
    expected_digest: Option<&str>,
    authority: Option<&crate::commands::fleet::activation::Authority>,
) -> Result<DeploymentContext> {
    let (_, plan, discovered_manifest) = release::read_release(root)?;
    let domain = &plan.ir.domain;
    // Authentication comes from the invoking environment's standard Kubernetes
    // configuration, never from files or executable hooks inside the release.
    let mut config = match (compiler_core::environment_binding(&plan.ir)?, authority) {
        (Some(_), Some(auth)) => {
            auth.recheck().await?;
            auth.config.clone()
        }
        (None, None) => Config::infer().await?,
        (Some(_), None) => return Err("environment-bound releases require aps fleet deploy".into()),
        (None, Some(_)) => return Err("fleet activation requires a bound profile".into()),
    };
    if config.cluster_url.scheme_str() != Some("https") || config.accept_invalid_certs {
        return Err("deployment requires an authenticated TLS Kubernetes endpoint".into());
    }
    config.default_retry = false;
    config.connect_timeout = Some(Duration::from_secs(10));
    config.read_timeout = Some(Duration::from_secs(30));
    config.write_timeout = Some(Duration::from_secs(30));
    let bootstrap = Client::try_from(config.clone())?;
    let platform = PlatformClient::new(
        bootstrap.clone(),
        &domain.control_namespace,
        &domain.namespace,
        &domain.cluster_binding,
    )?;
    let trust = platform.load_trust_policy(&domain.id).await?;
    let policy = serde_json::from_value(trust.value)?;
    let verified = release::verify_candidate(root, &policy).await?;
    verify_artifact_binding(
        &discovered_manifest,
        verified.release_digest(),
        expected_digest,
    )?;
    if let Some(auth) = authority {
        auth.verify_candidate(&verified)?;
        auth.recheck().await?;
    }
    let domain = &verified.compiled().ir.domain;
    let compatibility = crate::compatibility::check(&bootstrap, verified.compiled()).await?;
    let coordination = crate::connection::connect_coordination().await?;
    let issued = if let Some(auth) = authority {
        auth.issue_deployment().await?
    } else {
        IssuedDeployment::connect(
            config,
            &domain.control_namespace,
            &domain.namespace,
            &domain.cluster_binding,
            &domain.id,
        )
        .await?
    }
    .with_stores(coordination.clone(), coordination.clone(), coordination);
    Ok(DeploymentContext {
        issued,
        verified,
        compatibility,
    })
}
