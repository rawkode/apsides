#![cfg(feature = "coordinator")]

use fleet::inbox::{CHECKPOINT_PURPOSE, Checkpoint, CompletionKind};
use fleet::{
    inbox::{
        Command, Data, INPUT_PURPOSE, Inbox, Input, Outcome, Outstanding, Phase, Policy,
        RECEIPT_PURPOSE, RECOVERY_PURPOSE, Recovery, Reply, Resolution, Scenario, Scope,
        Settlement, Ticket,
    },
    signature::{Signed, Signer},
};
use ring::{rand::SystemRandom, signature::Ed25519KeyPair};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
    process,
    sync::{Arc, Barrier},
    thread,
};

type Test<T = ()> = Result<T, Box<dyn std::error::Error>>;
const NOW: u64 = 1_767_355_210;
const FIXTURES: &str = include_str!("../../../examples/reactive/fixtures.json");
const TRACES: &str = include_str!("../../../verification/traces/occurrence.json");

fn signer() -> Test<Signer> {
    let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
        .map_err(|_| "fixture key generation")?;
    Ok(Signer::from_pkcs8(key.as_ref())?)
}

#[derive(Deserialize)]
struct Fixture {
    input: Data,
    result: Data,
}

struct Lane {
    dir: PathBuf,
    path: PathBuf,
    policy: Policy,
    ingress: Signer,
    sink: Signer,
    recovery: Signer,
    fixture: Fixture,
}

impl Drop for Lane {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Lane {
    fn new(scenario: Scenario) -> Test<Self> {
        let name = serde_json::to_value(scenario)?;
        let mut fixtures: BTreeMap<String, Fixture> = serde_json::from_str(FIXTURES)?;
        let fixture = fixtures
            .remove(name.as_str().ok_or("scenario")?)
            .ok_or("fixture")?;
        let ingress = signer()?;
        let sink = signer()?;
        let recovery = signer()?;
        let policy = Policy {
            scope: Scope {
                tenant: "shop".into(),
                domain: "cart".into(),
                generation: 42,
                scenario,
                subject_digest: fixture.input.get("subjectDigest").ok_or("subject")?.clone(),
            },
            first_sequence: fixture.input.get("sequence").ok_or("sequence")?.parse()?,
            max_attempts: 2,
            receipt_limit: 2,
            ingress_key: ingress.public_key(),
            receipt_key: sink.public_key(),
            recovery_key: recovery.public_key(),
        };
        let dir =
            env::temp_dir().join(format!("apsides-inbox-{}", compiler_core::digest(&policy)?));
        fs::create_dir(&dir)?;
        let path = dir.join("lane.db");
        Ok(Self {
            dir,
            path,
            policy,
            ingress,
            sink,
            recovery,
            fixture,
        })
    }

    fn create(&self) -> Test<Inbox> {
        Ok(Inbox::create(&self.path, self.policy.clone())?)
    }

    fn reopen(&self) -> Test<Inbox> {
        Ok(Inbox::open(&self.path, self.policy.clone())?)
    }

    fn input(&self) -> Test<Signed<Input>> {
        Ok(self.ingress.sign(
            INPUT_PURPOSE,
            Input {
                scope: self.policy.scope.clone(),
                data: self.fixture.input.clone(),
            },
        )?)
    }

    fn accept(&self) -> Test<Command> {
        Ok(Command::Accept {
            input: self.input()?,
        })
    }

    fn dispatch(&self, item: &Outstanding) -> Command {
        Command::Dispatch {
            key: item.key.clone(),
            decision: self.fixture.result.clone(),
        }
    }

    fn receipt(&self, ticket: &Ticket, outcome: Outcome, now: u64) -> Test<Command> {
        Ok(Command::Resolve {
            receipt: self.sink.sign(
                RECEIPT_PURPOSE,
                Settlement {
                    ticket: ticket.clone(),
                    outcome,
                    observed_at: now,
                    expires_at: now + 15,
                },
            )?,
        })
    }

    fn order(&self, item: &Outstanding, resolution: Resolution, now: u64) -> Test<Command> {
        Ok(Command::Recover {
            order: self.recovery.sign(
                RECOVERY_PURPOSE,
                Recovery {
                    key: item.key.clone(),
                    input_digest: item.input_digest.clone(),
                    attempts: item.attempts,
                    resolution,
                    observed_at: now,
                    expires_at: now + 15,
                },
            )?,
        })
    }

    fn set_sequence(&mut self, seq: u64) {
        for data in [&mut self.fixture.input, &mut self.fixture.result] {
            data.insert("occurrenceId".into(), format!("release-{seq}"));
            data.insert("sequence".into(), seq.to_string());
        }
    }
}

fn pending(reply: Reply) -> Test<Outstanding> {
    reply
        .outstanding
        .ok_or_else(|| "no outstanding occurrence".into())
}

fn ticket(reply: Reply) -> Test<Ticket> {
    pending(reply)?
        .ticket
        .ok_or_else(|| "no dispatch ticket".into())
}

#[test]
fn all_four_signed_sources_accept_only_the_matching_advisory() -> Test {
    for scenario in [
        Scenario::Promotion,
        Scenario::Incident,
        Scenario::Migration,
        Scenario::Workflow,
    ] {
        let lane = Lane::new(scenario)?;
        let mut db = lane.create()?;
        let raw = serde_json::to_string(&lane.accept()?)?;
        let accepted = db.execute(fleet::decode(&raw, 32_768, "fixture")?, NOW)?;
        assert!(accepted.publication.is_none());
        let item = pending(accepted)?;
        assert_eq!(item.phase, Phase::Ready);
        assert_eq!(
            db.execute(Command::Publish, NOW)?.publication.as_ref(),
            Some(&lane.fixture.input)
        );
        for field in lane
            .fixture
            .result
            .keys()
            .map(String::as_str)
            .chain(["unexpected"])
        {
            let mut forged = lane.fixture.result.clone();
            forged.insert(field.to_owned(), "bad-output-marker".into());
            let command = Command::Dispatch {
                key: item.key.clone(),
                decision: forged,
            };
            let error = db
                .execute(command, NOW)
                .err()
                .ok_or("mismatched result accepted")?;
            assert!(!error.to_string().contains("bad-output-marker"));
        }
        let issued = ticket(db.execute(lane.dispatch(&item), NOW)?)?;
        assert_eq!(
            issued.decision_digest,
            compiler_core::digest(&lane.fixture.result)?
        );
        assert!(db.execute(Command::Publish, NOW).is_err());
        let confirmed = db.execute(lane.receipt(&issued, Outcome::Applied, NOW)?, NOW)?;
        assert_eq!(confirmed.cursor, lane.policy.first_sequence);
        assert!(confirmed.outstanding.is_none());
        assert_eq!(confirmed.receipts.len(), 1);
        assert!(db.execute(lane.accept()?, NOW).is_err());
    }
    Ok(())
}

#[test]
fn strict_ingress_rejects_scope_signature_replay_deadline_and_shape_changes() -> Test {
    let lane = Lane::new(Scenario::Incident)?;
    let mut db = lane.create()?;
    for field in [
        "tenant",
        "domain",
        "generation",
        "subjectDigest",
        "source",
        "observedAt",
        "asOf",
        "expiresAt",
        "occurrenceId",
        "sequence",
        "schemaVersion",
        "command",
    ] {
        let mut message = lane.input()?.payload;
        match field {
            "tenant" => message.scope.tenant = "neighbor".into(),
            "domain" => message.scope.domain = "other".into(),
            "generation" => message.scope.generation += 1,
            _ => {
                message
                    .data
                    .insert(field.to_owned(), "../unexpected-marker".into());
            }
        }
        let input = lane.ingress.sign(INPUT_PURPOSE, message)?;
        let err = db
            .execute(Command::Accept { input }, NOW)
            .err()
            .ok_or("unsafe input accepted")?;
        assert!(!err.to_string().contains("unexpected-marker"));
    }
    let mut altered = lane.input()?;
    altered.payload.data.insert("requests".into(), "100".into());
    for input in [
        altered,
        lane.ingress.sign("other", lane.input()?.payload)?,
        lane.sink.sign(INPUT_PURPOSE, lane.input()?.payload)?,
    ] {
        assert!(db.execute(Command::Accept { input }, NOW).is_err());
    }
    assert!(db.execute(lane.accept()?, NOW - 1).is_err());
    let accepted = pending(db.execute(lane.accept()?, NOW)?)?;
    assert!(db.execute(Command::Publish, NOW - 1).is_err());
    assert!(db.execute(lane.dispatch(&accepted), NOW + 290).is_err());
    let expired = pending(db.execute(Command::Status, NOW + 290)?)?;
    assert_eq!(expired.phase, Phase::Dead);
    assert!(
        db.execute(
            lane.order(&expired, Resolution::Replay, NOW + 290)?,
            NOW + 290
        )
        .is_err()
    );
    let retired = db.execute(
        lane.order(&expired, Resolution::Retire, NOW + 290)?,
        NOW + 290,
    )?;
    assert!(
        retired
            .receipts
            .first()
            .is_some_and(|r| r.kind == CompletionKind::Retired)
    );
    Ok(())
}

#[test]
fn exactly_one_writer_can_accept_or_dispatch_the_same_item() -> Test {
    let lane = Lane::new(Scenario::Promotion)?;
    let mut coordinator = lane.create()?;
    for dispatch in [false, true] {
        let count = 6;
        let barrier = Arc::new(Barrier::new(count));
        let mut workers = Vec::new();
        for _ in 0..count {
            let mut db = lane.reopen()?;
            let command = if dispatch {
                lane.dispatch(&pending(coordinator.execute(Command::Status, NOW)?)?)
            } else {
                lane.accept()?
            };
            let ready = barrier.clone();
            workers.push(thread::spawn(move || {
                ready.wait();
                db.execute(command, NOW).is_ok()
            }));
        }
        let mut accepted = 0;
        for worker in workers {
            accepted += usize::from(worker.join().map_err(|_| "concurrent worker failed")?);
        }
        assert_eq!(accepted, 1);
    }
    let issued = ticket(coordinator.execute(Command::Status, NOW)?)?;
    assert_eq!(issued.attempt, 1);
    Ok(())
}

#[test]
fn negative_proof_is_attempt_bound_and_manual_replay_is_bounded() -> Test {
    let lane = Lane::new(Scenario::Migration)?;
    let mut db = lane.create()?;
    let item = pending(db.execute(lane.accept()?, NOW)?)?;
    let first = ticket(db.execute(lane.dispatch(&item), NOW)?)?;
    let absent = Outcome::AbsentAndDrained;
    let retry = pending(db.execute(lane.receipt(&first, absent, NOW)?, NOW)?)?;
    assert!(retry.ready_at > NOW);
    assert!(db.execute(lane.dispatch(&retry), NOW).is_err());
    let time = retry.ready_at;
    let second = ticket(db.execute(lane.dispatch(&retry), time)?)?;
    assert_eq!(first.key, second.key);
    assert_ne!(first.attempt, second.attempt);
    assert!(
        db.execute(lane.receipt(&first, absent, time)?, time)
            .is_err()
    );
    let dead = pending(db.execute(lane.receipt(&second, absent, time)?, time)?)?;
    assert_eq!(dead.phase, Phase::Dead);
    assert!(db.execute(lane.dispatch(&dead), dead.ready_at).is_err());
    let replay = lane.order(&dead, Resolution::Replay, dead.ready_at)?;
    let eligible = pending(db.execute(replay, dead.ready_at)?)?;
    let third = ticket(db.execute(lane.dispatch(&eligible), dead.ready_at)?)?;
    assert_eq!(third.attempt, 3);
    let end = pending(db.execute(lane.receipt(&third, absent, dead.ready_at)?, dead.ready_at)?)?;
    assert_eq!(end.phase, Phase::Dead);
    let time = end.ready_at;
    assert!(
        db.execute(lane.order(&end, Resolution::Replay, time)?, time)
            .is_err()
    );
    let retired = db.execute(lane.order(&end, Resolution::Retire, time)?, time)?;
    assert_eq!(retired.cursor, lane.policy.first_sequence);
    Ok(())
}

#[test]
fn corrupt_or_replaced_state_never_starts_a_fresh_lane() -> Test {
    let lane = Lane::new(Scenario::Workflow)?;
    assert!(lane.reopen().is_err());
    drop(lane.create()?);
    assert!(lane.create().is_err());
    let mut changed = lane.policy.clone();
    changed.scope.generation += 1;
    assert!(Inbox::open(&lane.path, changed).is_err());
    let db = rusqlite::Connection::open(&lane.path)?;
    let mode: String = db.query_one("PRAGMA journal_mode", [], |r| r.get(0))?;
    assert_eq!(mode, "wal");
    db.execute("UPDATE occurrence_v1 SET body='{}'", [])?;
    assert!(lane.reopen().is_err());
    Ok(())
}

fn crash_worker(path: &Path) -> Test {
    let policy: Policy = serde_json::from_slice(&fs::read(path.join("policy.json"))?)?;
    let cmd: Command = serde_json::from_slice(&fs::read(path.join("dispatch.json"))?)?;
    let mut db = Inbox::open(&path.join("lane.db"), policy)?;
    db.execute(cmd, NOW)?;
    // Intentionally bypass destructors and graceful WAL shutdown.
    process::exit(75)
}

#[test]
fn abrupt_exit_after_intent_keeps_lane_uncertain_until_fresh_readback() -> Test {
    if let Some(dir) = env::var_os("FLEET_INBOX_CRASH_DIR") {
        return crash_worker(Path::new(&dir));
    }
    let lane = Lane::new(Scenario::Promotion)?;
    let ready = pending(lane.create()?.execute(lane.accept()?, NOW)?)?;
    fs::write(
        lane.dir.join("policy.json"),
        serde_json::to_vec(&lane.policy)?,
    )?;
    fs::write(
        lane.dir.join("dispatch.json"),
        serde_json::to_vec(&lane.dispatch(&ready))?,
    )?;
    let status = process::Command::new(env::current_exe()?)
        .args([
            "--exact",
            "abrupt_exit_after_intent_keeps_lane_uncertain_until_fresh_readback",
        ])
        .env("FLEET_INBOX_CRASH_DIR", &lane.dir)
        .status()?;
    assert_eq!(status.code(), Some(75));
    let mut db = lane.reopen()?;
    let time = NOW + 400;
    let uncertain = pending(db.execute(Command::Status, time)?)?;
    assert_eq!(uncertain.phase, Phase::Uncertain);
    assert!(db.execute(lane.dispatch(&uncertain), time).is_err());
    assert!(
        db.execute(lane.order(&uncertain, Resolution::Retire, time)?, time)
            .is_err()
    );
    let t = uncertain.ticket.ok_or("lost ticket after crash")?;
    let applied = Outcome::Applied;
    assert!(db.execute(lane.receipt(&t, applied, NOW)?, time).is_err());
    let done = db.execute(lane.receipt(&t, applied, time)?, time)?;
    assert_eq!(done.cursor, lane.policy.first_sequence);
    Ok(())
}

#[test]
fn shared_quint_vectors_match_database_transitions_and_sink_readback() -> Test {
    let traces: BTreeMap<String, Vec<String>> = serde_json::from_str(TRACES)?;
    assert_eq!(traces.len(), 4);
    for (name, commands) in traces {
        let mut lane = Lane::new(Scenario::Promotion)?;
        lane.policy.first_sequence = 1;
        let mut db = Some(lane.create()?);
        let mut ledger = BTreeMap::<u64, Ticket>::new();
        let mut now = NOW;
        for raw in commands {
            let command = raw.trim_start_matches('!');
            if command == "crash" {
                drop(db.take().ok_or("already down")?);
                continue;
            }
            if command == "recover" {
                assert!(db.is_none());
                db = Some(lane.reopen()?);
                continue;
            }
            let db = db.as_mut().ok_or("inbox down")?;
            let (op, sequence) = command.split_once(' ').ok_or("missing id")?;
            let sequence: u64 = sequence.parse()?;
            lane.set_sequence(sequence);
            let before = db.execute(Command::Status, now)?;
            let item = || before.outstanding.as_ref().ok_or("no pending item");
            let issued = || item()?.ticket.as_ref().ok_or("no pending ticket");
            let request = match op {
                "accept" => lane.accept()?,
                "send" => lane.dispatch(item()?),
                "effect" => {
                    assert_eq!(sequence, before.cursor + 1);
                    assert!(
                        ledger.insert(sequence, issued()?.clone()).is_none(),
                        "duplicate effect"
                    );
                    continue;
                }
                "confirm" | "absent" => {
                    let outcome = if op == "confirm" {
                        Outcome::Applied
                    } else {
                        Outcome::AbsentAndDrained
                    };
                    let mut proof = lane.receipt(issued()?, outcome, now)?;
                    // The independent test sink signs only a true statement.
                    // Without matching evidence an attacker has only an
                    // invalid signature. The real inbox must reject it.
                    let applied = ledger.get(&sequence) == Some(issued()?);
                    if (sequence != before.cursor + 1 || applied != (outcome == Outcome::Applied))
                        && let Command::Resolve { receipt } = &mut proof
                    {
                        receipt.signature.clear();
                    }
                    proof
                }
                _ => return Err("unknown occurrence trace command".into()),
            };
            let result = db.execute(request, now);
            if raw.starts_with('!') {
                assert!(result.is_err(), "{name} unexpectedly accepted {raw}");
                assert_eq!(
                    db.execute(Command::Status, now)?.checkpoint,
                    before.checkpoint
                );
            } else {
                let reply = result?;
                if op == "confirm" {
                    assert_eq!(reply.cursor, sequence);
                    assert!(reply.receipts.len() <= 2);
                    assert!(reply.outstanding.is_none());
                }
                if op == "absent" {
                    now = pending(reply)?.ready_at;
                }
            }
        }
    }
    Ok(())
}

#[test]
fn valid_hold_cannot_dispatch_and_early_retirement_order_is_rejected() -> Test {
    let mut lane = Lane::new(Scenario::Promotion)?;
    lane.fixture
        .input
        .insert("stgUsDigest".into(), "none".into());
    let mut db = lane.create()?;
    let ready = pending(db.execute(lane.accept()?, NOW)?)?;
    assert!(db.execute(lane.dispatch(&ready), NOW).is_err());
    lane.fixture.result.insert("decision".into(), "hold".into());
    lane.fixture
        .result
        .insert("reason".into(), "wrong-wave".into());
    lane.fixture.result.insert("next".into(), "none".into());
    assert!(db.execute(lane.dispatch(&ready), NOW).is_err());
    let early = lane.order(&ready, Resolution::Retire, ready.expires_at - 1)?;
    assert!(db.execute(early, ready.expires_at).is_err());
    let dead = pending(db.execute(Command::Status, ready.expires_at)?)?;
    assert_eq!(dead.phase, Phase::Dead);
    assert_eq!(dead.attempts, 0);
    Ok(())
}

#[test]
fn rejected_commands_persist_expiry_and_time_across_reopen() -> Test {
    let lane = Lane::new(Scenario::Promotion)?;
    let mut db = lane.create()?;
    let ready = pending(db.execute(lane.accept()?, NOW)?)?;
    assert!(db.execute(lane.accept()?, NOW + 50).is_err());
    drop(db);
    let mut db = lane.reopen()?;
    assert!(db.execute(Command::Publish, NOW + 49).is_err());
    assert!(db.execute(lane.dispatch(&ready), ready.expires_at).is_err());
    drop(db);
    let mut db = lane.reopen()?;
    assert!(
        db.execute(lane.dispatch(&ready), ready.expires_at - 1)
            .is_err()
    );
    let dead = pending(db.execute(Command::Status, ready.expires_at)?)?;
    assert_eq!(dead.phase, Phase::Dead);
    assert_eq!(dead.attempts, 0);
    Ok(())
}

#[test]
fn live_clock_is_sampled_after_waiting_for_writer_lock() -> Test {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    let mut lane = Lane::new(Scenario::Promotion)?;
    let mut db = lane.create()?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    for fields in [&mut lane.fixture.input, &mut lane.fixture.result] {
        for key in ["asOf", "observedAt"] {
            fields.insert(key.into(), now.to_string());
        }
        fields.insert("expiresAt".into(), (now + 1).to_string());
    }
    let ready = pending(db.execute(lane.accept()?, now)?)?;
    let mut locker = rusqlite::Connection::open(&lane.path)?;
    let lock = locker.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let command = lane.dispatch(&ready);
    let worker = thread::spawn(move || db.execute_live(command));
    thread::sleep(Duration::from_secs(2));
    lock.commit()?;
    let error = worker
        .join()
        .map_err(|_| "worker failed")?
        .err()
        .ok_or("expired item dispatched")?;
    assert!(error.to_string().contains("held or awaiting retry"));
    let dead = pending(lane.reopen()?.execute_live(Command::Status)?)?;
    assert_eq!(dead.phase, Phase::Dead);
    assert_eq!(dead.attempts, 0);
    Ok(())
}

#[test]
fn signed_wait_acknowledgement_allows_the_next_workflow_checkpoint_after_restart() -> Test {
    let mut lane = Lane::new(Scenario::Workflow)?;
    lane.fixture.input.insert("scan".into(), "running".into());
    lane.fixture.result.insert("decision".into(), "wait".into());
    lane.fixture
        .result
        .insert("reason".into(), "join-pending".into());
    let mut db = lane.create()?;
    let item = pending(db.execute(lane.accept()?, NOW)?)?;
    assert!(db.execute(lane.dispatch(&item), NOW).is_err());
    let proof = Checkpoint {
        key: item.key,
        input_digest: item.input_digest,
        decision: lane.fixture.result.clone(),
        observed_at: NOW,
        expires_at: NOW + 60,
    };
    let mut invalid = proof.clone();
    invalid
        .decision
        .insert("decision".into(), "complete".into());
    for ack in [
        lane.sink.sign(CHECKPOINT_PURPOSE, invalid)?,
        lane.ingress.sign(CHECKPOINT_PURPOSE, proof.clone())?,
    ] {
        assert!(db.execute(Command::Checkpoint { ack }, NOW).is_err());
    }
    let ack = lane.sink.sign(CHECKPOINT_PURPOSE, proof)?;
    let waiting = db.execute(Command::Checkpoint { ack: ack.clone() }, NOW)?;
    assert_eq!(waiting.cursor, 45);
    assert!(
        waiting
            .receipts
            .last()
            .is_some_and(|r| r.kind == CompletionKind::Waiting)
    );
    assert!(waiting.outstanding.is_none());
    drop(db);
    let mut db = lane.reopen()?;
    for fields in [&mut lane.fixture.input, &mut lane.fixture.result] {
        fields.insert("occurrenceId".into(), "workflow-46".into());
        fields.insert("sequence".into(), "46".into());
    }
    lane.fixture.input.insert("scan".into(), "succeeded".into());
    lane.fixture
        .result
        .insert("decision".into(), "complete".into());
    lane.fixture
        .result
        .insert("reason".into(), "checks-passed".into());
    let ready = pending(db.execute(lane.accept()?, NOW)?)?;
    assert!(db.execute(Command::Checkpoint { ack }, NOW).is_err());
    let issued = ticket(db.execute(lane.dispatch(&ready), NOW)?)?;
    let complete = db.execute(lane.receipt(&issued, Outcome::Applied, NOW)?, NOW)?;
    assert_eq!(complete.cursor, 46);
    assert!(
        complete
            .receipts
            .last()
            .is_some_and(|r| r.kind == CompletionKind::Applied)
    );
    Ok(())
}
