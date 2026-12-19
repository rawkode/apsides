use super::{Command, HEALTH, Journal, Lab, Test, fs, now, signer};
use fleet::waves::{Lifecycle, Observation};
use rusqlite::Connection;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[test]
fn diagnostic_reads_require_the_current_witness_and_never_advance_the_clock() -> Test {
    let mut lab = Lab::new()?;
    let missing = lab.root.join("absent.db");
    assert!(Journal::diagnose(&missing, &lab.policy).is_err());
    assert!(!missing.exists());
    let pin = fs::read(&lab.policy.checkpoint_path)?;
    lab.step("start 1 1")?;
    let db = Connection::open(&lab.db)?;
    let prior: i64 = db.query_row("SELECT now FROM clock_v1", [], |r| r.get(0))?;
    // A concurrent writer must not prevent a point-in-time diagnostic read.
    db.execute_batch("BEGIN IMMEDIATE")?;
    let status = Journal::diagnose(&lab.db, &lab.policy)?;
    assert_eq!(status.head, lab.state.head);
    assert_eq!(status.targets["qa"].lifecycle, Lifecycle::Reserved);
    assert!(status.targets["qa"].pending_age_seconds.is_some());
    assert_eq!(status.targets["stg-eu"].unverified_predecessors, ["qa"]);
    let raw = serde_json::to_string(&status)?;
    for value in [
        "signature",
        &lab.ticket("qa")?.nonce,
        "github-201-1",
        &lab.policy.review_key,
    ] {
        assert!(!raw.contains(value));
    }
    let after: i64 = db.query_row("SELECT now FROM clock_v1", [], |r| r.get(0))?;
    assert_eq!(after, prior);
    db.execute_batch("ROLLBACK")?;
    db.execute("UPDATE clock_v1 SET now=0", [])?;
    assert!(Journal::diagnose(&lab.db, &lab.policy).is_err());
    db.execute("UPDATE clock_v1 SET now=?1", [now()? + 600])?;
    assert!(Journal::diagnose(&lab.db, &lab.policy).is_err());
    db.execute("UPDATE clock_v1 SET now=?1", [prior])?;
    fs::write(&lab.policy.checkpoint_path, pin)?;
    assert!(Journal::diagnose(&lab.db, &lab.policy).is_err());
    fs::remove_file(&lab.policy.checkpoint_path)?;
    assert!(Journal::diagnose(&lab.db, &lab.policy).is_err());
    Ok(())
}

#[test]
fn pending_upgrade_distinguishes_reviewed_predecessor_from_observation() -> Test {
    let mut lab = Lab::new()?;
    lab.step("start 1 1")?;
    lab.step("finish 1 1")?;
    let old = Journal::diagnose(&lab.db, &lab.policy)?;
    let prior = old.targets["qa"]
        .recorded_generation
        .as_deref()
        .ok_or("no recording")?;
    assert!(old.targets["qa"].reviewed_predecessor_generation.is_none());
    lab.replace()?;
    lab.step("start 1 2")?;
    let status = Journal::diagnose(&lab.db, &lab.policy)?;
    let update = &status.targets["qa"];
    assert_eq!(update.lifecycle, Lifecycle::Reserved);
    assert_eq!(
        update.reviewed_predecessor_generation.as_deref(),
        Some(prior)
    );
    assert_ne!(update.reviewed_generation, prior);
    assert!(update.recorded_generation.is_none());
    assert_eq!(update.health, Observation::Missing);
    Ok(())
}

fn check_deadline(preview: bool, id: &str, index: &str, error: &str) -> Test {
    // The live journal has no caller-settable clock. Allow the earlier of
    // the review and preview authorities to expire under a current witness.
    let deadline = now()? + 5;
    let mut lab = Lab::with_deadline(preview, signer()?.public_key(), Some(deadline))?;
    for step in ["start", "finish", "health"] {
        lab.step(&format!("{step} {index} 1"))?;
    }
    let before = Journal::diagnose(&lab.db, &lab.policy)?;
    assert!(before.targets[id].hold.is_none());
    let end = UNIX_EPOCH + Duration::from_secs(deadline.try_into()?);
    std::thread::sleep(end.duration_since(SystemTime::now()).unwrap_or_default());
    let report = Journal::diagnose(&lab.db, &lab.policy)?;
    assert!(report.as_of >= deadline);
    let status = &report.targets[id];
    assert!(
        status
            .health_expires_at
            .is_some_and(|limit| limit > report.as_of)
    );
    assert_eq!(status.health, Observation::Matched);
    assert!(status.observation_differences.is_empty());
    assert_eq!(status.hold.as_deref(), Some(error));
    Ok(())
}

#[test]
fn matching_health_outlives_a_review() -> Test {
    check_deadline(false, "qa", "1", "review expired")
}

#[test]
fn matching_health_outlives_a_preview() -> Test {
    check_deadline(true, "142", "6", "preview expired")
}

#[test]
fn mismatched_observations_explain_holds_without_echoing_values() -> Test {
    let mut lab = Lab::new()?;
    lab.step("start 1 1")?;
    lab.step("finish 1 1")?;
    lab.step("health 1 1")?;
    let live = Journal::diagnose(&lab.db, &lab.policy)?;
    assert_eq!(live.targets["qa"].health, Observation::Matched);
    assert!(live.targets["stg-us"].unverified_predecessors.is_empty());
    lab.step("replacedService 1 1")?;
    let failed = Journal::diagnose(&lab.db, &lab.policy)?;
    assert_eq!(failed.targets["qa"].observation_differences, ["service"]);
    assert_eq!(failed.targets["qa"].health, Observation::Mismatched);
    assert_eq!(failed.targets["stg-us"].unverified_predecessors, ["qa"]);
    lab.step("expire 1")?;
    let expired = Journal::diagnose(&lab.db, &lab.policy)?;
    assert_eq!(expired.targets["qa"].health, Observation::Expired);
    let mut sample = lab.state.progress["qa"].health.clone().ok_or("no sample")?;
    sample.healthy = false;
    sample.sequence += 1;
    "private-observation-value".clone_into(&mut sample.observed_input);
    lab.send(Command::Observe {
        health: Box::new(lab.probe.sign(HEALTH, sample)?),
    })?;
    let negative = Journal::diagnose(&lab.db, &lab.policy)?;
    assert_eq!(negative.targets["qa"].health, Observation::Unhealthy);
    assert_eq!(negative.targets["qa"].observation_differences, ["input"]);
    assert!(!serde_json::to_string(&negative)?.contains("private-observation-value"));
    Ok(())
}
