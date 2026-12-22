#![cfg(feature = "coordinator")]

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use fleet::identity::{Exchange, Jwk, Jwks, Policy};
use ring::{
    rand::SystemRandom,
    signature::{RSA_PKCS1_SHA256, RsaKeyPair},
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, process::Command};

type Test<T = ()> = Result<T, Box<dyn std::error::Error>>;
const NOW: u64 = 1_768_000_000;
const TOKEN: &str = "synthetic-grant-private-test-marker-0000000";
const HEADER: &str = r#"{"alg":"RS256","typ":"JWT","kid":"current"}"#;

struct Issuer {
    policy: Policy,
    private: RsaKeyPair,
}

impl Issuer {
    fn new() -> Test<Self> {
        // No private key is committed, written to disk, logged or passed as an
        // argument. OpenSSL supplies a fresh test-only 2048-bit PKCS#1 key.
        let output = Command::new("openssl")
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
        if !output.status.success() {
            return Err("OpenSSL fixture key generation failed".into());
        }
        let private = RsaKeyPair::from_der(&output.stdout).map_err(|_| "fixture key encoding")?;
        // Exactly the DER SEQUENCE and INTEGER headers for 2048 bits, exponent 65537.
        let modulus = private
            .public()
            .as_ref()
            .strip_prefix(&[0x30, 0x82, 1, 10, 2, 0x82, 1, 1, 0])
            .and_then(|bytes| bytes.strip_suffix(&[2, 3, 1, 0, 1]))
            .filter(|bytes| bytes.len() == 256)
            .ok_or("unexpected fixture public key")?;
        let key = Jwk {
            kty: "RSA".into(),
            kid: "current".into(),
            alg: "RS256".into(),
            key_use: "sig".into(),
            n: URL_SAFE_NO_PAD.encode(modulus),
            e: "AQAB".into(),
        };
        let mut policy = Policy {
            issuer: "https://token.actions.githubusercontent.com".into(),
            jwks: Jwks { keys: vec![key] },
            jwks_valid_until: NOW + 3600,
            audience: String::new(),
            subject: "repo:example/shop:environment:production".into(),
            repository: "example/shop".into(),
            repository_id: "1201".into(),
            repository_owner_id: "44".into(),
            environment: "production".into(),
            git_ref: "refs/heads/main".into(),
            event_name: "workflow_dispatch".into(),
            sha: "a".repeat(40),
            workflow_sha: "a".repeat(40),
            job_workflow_sha: "b".repeat(40),
            workflow_ref: "example/shop/.github/workflows/release.yml@refs/heads/main".into(),
            job_workflow_ref: format!(
                "example/platform/.github/workflows/deploy.yml@{}",
                "b".repeat(40)
            ),
            actor: "release-operator".into(),
            actor_id: "502".into(),
            runner_environment: "github-hosted".into(),
            provider_url: "https://issuer.example.com/v1/exchange".into(),
            provider_ca_sha256: format!("sha256:{}", "1".repeat(64)),
            target: "production".into(),
            cluster_binding: "prod-01".into(),
            namespace: "shop-prod".into(),
            domain: "shop".into(),
            purpose: "deploy".into(),
        };
        policy.audience = policy.expected_audience();
        Ok(Self { policy, private })
    }

    fn claims(&self) -> Value {
        let p = &self.policy;
        json!({
            "iss":p.issuer, "aud":p.audience, "sub":p.subject, "jti":"fixture-token-1",
            "iat":NOW - 5, "nbf":NOW - 300, "exp":NOW + 295,
            "repository":p.repository, "repository_id":p.repository_id,
            "repository_owner_id":p.repository_owner_id, "environment":p.environment,
            "ref":p.git_ref, "ref_type":"branch", "event_name":p.event_name, "sha":p.sha,
            "workflow_ref":p.workflow_ref, "workflow_sha":p.workflow_sha,
            "job_workflow_ref":p.job_workflow_ref, "job_workflow_sha":p.job_workflow_sha,
            "actor":p.actor, "actor_id":p.actor_id, "runner_environment":p.runner_environment,
            "run_id":"992299", "run_attempt":"1", "workflow":"Production release",
            "head_ref":"", "base_ref":""
        })
    }

    fn sign(&self, header: &str, payload: &str) -> Test<String> {
        let message = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header),
            URL_SAFE_NO_PAD.encode(payload)
        );
        let mut raw = vec![0; self.private.public().modulus_len()];
        self.private
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                message.as_bytes(),
                &mut raw,
            )
            .map_err(|_| "fixture signing failed")?;
        Ok(format!("{message}.{}", URL_SAFE_NO_PAD.encode(raw)))
    }

    fn jwt(&self) -> Test<String> {
        self.sign(HEADER, &self.claims().to_string())
    }
}

fn grant(exchange: &Exchange) -> Test<Value> {
    let request: Value = serde_json::from_slice(exchange.body())?;
    Ok(json!({
        "schemaVersion":1,"scope":request["scope"],"nonce":request["nonce"],
        "bindingDigest":request["bindingDigest"], "tokenType":"Bearer",
        "accessToken":TOKEN,"issuedAt":NOW,"expiresAt":NOW+60
    }))
}

// A synthetic provider verifies the actual token and receives only the
// serialized request. Production replay protection must be durable.
fn provider(policy: &Policy, body: &[u8], used: &mut BTreeSet<String>) -> Test<Vec<u8>> {
    let request: Value = serde_json::from_slice(body)?;
    let signed = request["subjectToken"].as_str().ok_or("missing token")?;
    let trusted = policy.begin(signed, NOW)?;
    let local: Value = serde_json::from_slice(trusted.body())?;
    for field in [
        "schemaVersion",
        "actor",
        "scope",
        "audience",
        "issuedAt",
        "expiresAt",
    ] {
        if request[field] != local[field] {
            return Err("unbound request".into());
        }
    }
    let expected = compiler_core::digest(&(
        "apsides.dev/provider-exchange/v1",
        &request["actor"],
        &request["scope"],
        &request["audience"],
        &request["nonce"],
        &request["issuedAt"],
        &request["expiresAt"],
    ))?;
    if request["bindingDigest"] != expected || !used.insert(trusted.actor().token_id_digest.clone())
    {
        return Err("replayed or corrupt request".into());
    }
    let mut reply = grant(&trusted)?;
    reply["bindingDigest"] = expected.into();
    reply["nonce"] = request["nonce"].clone();
    Ok(serde_json::to_vec(&reply)?)
}

#[test]
fn real_rs256_exchange_binds_caller_operation_and_one_time_nonce() -> Test {
    let issuer = Issuer::new()?;
    let serialized = serde_json::to_string(&issuer.policy)?;
    let policy: Policy = fleet::decode(&serialized, 131_072, "identity policy")?;
    let jwt = issuer.jwt()?;
    let exchange = policy.begin(&jwt, NOW)?;
    let mut used = BTreeSet::new();
    let bytes = provider(&policy, exchange.body(), &mut used)?;
    let second = policy.begin(&jwt, NOW)?;
    assert!(provider(&policy, second.body(), &mut used).is_err());
    assert!(second.finish(&bytes, NOW + 1).is_err());
    let session = exchange.finish(&bytes, NOW + 1)?;
    assert_eq!(session.expires_at, NOW + 60);
    assert_eq!(session.actor.repository_id, "1201");
    assert_eq!(session.actor.run_attempt, "1");
    assert_eq!(session.scope.purpose, "deploy");
    assert!(session.bearer().eq(TOKEN));
    let audit = serde_json::to_string(&session.actor)?;
    assert!(!audit.contains(&jwt) && !audit.contains(TOKEN) && !audit.contains("fixture-token-1"));
    Ok(())
}

#[test]
fn same_subject_cannot_bypass_independent_claim_checks() -> Test {
    let issuer = Issuer::new()?;
    for (claim, wrong) in [
        ("iss", json!("https://token.actions.example.com")),
        ("aud", json!("read-only")),
        ("aud", json!([issuer.policy.audience])),
        ("sub", json!("untrusted")),
        ("jti", json!("")),
        ("iat", json!(NOW + 1)),
        ("nbf", json!(NOW + 1)),
        ("exp", json!(NOW)),
        ("exp", json!(NOW + 601)),
        ("repository", json!("other/shop")),
        ("repository_id", json!("1202")),
        ("repository_owner_id", json!("45")),
        ("environment", json!("staging")),
        ("ref", json!("refs/pull/1/merge")),
        ("ref_type", json!("tag")),
        ("event_name", json!("pull_request_target")),
        ("head_ref", json!("feature")),
        ("sha", json!("c".repeat(40))),
        ("workflow_ref", json!("unapproved")),
        ("workflow_sha", json!("d".repeat(40))),
        ("job_workflow_ref", json!("not-pinned")),
        ("job_workflow_sha", json!("e".repeat(40))),
        ("actor", json!("fork-author")),
        ("actor_id", json!("503")),
        ("run_id", json!("00")),
        ("run_attempt", json!(1)),
        ("runner_environment", json!("self-hosted")),
    ] {
        let mut claims = issuer.claims();
        claims[claim] = wrong;
        let jwt = issuer.sign(HEADER, &claims.to_string())?;
        assert!(
            issuer.policy.begin(&jwt, NOW).is_err(),
            "accepted altered {claim}"
        );
    }
    let mut claims = issuer.claims();
    claims
        .as_object_mut()
        .ok_or("claims")?
        .remove("job_workflow_sha");
    assert!(
        issuer
            .policy
            .begin(&issuer.sign(HEADER, &claims.to_string())?, NOW)
            .is_err()
    );
    Ok(())
}

#[test]
fn header_algorithm_key_selection_and_signature_are_pinned() -> Test {
    let issuer = Issuer::new()?;
    let other = Issuer::new()?;
    assert!(issuer.policy.begin(&other.jwt()?, NOW).is_err());
    let claims = issuer.claims().to_string();
    for changed in [
        HEADER.replace("RS256", "none"),
        HEADER.replace("RS256", "HS256"),
        HEADER.replace("current", "unknown"),
        HEADER.replace("JWT", "other"),
        HEADER.replace('{', r#"{"alg":"RS256","#),
        HEADER.replace('{', r#"{"jku":"https://other.example.com/keys","#),
    ] {
        assert!(
            issuer
                .policy
                .begin(&issuer.sign(&changed, &claims)?, NOW)
                .is_err()
        );
    }
    let duplicate = claims.replacen('{', r#"{"actor":"unexpected","#, 1);
    assert!(
        issuer
            .policy
            .begin(&issuer.sign(HEADER, &duplicate)?, NOW)
            .is_err()
    );
    let jwt = issuer.jwt()?;
    let (data, sig) = jwt.rsplit_once('.').ok_or("compact token")?;
    let mut altered = URL_SAFE_NO_PAD.decode(sig)?;
    *altered.first_mut().ok_or("empty signature")? ^= 1;
    let tampered = format!("{data}.{}", URL_SAFE_NO_PAD.encode(altered));
    for raw in ["..", "not-a-jwt", &tampered, &"x".repeat(32_769)] {
        assert!(issuer.policy.begin(raw, NOW).is_err());
    }
    Ok(())
}

#[test]
fn provider_reply_is_exact_time_bounded_and_redacted() -> Test {
    let issuer = Issuer::new()?;
    let token = issuer.jwt()?;
    for (path, wrong) in [
        ("schemaVersion", json!(2)),
        ("nonce", json!("replay")),
        ("bindingDigest", json!("other")),
        ("tokenType", json!("Basic")),
        ("issuedAt", json!(NOW - 1)),
        ("issuedAt", json!(NOW + 3)),
        ("expiresAt", json!(NOW + 1)),
        ("expiresAt", json!(NOW + 296)),
        ("accessToken", json!(token)),
        ("accessToken", json!(format!("{TOKEN}\nnew-header"))),
        ("extra", json!(TOKEN)),
        (
            "scope",
            json!([
                "production",
                "prod-01",
                "shop-prod",
                "shop",
                "production",
                "deploy"
            ]),
        ),
        ("scope.purpose", json!("retire")),
        ("scope.target", json!("other")),
        ("scope.namespace", json!("other")),
        ("scope.domain", json!("other")),
        ("scope.clusterBinding", json!("other")),
        ("scope.environment", json!("other")),
    ] {
        let exchange = issuer.policy.begin(&token, NOW)?;
        let mut reply = grant(&exchange)?;
        if let Some(k) = path.strip_prefix("scope.") {
            reply["scope"][k] = wrong;
        } else {
            reply[path] = wrong;
        }
        let error = exchange
            .finish(&serde_json::to_vec(&reply)?, NOW + 1)
            .err()
            .ok_or("invalid grant accepted")?;
        assert!(!error.to_string().contains(TOKEN));
        assert!(!error.to_string().contains(&token));
    }
    let exchange = issuer.policy.begin(&token, NOW)?;
    let duplicate = grant(&exchange)?
        .to_string()
        .replacen('{', r#"{"tokenType":"Bearer","#, 1);
    assert!(exchange.finish(duplicate.as_bytes(), NOW + 1).is_err());
    let exchange = issuer.policy.begin(&token, NOW)?;
    let response = serde_json::to_vec(&grant(&exchange)?)?;
    assert!(exchange.finish(&response, NOW + 60).is_err());
    Ok(())
}

#[test]
fn supported_roles_have_distinct_audiences_and_no_token_reuse() -> Test {
    let mut issuer = Issuer::new()?;
    let deploy_token = issuer.jwt()?;
    let mut seen = BTreeSet::new();
    for purpose in ["capture", "verify", "deploy", "retire", "publish"] {
        issuer.policy.purpose = purpose.to_owned();
        issuer.policy.audience = issuer.policy.expected_audience();
        assert!(seen.insert(issuer.policy.audience.clone()));
        if purpose != "deploy" {
            assert!(issuer.policy.begin(&deploy_token, NOW).is_err());
        }
        let exchange = issuer.policy.begin(&issuer.jwt()?, NOW)?;
        let bytes = serde_json::to_vec(&grant(&exchange)?)?;
        assert_eq!(exchange.finish(&bytes, NOW)?.scope.purpose, purpose);
    }
    issuer.policy.purpose = "admin".into();
    issuer.policy.audience = issuer.policy.expected_audience();
    assert!(issuer.policy.validate(NOW).is_err());
    Ok(())
}

#[test]
fn unsafe_configuration_and_expired_signing_pins_fail_closed() -> Test {
    let issuer = Issuer::new()?;
    let p = issuer.policy;
    for raw in [
        "http://issuer.example.com/v1",
        "https://user@issuer.example.com/v1",
        "https://issuer.example.com/v1?redirect=other",
        "https://issuer.example.com/#frag",
        "https://issuer.example.com/v1/%2fsecret",
        "https://issuer.example.com/v1/../secret",
    ] {
        let mut invalid = p.clone();
        invalid.provider_url = raw.into();
        assert!(invalid.validate(NOW).is_err());
    }
    let mut duplicate = p.clone();
    duplicate.jwks.keys.extend(p.jwks.keys.clone());
    assert!(duplicate.validate(NOW).is_err());
    for (field, value) in [
        ("issuer", json!("https://other.example.com")),
        ("jwksValidUntil", json!(NOW)),
        ("audience", json!("global")),
        ("providerCaSha256", json!("missing")),
        ("gitRef", json!("refs/pull/7/head")),
        ("eventName", json!("pull_request_target")),
        ("workflowSha", json!("main")),
        (
            "jobWorkflowRef",
            json!("example/platform/.github/workflows/deploy.yml@main"),
        ),
        ("jobWorkflowSha", json!("c".repeat(40))),
    ] {
        let mut invalid = serde_json::to_value(&p)?;
        invalid[field] = value;
        assert!(
            serde_json::from_value::<Policy>(invalid)?
                .validate(NOW)
                .is_err()
        );
    }
    for (field, value) in [
        ("kty", json!("EC")),
        ("alg", json!("none")),
        ("use", json!("enc")),
        ("n", json!("AQAB")),
        ("e", json!("AAEAAQ")),
    ] {
        let mut invalid = serde_json::to_value(&p)?;
        invalid["jwks"]["keys"][0][field] = value;
        assert!(
            serde_json::from_value::<Policy>(invalid)?
                .validate(NOW)
                .is_err()
        );
    }
    Ok(())
}
