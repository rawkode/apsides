mod api;
use super::*;
use deploy::{Phase, RecoveryPoint};

fn recovery_fixture() -> TestResult<(TransitionSession, Calls)> {
    let (registry, _, policy, trust, _) = staged_initial_fixture()?;
    let (client, calls) = stateful_wire(vec![
        registry_object(&registry, REGISTRY_UID, "42")?,
        object("apsides-policy-example", &policy, "policy-uid", "44")?,
        object("apsides-trust-example", &trust, "trust-uid", "43")?,
    ])?;
    let client = registry.bind(client, "control", "workload", "cluster-a", TRANSITION_A)?;
    Ok((TransitionSession::for_test(client, TRANSITION_A), calls))
}

#[tokio::test]
async fn a_recovery_claim_only_consumes_the_reviewed_version_and_preserves_state() -> TestResult {
    let (session, calls) = recovery_fixture()?;
    let before = session.resolve().await?;
    let expected = before
        .stored()
        .recovery_point(&before.registry().resource_version)?;
    let ticket = digest(&"ticket")?;
    assert_eq!(expected.phase, Phase::Staged);
    let claim = session.prepare_recovery(&expected, &ticket).await?;
    assert!(
        calls
            .lock()
            .map_err(|_| "calls")?
            .iter()
            .all(|(method, _, _)| method == "GET")
    );
    claim.claim().await?;
    let after = session.resolve().await?;
    assert_eq!(before.registry().value, after.registry().value);
    assert_eq!(after.registry().resource_version, "43");
    assert!(session.prepare_recovery(&expected, &ticket).await.is_err());
    assert!(
        session
            .prepare_recovery(&expected, &digest(&"other")?)
            .await
            .is_err()
    );
    let observed = after
        .stored()
        .recovery_point(&after.registry().resource_version)?;
    assert!(session.prepare_recovery(&observed, &ticket).await.is_err());
    let requests = calls.lock().map_err(|_| "calls")?;
    let mut writes = requests.iter().filter(|(method, _, _)| method != "GET");
    let (method, path, body) = writes.next().ok_or("missing claim")?;
    assert!(writes.next().is_none());
    assert_eq!(method, "PUT");
    assert_eq!(
        path.split('?').next(),
        Some("/api/v1/namespaces/control/configmaps/apsides-registry-workload")
    );
    assert_eq!(
        body["metadata"]["annotations"]["apsides.dev/recovery-ticket"],
        ticket
    );
    assert_eq!(body["metadata"]["resourceVersion"], "42");
    assert_eq!(body["metadata"]["uid"], REGISTRY_UID);
    Ok(())
}

#[tokio::test]
async fn stale_partial_or_mismatched_recovery_evidence_never_writes() -> TestResult {
    let (session, calls) = recovery_fixture()?;
    let stored = session.resolve().await?;
    let point = stored
        .stored()
        .recovery_point(&stored.registry().resource_version)?;
    let ticket = digest(&"ticket")?;
    for wrong in [
        RecoveryPoint {
            phase: Phase::Blocked,
            ..point.clone()
        },
        RecoveryPoint {
            phase: Phase::Committed,
            ..point.clone()
        },
        RecoveryPoint {
            phase: Phase::Planned,
            ..point.clone()
        },
        RecoveryPoint {
            revision: point.revision + 1,
            ..point.clone()
        },
        RecoveryPoint {
            registry_uid: "another".into(),
            ..point.clone()
        },
        RecoveryPoint {
            logical_executor: "other".into(),
            ..point.clone()
        },
        RecoveryPoint {
            resource_version: "41".into(),
            ..point.clone()
        },
        RecoveryPoint {
            drain_started: true,
            ..point.clone()
        },
        RecoveryPoint {
            stored_digest: digest(&"unrelated")?,
            ..point.clone()
        },
    ] {
        assert!(session.prepare_recovery(&wrong, &ticket).await.is_err());
    }
    assert!(session.prepare_recovery(&point, "bad").await.is_err());
    assert!(
        calls
            .lock()
            .map_err(|_| "calls")?
            .iter()
            .all(|(method, _, _)| method == "GET")
    );
    Ok(())
}
