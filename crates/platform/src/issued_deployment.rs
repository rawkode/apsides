//! Opaque provenance for the stock client carrying the issued deployment token.
use crate::{DeploymentIdentity, PlatformClient, Result, Versioned, invalid};
use k8s_openapi::jiff::Timestamp;
use kube::{Client, Config, config::AuthInfo};
use std::{sync::Arc, time::Duration};
use tower::service_fn;

/// An issued client and its exact platform-owned identity approval.
///
/// There is no constructor accepting a client or bearer: both clients originate
/// from one trusted TLS configuration, and only the issued client survives
/// construction.
pub struct IssuedDeployment {
    platform: PlatformClient,
    identity: Versioned<DeploymentIdentity>,
    expires_at: String,
    expires: Timestamp,
}

impl IssuedDeployment {
    /// Mint a bounded credential and construct the stock client using that bearer
    /// alone. The configuration must come from the trusted invoking environment.
    /// # Errors
    /// Rejects insecure TLS, invalid scope, changed approval or credential failure.
    pub async fn connect(
        config: Config,
        control_namespace: &str,
        workload_namespace: &str,
        cluster_binding: &str,
        domain: &str,
    ) -> Result<Self> {
        Self::connect_guarded(
            config,
            control_namespace,
            workload_namespace,
            cluster_binding,
            domain,
            || std::future::ready(true),
        )
        .await
    }

    /// Recheck a live external authorization before each bootstrap and issued
    /// Kubernetes request, including the credential POST. The predicate must
    /// use independent evidence rather than either guarded client. Revocation
    /// blocks subsequent sends. A request already dispatched may still commit.
    ///
    /// # Errors
    /// Fails closed on a denied request, invalid TLS configuration, scope,
    /// changed identity or credential failure. A denied guard exposes no
    /// request details.
    pub async fn connect_guarded<F, Fut>(
        mut config: Config,
        control_namespace: &str,
        workload_namespace: &str,
        cluster_binding: &str,
        domain: &str,
        guard: F,
    ) -> Result<Self>
    where
        F: Fn() -> Fut + Clone + Send + Sync + 'static,
        Fut: Future<Output = bool> + Send + 'static,
    {
        configure_transport(&mut config)?;
        let bootstrap = PlatformClient::new(
            guarded_client(config.clone(), guard.clone(), None)?,
            control_namespace,
            workload_namespace,
            cluster_binding,
        )?;
        let identity = bootstrap.load_deployment_identity(domain).await?;
        let credential = bootstrap.approved_deployment_credential(domain).await?;
        let after = bootstrap.load_deployment_identity(domain).await?;
        if !same_identity(&identity, &after)
            || credential.service_account_uid != identity.value.service_account_uid
        {
            return Err(invalid(
                "deployment identity changed during client construction",
            ));
        }
        let expires = credential
            .expires_at
            .parse::<Timestamp>()
            .map_err(|_| invalid("deployment credential expiration is invalid"))?;
        let config = issued_config(config, credential.token);
        let platform = PlatformClient::new(
            guarded_client(config, guard, Some(expires))?,
            control_namespace,
            workload_namespace,
            cluster_binding,
        )?
        .install_issued_identity(identity.clone(), &credential.expires_at)?;
        let issued = Self {
            platform,
            identity,
            expires_at: credential.expires_at,
            expires,
        };
        issued.require_unexpired()?;
        Ok(issued)
    }

    /// Attach metadata stores without replacing the privately constructed client.
    #[must_use]
    pub fn with_stores(
        mut self,
        claims: Arc<dyn coordination::ClaimStore>,
        audit: Arc<dyn coordination::AuditStore>,
        review: Arc<dyn coordination::ReviewStore>,
    ) -> Self {
        self.platform = self
            .platform
            .with_claim_store(claims)
            .with_audit_store(audit)
            .with_review_store(review);
        self
    }

    #[must_use]
    pub const fn platform(&self) -> &PlatformClient {
        &self.platform
    }

    #[must_use]
    pub fn expires_at(&self) -> &str {
        &self.expires_at
    }

    #[must_use]
    pub const fn identity(&self) -> &DeploymentIdentity {
        &self.identity.value
    }

    /// Recheck the pinned preview opt-in through the issued identity. This check
    /// alone does not authenticate a release, target set, or observation interval.
    /// # Errors
    /// Rejects missing opt-in, expired credentials or changed protected identity.
    pub async fn require_preview_approval(&self) -> Result<&crate::DeploymentPreviewApproval> {
        let approval = self
            .identity
            .value
            .preview
            .as_ref()
            .ok_or_else(|| invalid("deployment identity has no preview approval"))?;
        self.require_unexpired()?;
        let current = self
            .platform
            .load_deployment_identity(&self.identity.value.domain_id)
            .await?;
        if !same_identity(&self.identity, &current) {
            return Err(invalid("deployment preview identity approval changed"));
        }
        self.require_unexpired()?;
        Ok(approval)
    }

    fn require_unexpired(&self) -> Result<()> {
        if self.expires <= k8s_openapi::jiff::Timestamp::now() {
            return Err(invalid("deployment credential expired"));
        }
        Ok(())
    }
}

// Retain kube's stock TLS and authentication layers. The outer service invokes
// a fresh predicate for every request, including requests made by client clones.
fn guarded_client<F, Fut>(config: Config, guard: F, expires: Option<Timestamp>) -> Result<Client>
where
    F: Fn() -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = bool> + Send + 'static,
{
    let client =
        Client::try_from(config).map_err(|_| invalid("deployment client construction failed"))?;
    let namespace = client.default_namespace().to_owned();
    let valid_until = expires.into_iter().chain(*client.valid_until()).min();
    let service = service_fn(move |request| {
        let client = client.clone();
        let guard = guard.clone();
        async move {
            if !guard().await || valid_until.is_some_and(|end| end <= Timestamp::now()) {
                return Err(kube::Error::Service(
                    "deployment request no longer authorized".into(),
                ));
            }
            let reply = client.send(request).await?;
            if reply.status().is_redirection() {
                return Err(kube::Error::Service("deployment redirect denied".into()));
            }
            Ok(reply)
        }
    });
    Ok(Client::new(service, namespace).with_valid_until(valid_until))
}

fn issued_config(mut config: Config, token: secrecy::SecretString) -> Config {
    config.auth_info = AuthInfo {
        token: Some(token),
        ..AuthInfo::default()
    };
    config.headers.clear();
    config
}

fn same_identity(
    left: &Versioned<DeploymentIdentity>,
    right: &Versioned<DeploymentIdentity>,
) -> bool {
    left.uid == right.uid
        && left.resource_version == right.resource_version
        && left.value == right.value
}

fn configure_transport(config: &mut Config) -> Result<()> {
    if config.cluster_url.scheme_str() != Some("https") || config.accept_invalid_certs {
        return Err(invalid("deployment requires verified TLS"));
    }
    config.default_retry = false;
    config.connect_timeout = Some(Duration::from_secs(10));
    config.read_timeout = Some(Duration::from_secs(30));
    config.write_timeout = Some(Duration::from_secs(30));
    Ok(())
}

#[cfg(test)]
#[path = "issued_deployment_tests.rs"]
mod tests;

#[cfg(all(test, feature = "deployer"))]
impl IssuedDeployment {
    pub(crate) fn for_preview_test(
        platform: PlatformClient,
        identity: Versioned<DeploymentIdentity>,
    ) -> Result<Self> {
        identity.value.validate(
            &identity.value.domain_id,
            &platform.cluster_binding,
            &platform.workload_namespace,
        )?;
        let expires = k8s_openapi::jiff::Timestamp::from_second(
            k8s_openapi::jiff::Timestamp::now()
                .as_second()
                .checked_add(600)
                .ok_or_else(|| invalid("test expiration overflow"))?,
        )
        .map_err(|_| invalid("test expiration invalid"))?;
        Ok(Self {
            platform: platform.install_issued_identity(identity.clone(), &expires.to_string())?,
            identity,
            expires_at: expires.to_string(),
            expires,
        })
    }
}
