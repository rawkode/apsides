use workflow::{
    CallStatus, EffectOutcome, Error, Journal, MAX_ARGUMENT_BYTES, MAX_EFFECTS, MAX_JOURNAL_BYTES,
    MAX_RESULT_BYTES, MAX_TIMESTAMP_MILLIS, ReplayState, RunIdentity, RunStatus, TimerStatus,
};

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

fn identity() -> RunIdentity {
    RunIdentity {
        cluster_binding: "cluster-a".into(),
        domain_id: "catalog".into(),
        middleware_id: "deploy-strategy".into(),
        target_id: "api".into(),
        run_id: "run-42".into(),
        generation_id: "generation-3".into(),
        bundle_sha256: "1".repeat(64),
        config_digest: format!("sha256:{}", "2".repeat(64)),
        desired_revision: format!("sha256:{}", "3".repeat(64)),
    }
}

fn reload(journal: &Journal) -> TestResult<Journal> {
    Ok(Journal::from_bytes(
        &journal.to_bytes()?,
        journal.identity(),
    )?)
}

#[test]
fn completed_and_failed_effects_replay_without_another_dispatch() -> TestResult {
    let initial = Journal::new(identity())?;
    assert_eq!(
        initial.call_status(0, "variant.apply", b"replicas=1")?,
        CallStatus::New
    );

    let prepared = initial.prepare_call(0, 0, "variant.apply", b"replicas=1")?;
    let prepared = reload(&prepared)?;
    assert_eq!(prepared.revision(), 1);
    assert_eq!(
        prepared.call_status(0, "variant.apply", b"replicas=1")?,
        CallStatus::Prepared
    );
    assert_eq!(
        prepared.call_status(1, "route", b"green"),
        Err(Error::EffectState)
    );
    assert_eq!(
        prepared.replay()?.finish(1, true).err(),
        Some(Error::ReplayMismatch)
    );

    let dispatched = prepared.dispatch_call(1, 0, "variant.apply", b"replicas=1")?;
    let dispatched = reload(&dispatched)?;
    assert_eq!(
        dispatched.call_status(0, "variant.apply", b"replicas=1")?,
        CallStatus::Dispatched
    );
    let completed = dispatched.complete_call(
        2,
        0,
        "variant.apply",
        b"replicas=1",
        EffectOutcome::Success(b"uid-1".to_vec()),
    )?;
    let completed = reload(&completed)?;
    assert_eq!(
        completed.call_status(0, "variant.apply", b"replicas=1")?,
        CallStatus::Completed(EffectOutcome::Success(b"uid-1".to_vec()))
    );
    assert_eq!(
        completed
            .dispatch_call(3, 0, "variant.apply", b"replicas=1")
            .err(),
        Some(Error::EffectState)
    );

    let prepared = completed.prepare_call(3, 1, "fetch", b"query-a")?;
    let dispatched = prepared.dispatch_call(4, 1, "fetch", b"query-a")?;
    let failure = EffectOutcome::Failure(b"query failed".to_vec());
    let failed_call = dispatched.complete_call(5, 1, "fetch", b"query-a", failure.clone())?;
    let reloaded = reload(&failed_call)?;
    assert_eq!(
        reloaded.call_status(1, "fetch", b"query-a")?,
        CallStatus::Completed(failure)
    );
    let mut replay = reloaded.replay()?;
    assert!(matches!(
        replay.call("variant.apply", b"replicas=1")?,
        CallStatus::Completed(_)
    ));
    assert!(matches!(
        replay.call("fetch", b"query-a")?,
        CallStatus::Completed(_)
    ));
    let finished = replay.finish(6, false)?;
    assert_eq!(finished.status(), RunStatus::Failed);
    assert_eq!(
        finished.call_status(0, "variant.apply", b"replicas=1")?,
        CallStatus::Completed(EffectOutcome::Success(b"uid-1".to_vec()))
    );
    assert_eq!(
        finished.prepare_call(7, 2, "route", b"green").err(),
        Some(Error::NotRunning)
    );
    Ok(())
}

#[test]
fn mismatched_reordered_and_superseded_calls_are_rejected() -> TestResult {
    let initial = Journal::new(identity())?;
    let prepared = initial.prepare_call(0, 0, "apply", b"v1")?;
    let dispatched = prepared.dispatch_call(1, 0, "apply", b"v1")?;
    let completed =
        dispatched.complete_call(2, 0, "apply", b"v1", EffectOutcome::Success(Vec::new()))?;
    assert_eq!(
        completed.call_status(0, "route", b"v1"),
        Err(Error::ReplayMismatch)
    );
    assert_eq!(
        completed.call_status(0, "apply", b"v2"),
        Err(Error::ReplayMismatch)
    );
    assert_eq!(completed.timer_status(0, 10), Err(Error::ReplayMismatch));
    assert_eq!(
        completed.call_status(2, "route", b"green"),
        Err(Error::OutOfSequence)
    );
    assert_eq!(
        completed.prepare_call(2, 1, "route", b"green").err(),
        Some(Error::RevisionConflict)
    );

    let bytes = completed.to_bytes()?;
    for changed in [
        "run",
        "generation",
        "desired",
        "bundle",
        "config",
        "target",
        "domain",
        "middleware",
        "cluster",
    ] {
        let mut other = identity();
        match changed {
            "run" => other.run_id = "other-run".into(),
            "generation" => other.generation_id = "other-generation".into(),
            "desired" => other.desired_revision = format!("sha256:{}", "4".repeat(64)),
            "bundle" => other.bundle_sha256 = "4".repeat(64),
            "config" => other.config_digest = format!("sha256:{}", "4".repeat(64)),
            "target" => other.target_id = "other-target".into(),
            "domain" => other.domain_id = "other-domain".into(),
            "middleware" => other.middleware_id = "other-middleware".into(),
            "cluster" => other.cluster_binding = "other-cluster".into(),
            _ => return Err("unexpected test case".into()),
        }
        assert_eq!(
            Journal::from_bytes(&bytes, &other).err(),
            Some(Error::IdentityMismatch)
        );
    }
    Ok(())
}

#[test]
fn replay_must_consume_the_complete_prefix_even_when_errors_are_caught() -> TestResult {
    let owned_replay = {
        let journal = Journal::new(identity())?;
        journal.replay()?
    };
    assert_eq!(owned_replay.finish(0, true)?.status(), RunStatus::Succeeded);
    let initial = Journal::new(identity())?;
    let mut new_replay = initial.replay()?;
    assert_eq!(new_replay.state(), ReplayState::Active);
    assert_eq!(new_replay.next_index(), 0);
    assert_eq!(new_replay.call("apply", b"first")?, CallStatus::New);
    assert_eq!(new_replay.state(), ReplayState::Suspended);
    assert_eq!(
        new_replay.finish(0, true).err(),
        Some(Error::ReplayMismatch)
    );

    let prepared = initial.prepare_call(0, 0, "apply", b"first")?;
    let dispatched = prepared.dispatch_call(1, 0, "apply", b"first")?;
    let first =
        dispatched.complete_call(2, 0, "apply", b"first", EffectOutcome::Success(Vec::new()))?;
    let prepared = first.prepare_call(3, 1, "route", b"second")?;
    let dispatched = prepared.dispatch_call(4, 1, "route", b"second")?;
    let both =
        dispatched.complete_call(5, 1, "route", b"second", EffectOutcome::Success(Vec::new()))?;

    let mut shortened = both.replay()?;
    assert!(matches!(
        shortened.call("apply", b"first")?,
        CallStatus::Completed(_)
    ));
    assert_eq!(shortened.next_index(), 1);
    assert_eq!(shortened.finish(6, true).err(), Some(Error::ReplayMismatch));

    let mut reordered = both.replay()?;
    assert_eq!(
        reordered.call("route", b"second"),
        Err(Error::ReplayMismatch)
    );
    assert_eq!(reordered.state(), ReplayState::Rejected);
    assert_eq!(reordered.call("apply", b"first"), Err(Error::EffectState));
    assert_eq!(reordered.finish(6, true).err(), Some(Error::ReplayMismatch));

    let mut exact = both.replay()?;
    assert!(matches!(
        exact.call("apply", b"first")?,
        CallStatus::Completed(_)
    ));
    assert!(matches!(
        exact.call("route", b"second")?,
        CallStatus::Completed(_)
    ));
    assert_eq!(exact.finish(6, true)?.status(), RunStatus::Succeeded);
    Ok(())
}

#[test]
fn unknown_effect_is_terminal_and_never_blindly_retried() -> TestResult {
    let prepared = Journal::new(identity())?.prepare_call(0, 0, "external.write", b"body")?;
    assert_eq!(
        prepared
            .complete_call(
                1,
                0,
                "external.write",
                b"body",
                EffectOutcome::Success(Vec::new())
            )
            .err(),
        Some(Error::EffectState)
    );
    let dispatched = prepared.dispatch_call(1, 0, "external.write", b"body")?;
    let recovered = reload(&dispatched)?;
    assert_eq!(
        recovered.call_status(0, "external.write", b"body")?,
        CallStatus::Dispatched
    );
    assert_eq!(
        recovered
            .dispatch_call(2, 0, "external.write", b"body")
            .err(),
        Some(Error::EffectState)
    );
    let blocked = recovered.mark_unknown(2, 0, "external.write", b"body")?;
    let blocked = reload(&blocked)?;
    assert_eq!(blocked.status(), RunStatus::Blocked);
    assert_eq!(
        blocked.call_status(0, "external.write", b"body")?,
        CallStatus::Unknown
    );
    assert_eq!(
        blocked
            .complete_call(
                3,
                0,
                "external.write",
                b"body",
                EffectOutcome::Success(Vec::new())
            )
            .err(),
        Some(Error::EffectState)
    );
    let mut replay = blocked.replay()?;
    assert_eq!(replay.call("external.write", b"body")?, CallStatus::Unknown);
    assert_eq!(replay.finish(3, true).err(), Some(Error::ReplayMismatch));
    assert_eq!(
        blocked.prepare_call(3, 1, "route", b"new").err(),
        Some(Error::NotRunning)
    );
    Ok(())
}

#[test]
fn timer_deadline_is_stable_and_backward_time_cannot_complete_it() -> TestResult {
    let timer = Journal::new(identity())?.start_timer(0, 0, 500, 1_000)?;
    let timer = reload(&timer)?;
    assert_eq!(
        timer.timer_status(0, 500)?,
        TimerStatus::Pending {
            deadline_millis: 1_500
        }
    );
    assert_eq!(
        timer.complete_timer(1, 0, 500, 999).err(),
        Some(Error::TimerNotReady)
    );
    assert_eq!(
        timer.complete_timer(1, 0, 500, 1_499).err(),
        Some(Error::TimerNotReady)
    );
    assert_eq!(
        timer.complete_timer(1, 0, 499, 1_500).err(),
        Some(Error::ReplayMismatch)
    );
    let elapsed = timer.complete_timer(1, 0, 500, 1_500)?;
    let elapsed = reload(&elapsed)?;
    assert_eq!(
        elapsed.timer_status(0, 500)?,
        TimerStatus::Completed {
            deadline_millis: 1_500
        }
    );
    let mut replay = elapsed.replay()?;
    assert!(matches!(replay.timer(500)?, TimerStatus::Completed { .. }));
    assert_eq!(replay.finish(2, true)?.status(), RunStatus::Succeeded);
    assert_eq!(
        Journal::new(identity())?
            .start_timer(0, 0, 1, MAX_TIMESTAMP_MILLIS)
            .err(),
        Some(Error::InvalidDeadline)
    );
    assert_eq!(
        Journal::new(identity())?
            .start_timer(0, 0, u64::MAX, 1)
            .err(),
        Some(Error::InvalidDeadline)
    );
    assert_eq!(
        timer.complete_timer(1, 0, 500, u64::MAX).err(),
        Some(Error::InvalidDeadline)
    );
    Ok(())
}

fn modified(journal: &Journal, change: impl FnOnce(&mut serde_json::Value)) -> TestResult<Vec<u8>> {
    let mut value: serde_json::Value = serde_json::from_slice(&journal.to_bytes()?)?;
    change(&mut value);
    Ok(serde_json::to_vec(&value)?)
}

#[test]
fn strict_decode_rejects_corruption_and_inconsistent_graphs() -> TestResult {
    let initial = Journal::new(identity())?;
    let prepared = initial.prepare_call(0, 0, "apply", b"v1")?;
    let dispatched = prepared.dispatch_call(1, 0, "apply", b"v1")?;
    let completed =
        dispatched.complete_call(2, 0, "apply", b"v1", EffectOutcome::Success(b"ok".to_vec()))?;
    let pending_second = completed.start_timer(3, 1, 5, 100)?;
    let bytes = pending_second.to_bytes()?;
    assert_eq!(
        Journal::from_bytes(&bytes[..bytes.len() - 1], &identity()).err(),
        Some(Error::InvalidEncoding)
    );
    assert_eq!(
        Journal::from_bytes(b"{\"a\":1,\"a\":2}", &identity()).err(),
        Some(Error::InvalidEncoding)
    );
    let unknown = modified(&pending_second, |value| value["unexpected"] = true.into())?;
    assert_eq!(
        Journal::from_bytes(&unknown, &identity()).err(),
        Some(Error::InvalidEncoding)
    );

    let corruptions: Vec<serde_json::Value> = vec![
        serde_json::json!(["index", 7]),
        serde_json::json!(["digest", "sha256:not-a-digest"]),
        serde_json::json!(["state", "prepared"]),
        serde_json::json!(["revision", 99]),
        serde_json::json!(["deadline", 106]),
        serde_json::json!(["status", "succeeded"]),
        serde_json::json!(["result", "%%%"]),
    ];
    for corruption in corruptions {
        let case = corruption[0].as_str().ok_or("missing test case")?;
        let bytes = modified(&pending_second, |value| match case {
            "index" => value["entries"][1]["index"] = corruption[1].clone(),
            "digest" => value["entries"][0]["command"]["argumentsDigest"] = corruption[1].clone(),
            "state" => value["entries"][0]["state"] = serde_json::json!({"status":"prepared"}),
            "revision" => value["revision"] = corruption[1].clone(),
            "deadline" => value["entries"][1]["command"]["deadlineMillis"] = corruption[1].clone(),
            "status" => value["status"] = corruption[1].clone(),
            "result" => value["entries"][0]["state"]["outcome"]["bytes"] = corruption[1].clone(),
            _ => {}
        })?;
        assert!(
            Journal::from_bytes(&bytes, &identity()).is_err(),
            "corruption {case} was accepted"
        );
    }
    Ok(())
}

#[test]
fn bounds_reserve_a_full_result_before_an_effect_can_be_dispatched() -> TestResult {
    let initial = Journal::new(identity())?;
    assert_eq!(
        initial
            .prepare_call(0, 0, "apply", &vec![0; MAX_ARGUMENT_BYTES + 1])
            .err(),
        Some(Error::ValueTooLarge)
    );
    assert_eq!(
        Journal::from_bytes(&vec![b' '; MAX_JOURNAL_BYTES + 1], &identity()).err(),
        Some(Error::Capacity)
    );
    let mut journal = initial;
    let mut count = 0_u32;
    loop {
        let next = journal.prepare_call(journal.revision(), count, "fetch", b"query");
        let prepared = match next {
            Ok(prepared) => prepared,
            Err(Error::Capacity) => break,
            Err(error) => return Err(error.into()),
        };
        let dispatched = prepared.dispatch_call(prepared.revision(), count, "fetch", b"query")?;
        assert_eq!(
            dispatched
                .complete_call(
                    dispatched.revision(),
                    count,
                    "fetch",
                    b"query",
                    EffectOutcome::Success(vec![0; MAX_RESULT_BYTES + 1])
                )
                .err(),
            Some(Error::ValueTooLarge)
        );
        journal = dispatched.complete_call(
            dispatched.revision(),
            count,
            "fetch",
            b"query",
            EffectOutcome::Failure(vec![255; MAX_RESULT_BYTES]),
        )?;
        count = count.checked_add(1).ok_or("count overflow")?;
        if usize::try_from(count)? > MAX_EFFECTS {
            return Err("effect bound was exceeded".into());
        }
    }
    assert!(count > 0);
    let journal = reload(&journal)?;
    let mut replay = journal.replay()?;
    for _ in 0..count {
        assert!(matches!(
            replay.call("fetch", b"query")?,
            CallStatus::Completed(_)
        ));
    }
    assert_eq!(
        replay.finish(journal.revision(), true)?.status(),
        RunStatus::Succeeded
    );
    Ok(())
}

#[test]
fn result_bytes_never_appear_in_journal_error_or_debug_output() -> TestResult {
    let outcome = EffectOutcome::Failure(b"sensitive-token".to_vec());
    assert!(!format!("{outcome:?}").contains("sensitive-token"));
    let initial = Journal::new(identity())?;
    let error = initial
        .prepare_call(0, 0, "bad kind sensitive-token", b"secret")
        .err()
        .ok_or("expected error")?;
    assert!(!format!("{error:?} {error}").contains("sensitive-token"));
    Ok(())
}

#[test]
fn successor_validation_allows_only_one_exact_state_transition() -> TestResult {
    let initial = Journal::new(identity())?;
    let prepared = initial.prepare_call(0, 0, "apply", b"first")?;
    prepared.validate_successor(&initial)?;
    let dispatched = prepared.dispatch_call(1, 0, "apply", b"first")?;
    dispatched.validate_successor(&prepared)?;
    let completed = dispatched.complete_call(
        2,
        0,
        "apply",
        b"first",
        EffectOutcome::Success(b"ok".to_vec()),
    )?;
    completed.validate_successor(&dispatched)?;
    let call = completed
        .completed_call_from(&dispatched)?
        .ok_or("missing completion")?;
    assert_eq!(call.index, 0);
    assert_eq!(call.outcome, EffectOutcome::Success(b"ok".to_vec()));
    assert!(call.matches("apply", b"first")?);
    assert!(!call.matches("apply", b"different")?);
    assert!(!call.matches("route", b"first")?);
    assert!(dispatched.completed_call_from(&prepared)?.is_none());
    let timer = completed.start_timer(3, 1, 5, 100)?;
    timer.validate_successor(&completed)?;
    let elapsed = timer.complete_timer(4, 1, 5, 105)?;
    elapsed.validate_successor(&timer)?;
    assert!(elapsed.completed_call_from(&timer)?.is_none());
    let mut replay = elapsed.replay()?;
    assert!(matches!(
        replay.call("apply", b"first")?,
        CallStatus::Completed(_)
    ));
    assert!(matches!(replay.timer(5)?, TimerStatus::Completed { .. }));
    let finished = replay.finish(5, true)?;
    finished.validate_successor(&elapsed)?;
    assert_eq!(
        finished.validate_successor(&completed),
        Err(Error::InvalidTransition)
    );
    assert_eq!(
        completed.validate_successor(&completed),
        Err(Error::InvalidTransition)
    );

    let unknown = dispatched.mark_unknown(2, 0, "apply", b"first")?;
    unknown.validate_successor(&dispatched)?;
    assert!(unknown.completed_call_from(&dispatched)?.is_none());
    let failed = dispatched.complete_call(
        2,
        0,
        "apply",
        b"first",
        EffectOutcome::Failure(b"ERROR".to_vec()),
    )?;
    assert_eq!(
        failed
            .completed_call_from(&dispatched)?
            .ok_or("missing failure")?
            .outcome,
        EffectOutcome::Failure(b"ERROR".to_vec())
    );
    Ok(())
}

#[test]
fn successor_validation_rejects_altered_prefixes_and_reordered_calls() -> TestResult {
    let first = Journal::new(identity())?.prepare_call(0, 0, "apply", b"first")?;
    let first = first.dispatch_call(1, 0, "apply", b"first")?;
    let first = first.complete_call(
        2,
        0,
        "apply",
        b"first",
        EffectOutcome::Success(b"ok".to_vec()),
    )?;
    let second = first.prepare_call(3, 1, "route", b"second")?;
    let second = second.dispatch_call(4, 1, "route", b"second")?;
    let second = second.complete_call(
        5,
        1,
        "route",
        b"second",
        EffectOutcome::Success(b"yes".to_vec()),
    )?;
    let next = second.start_timer(6, 2, 5, 100)?;

    for case in ["digest", "result", "reordered"] {
        let bytes = modified(&next, |value| match case {
            "digest" => {
                value["entries"][0]["command"]["argumentsDigest"] =
                    format!("sha256:{}", "4".repeat(64)).into();
            }
            "result" => value["entries"][0]["state"]["outcome"]["bytes"] = "eHg=".into(),
            "reordered" => {
                if let Some(entries) = value["entries"].as_array_mut() {
                    entries.swap(0, 1);
                    entries[0]["index"] = 0.into();
                    entries[1]["index"] = 1.into();
                }
            }
            _ => {}
        })?;
        let forged = Journal::from_bytes(&bytes, &identity())?;
        assert_eq!(forged.revision(), second.revision() + 1);
        assert_eq!(
            forged.validate_successor(&second),
            Err(Error::InvalidTransition),
            "accepted {case}"
        );
    }

    let elapsed = next.complete_timer(7, 2, 5, 105)?;
    let bytes = modified(&elapsed, |value| {
        value["entries"][2]["command"]["startedMillis"] = 101.into();
        value["entries"][2]["command"]["deadlineMillis"] = 106.into();
    })?;
    let forged = Journal::from_bytes(&bytes, &identity())?;
    assert_eq!(
        forged.validate_successor(&next),
        Err(Error::InvalidTransition)
    );

    let mut other = identity();
    other.run_id = "different-run".into();
    let bytes = modified(&next, |value| {
        value["identity"]["runId"] = "different-run".into();
    })?;
    let forged = Journal::from_bytes(&bytes, &other)?;
    assert_eq!(
        forged.validate_successor(&second),
        Err(Error::InvalidTransition)
    );
    Ok(())
}
