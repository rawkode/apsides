use super::{grant, now};
use crate::Result;
pub(in crate::commands::fleet) use provider::Provider;
use provider::Reply;
use std::{io::Write as _, sync::atomic::Ordering};

mod issuer;
mod live;
mod provider;

const TOKEN: &str = "private-synthetic-provider-credential-for-redaction-tests";

impl Provider {
    async fn exchange(&self) -> Result<fleet::identity::Grant> {
        grant(
            &self.policy,
            self.ca.path(),
            self.jwt.path(),
            "github-812-1",
            || Ok(()),
        )
        .await
    }

    async fn rejected(&self, calls: usize) -> Result<String> {
        let error = self.exchange().await.err().ok_or("unexpected grant")?;
        let diagnostics = format!("{error} {error:?}");
        let jwt = std::fs::read_to_string(self.jwt.path())?;
        assert!(!diagnostics.contains(TOKEN));
        assert!(!diagnostics.contains(jwt.trim()));
        assert_eq!(self.calls.load(Ordering::SeqCst), calls);
        Ok(error.to_string())
    }
}

#[tokio::test]
async fn cancelled_authority_never_sends_an_exchange() -> Result<()> {
    let provider = Provider::start(Reply::Grant, TOKEN.into()).await?;
    let rejected = grant(
        &provider.policy,
        provider.ca.path(),
        provider.jwt.path(),
        "github-812-1",
        || Err("activation withdrawn".into()),
    )
    .await;
    let error = rejected.err().ok_or("unapproved provider grant")?;
    assert!(error.to_string().contains("withdrawn"));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn mismatched_run_does_not_consume_exchange() -> Result<()> {
    let server = Provider::start(Reply::Grant, TOKEN.into()).await?;
    for executor in ["github-812-2", "github-801-1"] {
        let err = grant(
            &server.policy,
            server.ca.path(),
            server.jwt.path(),
            executor,
            || Ok(()),
        )
        .await
        .err()
        .ok_or("unreserved run exchanged a token")?;
        assert!(err.to_string().contains("executor"));
        assert_eq!(server.calls.load(Ordering::SeqCst), 0);
    }
    server.exchange().await?;
    assert_eq!(server.calls.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn accepts_the_pinned_identity_once_and_rejects_replay() -> Result<()> {
    let server = Provider::start(Reply::Grant, TOKEN.into()).await?;
    let session = server.exchange().await?;
    assert_eq!(session.scope.purpose, "verify");
    assert_eq!(session.scope.namespace, "shop-staging");
    assert!(session.bearer().eq(TOKEN));
    assert_eq!(server.calls.load(Ordering::SeqCst), 1);
    server.rejected(2).await?;
    Ok(())
}

#[tokio::test]
async fn wrong_authority_pin_or_ca_never_receives_a_token() -> Result<()> {
    let mut server = Provider::start(Reply::Grant, TOKEN.into()).await?;
    let mut other = Provider::start(Reply::Grant, TOKEN.into()).await?;
    let trusted = server.policy.clone();

    server.policy.provider_url = trusted.provider_url.replace("issuer.", "wrong.");
    assert!(server.rejected(0).await?.contains("TLS"));
    server.policy = trusted;
    server
        .policy
        .provider_ca_sha256
        .clone_from(&other.policy.provider_ca_sha256);
    assert!(server.rejected(0).await?.contains("pin mismatch"));
    std::mem::swap(&mut server.ca, &mut other.ca);
    assert!(server.rejected(0).await?.contains("TLS"));
    Ok(())
}

#[tokio::test]
async fn invalid_id_token_does_not_reach_the_provider() -> Result<()> {
    let mut server = Provider::start(Reply::Grant, TOKEN.into()).await?;
    server.jwt.write_all(b"untrusted-token-fragment")?;
    assert!(server.rejected(0).await?.contains("identity verification"));
    Ok(())
}

#[tokio::test]
async fn refuses_redirects_malformed_and_unbound_grants_without_retry() -> Result<()> {
    for fault in [
        Reply::Redirect,
        Reply::WrongType,
        Reply::Large,
        Reply::Chunked,
        Reply::WrongScope,
    ] {
        let server = Provider::start(fault, TOKEN.into()).await?;
        let error = server.rejected(1).await?;
        match fault {
            Reply::WrongScope => assert!(error.contains("invalid or expired")),
            Reply::Chunked => assert!(error.contains("oversized")),
            _ => assert!(error.contains("unexpected metadata")),
        }
    }
    Ok(())
}

#[tokio::test]
async fn stalled_exchange_is_cancelled_without_retry() -> Result<()> {
    let server = Provider::start(Reply::Stall, TOKEN.into()).await?;
    assert!(server.rejected(1).await?.contains("timed out"));
    Ok(())
}
