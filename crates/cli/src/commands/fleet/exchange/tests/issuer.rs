//! Ephemeral synthetic GitHub-shaped identity. No GitHub, remote JWKS
//! or deployment credentials are contacted by this fixture.
use crate::Result;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use fleet::identity::Policy;
use ring::{
    rand::SystemRandom,
    signature::{RSA_PKCS1_SHA256, RsaKeyPair},
};
use serde_json::json;
use std::{io::Write as _, process::Command};
use tempfile::NamedTempFile;

pub(super) fn issue(
    endpoint: &str,
    pin: &str,
    deploy_attempt: Option<&str>,
) -> Result<(Policy, NamedTempFile)> {
    let key = Command::new("openssl")
        .args([
            "genpkey",
            "-algorithm",
            "RSA",
            "-pkeyopt",
            "rsa_keygen_bits:2048",
            "-outform",
            "DER",
        ])
        .output()?;
    if !key.status.success() {
        return Err("synthetic issuer key generation failed".into());
    }
    let key = RsaKeyPair::from_der(&key.stdout).map_err(|_| "unexpected RSA fixture key")?;
    // Public PKCS#1 SEQUENCE of a positive 2048-bit INTEGER and e=65537.
    let n = key
        .public()
        .as_ref()
        .strip_prefix(&[0x30, 0x82, 1, 10, 2, 0x82, 1, 1, 0])
        .and_then(|bytes| bytes.strip_suffix(&[2, 3, 1, 0, 1]))
        .filter(|bytes| bytes.len() == 256)
        .ok_or("unexpected issuer modulus")?;
    let now = u64::try_from(super::now()?)?;
    let mut policy: Policy = serde_json::from_value(json!({
        "issuer":"https://token.actions.githubusercontent.com", "jwksValidUntil":now+3600,
        "jwks":{"keys":[{"kty":"RSA", "kid":"local", "alg":"RS256", "use":"sig",
            "n": URL_SAFE_NO_PAD.encode(n), "e":"AQAB"}]},
        "subject":"repo:example/shop:environment:staging", "repository":"example/shop",
        "repositoryId":"1201", "repositoryOwnerId":"44", "environment":"staging",
        "gitRef":"refs/heads/main", "eventName":"workflow_dispatch", "sha":"a".repeat(40),
        "workflowRef":"example/shop/.github/workflows/release.yml@refs/heads/main",
        "workflowSha":"a".repeat(40), "jobWorkflowSha":"b".repeat(40),
        "jobWorkflowRef":format!("example/platform/.github/workflows/check.yml@{}", "b".repeat(40)),
        "actor":"lab-operator", "actorId":"502", "runnerEnvironment":"github-hosted",
        "providerUrl":endpoint, "providerCaSha256":pin, "target":"stg-eu",
        "clusterBinding":"stg-eu", "namespace":"shop-staging", "domain":"shop",
        "purpose":"verify", "audience":""
    }))?;
    if deploy_attempt.is_some() {
        policy.subject = "repo:example/shop:environment:qa".into();
        policy.environment = "qa".into();
        policy.purpose = "deploy".into();
        policy.target = "qa".into();
        policy.cluster_binding = "qa-01".into();
        policy.namespace = "shop-qa".into();
        policy.domain = "shop-qa".into();
        policy.sha = "1".repeat(40);
        policy.workflow_sha.clone_from(&policy.sha);
    }
    policy.audience = policy.expected_audience();
    let claims = json!({
        "iss":policy.issuer, "aud":policy.audience, "sub":policy.subject, "jti":"single-use-lab-id",
        "iat":now, "nbf":now, "exp":now+300, "repository":policy.repository,
        "repository_id":policy.repository_id, "repository_owner_id":policy.repository_owner_id,
        "environment":policy.environment, "ref":policy.git_ref, "ref_type":"branch",
        "event_name":policy.event_name, "sha":policy.sha, "workflow_ref":policy.workflow_ref,
        "workflow_sha":policy.workflow_sha, "job_workflow_ref":policy.job_workflow_ref,
        "job_workflow_sha":policy.job_workflow_sha, "actor":policy.actor, "actor_id":policy.actor_id,
        "runner_environment":policy.runner_environment, "run_id":"812", "run_attempt":deploy_attempt.unwrap_or("1")
    });
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256","typ":"JWT","kid":"local"}"#);
    let signed = format!(
        "{header}.{}",
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims)?)
    );
    let mut signature = vec![0; key.public().modulus_len()];
    key.sign(
        &RSA_PKCS1_SHA256,
        &SystemRandom::new(),
        signed.as_bytes(),
        &mut signature,
    )
    .map_err(|_| "synthetic issuer signing failed")?;
    let mut token = NamedTempFile::new()?;
    writeln!(token, "{signed}.{}", URL_SAFE_NO_PAD.encode(signature))?;
    Ok((policy, token))
}
