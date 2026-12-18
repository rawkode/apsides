//! Verify the original compact signing input. Neither JWT header nor issuer
//! claims may select a remote key, alternate algorithm or endpoint.
use super::{Actor, Error, Policy, Result, URL_SAFE_NO_PAD, require, strict};
use base64::Engine as _;
use ring::signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

const ISSUER: &str = "https://token.actions.githubusercontent.com";
const INVALID: Error = Error::Invalid("invalid GitHub OIDC token");

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Jwks {
    pub keys: Vec<Jwk>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Jwk {
    pub kty: String,
    pub kid: String,
    pub alg: String,
    #[serde(rename = "use")]
    pub key_use: String,
    pub n: String,
    pub e: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    alg: String,
    kid: String,
    typ: String,
    x5t: Option<String>,
}

// GitHub may add unrelated claims. Ignore those only after strict duplicate
// key rejection. Every claim below is mandatory apart from optional PR fields.
#[derive(Deserialize)]
struct Claims {
    iss: String,
    aud: String,
    sub: String,
    jti: String,
    iat: u64,
    exp: u64,
    nbf: u64,
    repository: String,
    repository_id: String,
    repository_owner_id: String,
    environment: String,
    #[serde(rename = "ref")]
    git_ref: String,
    ref_type: String,
    event_name: String,
    sha: String,
    workflow_ref: String,
    workflow_sha: String,
    job_workflow_ref: String,
    job_workflow_sha: String,
    actor: String,
    actor_id: String,
    run_id: String,
    run_attempt: String,
    runner_environment: String,
    #[serde(default)]
    head_ref: String,
    #[serde(default)]
    base_ref: String,
}

fn atom(v: &str) -> bool {
    (1..=128).contains(&v.len())
        && !matches!(v, "." | "..")
        && v.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
}

fn numeric(v: &str) -> bool {
    !v.starts_with('0') && v.bytes().all(|c| c.is_ascii_digit()) && v.parse::<u64>().is_ok()
}

fn oid(v: &str) -> bool {
    v.len() == 40
        && v.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

fn repository(v: &str) -> bool {
    v.split_once('/')
        .is_some_and(|(org, repo)| atom(org) && atom(repo))
}

fn workflow(v: &str, git_ref: &str, caller: Option<&str>) -> bool {
    let Some((path, pin)) = v.split_once('@') else {
        return false;
    };
    let Some((repo, name)) = path.split_once("/.github/workflows/") else {
        return false;
    };
    pin == git_ref
        && repository(repo)
        && caller.is_none_or(|r| r == repo)
        && atom(name)
        && matches!(
            std::path::Path::new(name)
                .extension()
                .and_then(|ext| ext.to_str()),
            Some("yml" | "yaml")
        )
}

pub(super) fn validate(p: &Policy, now: u64) -> Result<()> {
    require(
        p.issuer == ISSUER
            && now > 0
            && now < p.jwks_valid_until
            && p.jwks_valid_until <= 253_402_300_799
            && (1..=16).contains(&p.jwks.keys.len()),
        "invalid issuer or expired GitHub signing keys",
    )?;
    let mut ids = BTreeSet::new();
    for k in &p.jwks.keys {
        let n = URL_SAFE_NO_PAD
            .decode(&k.n)
            .map_err(|_| Error::Invalid("invalid RSA modulus"))?;
        require(
            k.kty == "RSA"
                && k.alg == "RS256"
                && k.key_use == "sig"
                && atom(&k.kid)
                && ids.insert(&k.kid)
                && k.e == "AQAB"
                && (256..=1024).contains(&n.len())
                && n.first().is_some_and(|b| *b >= 128)
                && n.last().is_some_and(|b| b % 2 == 1),
            "invalid GitHub RSA signing key or duplicate kid",
        )?;
    }
    require(
        repository(&p.repository)
            && numeric(&p.repository_id)
            && numeric(&p.repository_owner_id)
            && atom(&p.actor)
            && numeric(&p.actor_id)
            && atom(&p.environment)
            && (1..=1024).contains(&p.subject.len())
            && p.subject.bytes().all(|c| c.is_ascii_graphic() && c != b'*')
            && matches!(
                p.runner_environment.as_str(),
                "github-hosted" | "self-hosted"
            )
            && matches!(
                p.event_name.as_str(),
                "push" | "schedule" | "workflow_dispatch"
            )
            && p.git_ref
                .strip_prefix("refs/heads/")
                .is_some_and(|s| s.split('/').all(atom))
            && oid(&p.sha)
            && oid(&p.workflow_sha)
            && oid(&p.job_workflow_sha)
            && workflow(&p.workflow_ref, &p.git_ref, Some(&p.repository))
            && workflow(&p.job_workflow_ref, &p.job_workflow_sha, None),
        "unsupported caller or unpinned workflow",
    )
}

pub(super) fn verify(p: &Policy, jwt: &str, now: u64) -> Result<(Actor, u64)> {
    require(jwt.len() <= 32_768, "oversized ID token")?;
    let (signed, signature) = jwt.rsplit_once('.').ok_or(INVALID)?;
    let (header, payload) = signed.split_once('.').ok_or(INVALID)?;
    let decode = |s: &str| URL_SAFE_NO_PAD.decode(s).map_err(|_| INVALID);
    let header: Header = strict(&decode(header)?, 2048)?;
    require(
        header.alg == "RS256" && header.typ == "JWT" && header.x5t.as_deref().is_none_or(atom),
        "unsupported JWT header",
    )?;
    let key = p
        .jwks
        .keys
        .iter()
        .find(|k| k.kid == header.kid)
        .ok_or(INVALID)?;
    RsaPublicKeyComponents {
        n: decode(&key.n)?,
        e: decode(&key.e)?,
    }
    .verify(
        &RSA_PKCS1_2048_8192_SHA256,
        signed.as_bytes(),
        &decode(signature)?,
    )
    .map_err(|_| INVALID)?;

    let c: Claims = strict(&decode(payload)?, 24_576)?;
    require(
        c.iss == p.issuer
            && c.aud == p.audience
            && c.sub == p.subject
            && atom(&c.jti)
            && c.nbf > 0
            && c.nbf <= now
            && c.iat <= now
            && now < c.exp
            && c.exp - c.iat <= 600
            && now - c.iat <= 300,
        "invalid ID token audience, subject, issuer or lifetime",
    )?;
    require(
        c.repository == p.repository
            && c.repository_id == p.repository_id
            && c.repository_owner_id == p.repository_owner_id
            && c.environment == p.environment
            && c.git_ref == p.git_ref
            && c.ref_type == "branch"
            && c.event_name == p.event_name
            && c.head_ref.is_empty()
            && c.base_ref.is_empty()
            && c.sha == p.sha
            && c.workflow_ref == p.workflow_ref
            && c.workflow_sha == p.workflow_sha
            && c.job_workflow_ref == p.job_workflow_ref
            && c.job_workflow_sha == p.job_workflow_sha
            && c.actor == p.actor
            && c.actor_id == p.actor_id
            && c.runner_environment == p.runner_environment
            && numeric(&c.run_id)
            && numeric(&c.run_attempt),
        "unapproved repository, ref, event, caller or workflow",
    )?;
    Ok((
        Actor {
            repository_id: c.repository_id,
            repository: c.repository,
            actor_id: c.actor_id,
            actor: c.actor,
            sha: c.sha,
            workflow_sha: c.workflow_sha,
            job_workflow_sha: c.job_workflow_sha,
            run_id: c.run_id,
            run_attempt: c.run_attempt,
            environment: c.environment,
            token_id_digest: compiler_core::digest(&(c.iss, c.jti))?,
        },
        c.exp,
    ))
}
