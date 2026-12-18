//! Narrow GitHub Actions OIDC profile and one-time provider exchange.
//!
//! The transport must authenticate the exact configured provider URL and CA
//! before exposing the request body. An ID token is never used as a Kubernetes
//! credential. The provider independently enforces replay and scope policy.

mod github;
pub use github::{Jwk, Jwks};

use crate::{Error, Result, hostname, label, require, sha256};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{
    digest::{Digest, SHA256, digest},
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// Protected, pinned policy for one target, purpose, source and caller.
/// The JWKS contains only the explicitly approved public signing keys.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Policy {
    pub issuer: String,
    pub jwks: Jwks,
    pub jwks_valid_until: u64,
    pub audience: String,
    pub subject: String,
    pub repository: String,
    pub repository_id: String,
    pub repository_owner_id: String,
    pub environment: String,
    pub git_ref: String,
    pub event_name: String,
    pub sha: String,
    pub workflow_ref: String,
    pub workflow_sha: String,
    pub job_workflow_ref: String,
    pub job_workflow_sha: String,
    pub actor: String,
    pub actor_id: String,
    pub runner_environment: String,
    pub provider_url: String,
    pub provider_ca_sha256: String,
    pub target: String,
    pub cluster_binding: String,
    pub namespace: String,
    pub domain: String,
    pub purpose: String,
}

/// Non-secret audit identity derived only from a verified token.
#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Actor {
    pub repository_id: String,
    pub repository: String,
    pub actor_id: String,
    pub actor: String,
    pub sha: String,
    pub workflow_sha: String,
    pub job_workflow_sha: String,
    pub run_id: String,
    pub run_attempt: String,
    pub environment: String,
    pub token_id_digest: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Scope {
    pub target: String,
    pub cluster_binding: String,
    pub namespace: String,
    pub domain: String,
    pub environment: String,
    pub purpose: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Request<'a> {
    schema_version: u8,
    actor: &'a Actor,
    scope: &'a Scope,
    audience: &'a str,
    nonce: &'a str,
    binding_digest: &'a str,
    issued_at: u64,
    expires_at: u64,
    subject_token: &'a str,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Response {
    schema_version: u8,
    scope: Scope,
    nonce: String,
    binding_digest: String,
    token_type: String,
    access_token: String,
    issued_at: u64,
    expires_at: u64,
}

/// Contains sensitive request bytes. Deliberately no Debug, Clone or Serialize.
pub struct Exchange {
    actor: Actor,
    scope: Scope,
    body: Vec<u8>,
    nonce: String,
    binding_digest: String,
    issued_at: u64,
    expires_at: u64,
    original: Digest,
}

/// Opaque, purpose-specific credential. Never write it to a log or a file.
pub struct Grant {
    pub actor: Actor,
    pub scope: Scope,
    pub expires_at: u64,
    bearer: String,
}

impl Grant {
    #[must_use]
    pub fn bearer(&self) -> &str {
        &self.bearer
    }
}

impl Policy {
    /// Use a separate requested audience for every target operation.
    #[must_use]
    pub fn expected_audience(&self) -> String {
        format!(
            "urn:apsides:{}:{}:{}:{}:{}",
            self.cluster_binding, self.target, self.domain, self.namespace, self.purpose
        )
    }

    /// Check transport, actor and public key pins without handling a credential.
    ///
    /// # Errors
    /// Rejects an unsupported issuer, scope, workflow, provider or expired key set.
    pub fn validate(&self, now: u64) -> Result<()> {
        let url = url::Url::parse(&self.provider_url)
            .map_err(|_| Error::Invalid("invalid provider URL"))?;
        require(
            self.provider_url.len() <= 2048
                && url.scheme() == "https"
                && url.domain().is_some_and(hostname)
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && url.as_str() == self.provider_url
                && !url.path().contains('%')
                && !url.path().contains("//")
                && sha256(&self.provider_ca_sha256),
            "expected an exact HTTPS provider URL and CA pin",
        )?;
        require(
            label(&self.target)
                && label(&self.cluster_binding)
                && label(&self.namespace)
                && label(&self.domain)
                && matches!(
                    self.purpose.as_str(),
                    "capture" | "verify" | "deploy" | "retire" | "publish"
                )
                && self.audience == self.expected_audience(),
            "invalid operation, target or OIDC audience",
        )?;
        github::validate(self, now)
    }

    /// Verify the ID token before constructing a nonce-bound exchange.
    ///
    /// # Errors
    /// Fails closed on invalid configuration, signature, claims, time or RNG.
    pub fn begin(&self, subject_token: &str, now: u64) -> Result<Exchange> {
        self.validate(now)?;
        let (actor, expiration) = github::verify(self, subject_token, now)?;
        let mut random = [0_u8; 32];
        SystemRandom::new()
            .fill(&mut random)
            .map_err(|_| Error::Invalid("exchange entropy unavailable"))?;
        let nonce = URL_SAFE_NO_PAD.encode(random);
        let scope = Scope {
            target: self.target.clone(),
            cluster_binding: self.cluster_binding.clone(),
            namespace: self.namespace.clone(),
            domain: self.domain.clone(),
            environment: self.environment.clone(),
            purpose: self.purpose.clone(),
        };
        let expires_at = expiration.min(now + 300).min(self.jwks_valid_until);
        let binding_digest = compiler_core::digest(&(
            "apsides.dev/provider-exchange/v1",
            &actor,
            &scope,
            &self.audience,
            &nonce,
            now,
            expires_at,
        ))?;
        let body = serde_json::to_vec(&Request {
            schema_version: 1,
            actor: &actor,
            scope: &scope,
            audience: &self.audience,
            nonce: &nonce,
            binding_digest: &binding_digest,
            issued_at: now,
            expires_at,
            subject_token,
        })
        .map_err(|_| Error::Invalid("cannot encode provider request"))?;
        Ok(Exchange {
            actor,
            scope,
            body,
            nonce,
            binding_digest,
            issued_at: now,
            expires_at,
            original: digest(&SHA256, subject_token.as_bytes()),
        })
    }
}

impl Exchange {
    #[must_use]
    pub const fn actor(&self) -> &Actor {
        &self.actor
    }

    /// Sensitive JSON POST body. Send only over the authenticated provider connection.
    #[must_use]
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    /// Consume a response received over the pinned, authenticated TLS connection.
    ///
    /// # Errors
    /// Rejects stale, unbound, malformed or overlong grants, including an echo
    /// of the original ID token. This method does not authenticate the transport.
    pub fn finish(self, response: &[u8], now: u64) -> Result<Grant> {
        let raw = std::str::from_utf8(response)
            .map_err(|_| Error::Invalid("malformed provider response"))?;
        let grant: Response = crate::decode(raw, 16_384, "provider response")?;
        require(
            grant.schema_version == 1
                && grant.nonce == self.nonce
                && grant.scope == self.scope
                && grant.binding_digest == self.binding_digest
                && grant.issued_at >= self.issued_at
                && grant.issued_at <= now
                && now < grant.expires_at
                && grant.expires_at <= self.expires_at
                && grant.token_type == "Bearer"
                && bearer(&grant.access_token)
                && digest(&SHA256, grant.access_token.as_bytes()).as_ref()
                    != self.original.as_ref(),
            "invalid provider grant or binding",
        )?;
        Ok(Grant {
            actor: self.actor,
            scope: self.scope,
            expires_at: grant.expires_at,
            bearer: grant.access_token,
        })
    }
}

fn bearer(token: &str) -> bool {
    let body = token.trim_end_matches('=');
    (32..=8192).contains(&token.len())
        && token.len() - body.len() <= 2
        && body
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-._~+/".contains(&c))
}

// Never include untrusted JWT values, response bytes or parser diagnostics in errors.
fn strict<T: DeserializeOwned>(bytes: &[u8], limit: usize) -> Result<T> {
    const BAD: Error = Error::Invalid("malformed identity document");
    let text = std::str::from_utf8(bytes).map_err(|_| BAD)?;
    let value = compiler_core::parse_bounded(text, limit, "identity").map_err(|_| BAD)?;
    require(value.is_object(), "identity document must be an object")?;
    serde_json::from_value(value).map_err(|_| BAD)
}
