use super::{Command, HEALTH, Journal, Lab, Test, fs, now};
use fleet::waves::{Lifecycle, Observation};
use rusqlite::Connection;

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
