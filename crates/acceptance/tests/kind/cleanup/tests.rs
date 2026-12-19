//! Cleanup observer regressions that need no cluster.
use super::*;
use test_cluster::process::Invocation;

#[tokio::test]
async fn early_exit_ends_polling_and_preserves_the_diagnostic() -> Result {
    let mut running = Invocation::new("sh")
        .args(["-c", "echo 'staging failed' >&2; exit 1"])
        .spawn()?;
    tokio::time::timeout(
        Duration::from_secs(5),
        wait_for_pending_or_exit(&mut running, "original", async || Ok(None)),
    )
    .await
    .map_err(|_| Error::Check("polling continued after aps exited".into()))??;
    let (stop, output) = running.kill().await?;
    assert_eq!(stop, Ending::Exited { success: false });
    assert_eq!(output.stderr.trim(), "staging failed");
    Ok(())
}

#[tokio::test]
async fn pending_requires_deletion_of_the_original_uid() -> Result {
    let mut running = Invocation::new("sh")
        .args(["-c", "echo 'cleanup remains pending' >&2; exec sleep 30"])
        .spawn()?;
    let mut reads = 0;
    tokio::time::timeout(
        Duration::from_secs(10),
        wait_for_pending_or_exit(&mut running, "original", async || {
            reads += 1;
            let uid = if reads == 2 {
                "replacement"
            } else {
                "original"
            };
            let mut object = json!({"metadata": {"uid": uid}});
            if reads > 1 {
                object["metadata"]["deletionTimestamp"] = json!("2026-01-01T00:00:00Z");
            }
            Ok(Some(object))
        }),
    )
    .await
    .map_err(|_| Error::Check("pending cleanup was not observed".into()))??;
    let (stop, _) = running.kill().await?;
    assert_eq!(stop, Ending::Killed);
    assert_eq!(reads, 3);
    Ok(())
}

#[test]
fn release_only_removes_the_test_finalizer_from_the_original_deleting_backup() -> Result {
    let mut backup = json!({"metadata": {
        "uid": "original", "resourceVersion": "17",
        "deletionTimestamp": "2026-01-01T00:00:00Z", "finalizers": [FINALIZER],
    }});
    for (field, value) in [
        ("uid", json!("replacement")),
        ("deletionTimestamp", Value::Null),
        ("finalizers", json!([FINALIZER, "example.org/other"])),
        ("finalizers", json!([])),
    ] {
        let mut changed = backup.clone();
        changed["metadata"][field] = value;
        let before = changed.clone();
        assert!(release_hold(&mut changed, "original").is_err());
        assert_eq!(changed, before);
    }
    release_hold(&mut backup, "original")?;
    assert_eq!(backup["metadata"]["finalizers"], json!([]));
    assert_eq!(backup["metadata"]["resourceVersion"], "17");
    Ok(())
}

#[test]
fn only_a_single_matching_releasing_claim_proves_the_pin() {
    let mut claim = ProtectedClaim {
        identity: deploy::ResourceIdentity {
            api_group: CLEANUP_GROUP.into(),
            resource: CLEANUP_RESOURCE.into(),
            namespace: WORKLOAD_NAMESPACE.into(),
            name: CLEANUP_NAME.into(),
        },
        domain_id: DOMAIN.into(),
        generation_id: "previous".into(),
        transition_id: "successor".into(),
        state: ClaimState::Releasing,
        uid: Some("original".into()),
    };
    let pins =
        |claim: &ProtectedClaim| releasing(std::slice::from_ref(claim), "successor", "original");
    assert!(pins(&claim));
    assert!(!releasing(
        &[claim.clone(), claim.clone()],
        "successor",
        "original"
    ));
    assert!(!releasing(
        std::slice::from_ref(&claim),
        "other",
        "original"
    ));
    assert!(!releasing(
        std::slice::from_ref(&claim),
        "successor",
        "replacement"
    ));
    claim.identity.namespace = "elsewhere".into();
    assert!(!pins(&claim));
}
