//! The disposable API runner provisions scoped credentials, the read-only
//! platform records and an empty, uniquely marked registry. Only the registry
//! is writable. The claim, audit and review blob stores are in memory.
use super::*;
use k8s_openapi::api::core::v1::ConfigMap;
use kube::{Api, Config, api::PostParams};
use serde::Deserialize;
use std::{io::Read as _, time::Duration};

const NAME: &str = "apsides-registry-workload";

#[test]
#[ignore = "fixture data for examples/fleet/drill/registry.py"]
fn controls() -> TestResult {
    let controls = json!({
        "apsides-deploy-identity-example": fixture_deployment_identity(),
        "apsides-policy-example": policy(&plan()?),
        "apsides-trust-example": {"platform":"approved"},
    });
    println!("CONTROLS {controls}");
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    port: u16,
    ca: Vec<u8>,
    credential: String,
    registry: String,
}

impl Input {
    fn client(&self) -> TestResult<Client> {
        platform::install_rustls_ring_provider()?;
        let mut cfg = Config::new(format!("https://127.0.0.1:{}", self.port).parse()?);
        cfg.root_cert = Some(vec![self.ca.clone()]);
        cfg.auth_info.token = Some(self.credential.clone().into());
        cfg.default_retry = false;
        cfg.connect_timeout = Some(Duration::from_secs(5));
        cfg.read_timeout = Some(Duration::from_secs(10));
        cfg.write_timeout = Some(Duration::from_secs(10));
        Ok(Client::try_from(cfg)?)
    }
}

async fn initialize(input: &Input) -> TestResult<TransitionSession> {
    let client = input.client()?;
    let api: Api<ConfigMap> = Api::namespaced(client.clone(), "control");
    let mut object = api.get(NAME).await?;
    if object.metadata.uid.as_ref() != Some(&input.registry)
        || object
            .metadata
            .annotations
            .as_ref()
            .and_then(|a| a.get("apsides.dev/lab"))
            .map(String::as_str)
            != Some("recovery-race")
        || object.data.as_ref().is_some_and(|d| !d.is_empty())
        || object.binary_data.as_ref().is_some_and(|d| !d.is_empty())
    {
        return Err("requires the exact empty, marked registry created by the lab".into());
    }
    let identity = crate::store::decode_state::<DeploymentIdentity>(
        &api.get("apsides-deploy-identity-example").await?,
    )?;
    assert_eq!(identity.value, fixture_deployment_identity());
    let id = deploy::allocation_names(&input.registry, 1)?.transition_id;
    let (mut registry, _, _, _, _) = staged_initial_in(&input.registry)?;
    let entry = registry
        .transitions
        .get_mut(&id)
        .ok_or("missing staged transition")?;
    entry
        .executor_binding
        .identity_approval_uid
        .clone_from(&identity.uid);
    entry
        .executor_binding
        .identity_approval_resource_version
        .clone_from(&identity.resource_version);
    // The API-assigned UID and revision also contribute to the capacity
    // reservation. Calculate the final envelope before publishing it.
    registry.admit(&id)?;
    let state = registry_object(&registry, &input.registry, "1")?;
    object.data = Some(serde_json::from_value(state["data"].clone())?);
    api.replace(NAME, &PostParams::default(), &object).await?;

    let platform = registry
        .bind(client, "control", "workload", "cluster-a", &id)?
        .with_test_issued_identity(identity, FIXTURE_CREDENTIAL_EXPIRY)?
        .with_test_trust(&digest(&json!({"platform":"approved"}))?)?;
    Ok(TransitionSession::for_test(platform, &id))
}

#[tokio::test]
#[ignore = "requires an isolated API supplied by examples/fleet/drill/registry.py"]
async fn competing_claims() -> TestResult {
    let input: Input = serde_json::from_reader(std::io::stdin().lock().take(64 * 1024))?;
    let session = initialize(&input).await?;
    let before = session.resolve().await?;
    let point = before
        .stored()
        .recovery_point(&before.registry().resource_version)?;
    assert_eq!(point.phase, Phase::Staged);
    let ticket = digest(&("recovery", &point))?;
    // Both workers pass the initial read. The API server must choose exactly
    // one and the rejected worker must not reload and retry its stale claim.
    let first = session.prepare_recovery(&point, &ticket).await?;
    let peer = session.prepare_recovery(&point, &ticket).await?;
    let ((Ok(()), Err(loser)) | (Err(loser), Ok(()))) = tokio::join!(first.claim(), peer.claim())
    else {
        return Err("expected exactly one successful recovery claim".into());
    };
    assert!(
        matches!(loser, Error::Kubernetes(kube::Error::Api(ref response)) if response.code == 409)
    );
    let after = session.resolve().await?;
    assert_eq!(after.registry().uid, before.registry().uid);
    assert_ne!(
        after.registry().resource_version,
        before.registry().resource_version
    );
    assert_eq!(after.registry().value, before.registry().value);
    assert!(session.prepare_recovery(&point, &ticket).await.is_err());
    let fresh = after
        .stored()
        .recovery_point(&after.registry().resource_version)?;
    assert!(session.prepare_recovery(&fresh, &ticket).await.is_err());
    let report = json!({
        "before": point, "after": fresh, "ticket": ticket,
        "successfulClaims": 1, "loser": 409, "replay": "held"
    });
    println!("RESULT {report}");
    Ok(())
}
