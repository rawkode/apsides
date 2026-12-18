#![cfg(feature = "coordinator")]

mod common;
use common::{Fixture, Test, signer};
use compiler_core::digest;
use fleet::{
    catalog::Binding,
    fence::{
        CHECKPOINT_PURPOSE, COMMAND_PURPOSE, Checkpoint, Command, Drain, Fence, Head, Kind, Member,
        Operation, Plan, Policy, Publication, RETIREMENT_PURPOSE, Reply, Request, Retirement,
    },
    profile::{SNAPSHOT_PURPOSE, Snapshot},
    projection::{PROJECTION_PURPOSE, Projection},
    signature::{Signed, Signer},
};
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::{Arc, Barrier},
    thread,
};
use time::OffsetDateTime;

const TRACES: &str = include_str!("../../../verification/traces/profile.json");

struct Lab {
    fixture: Fixture,
    keys: BTreeMap<&'static str, Signer>,
    policy: Policy,
    dir: PathBuf,
    path: PathBuf,
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn now() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}

fn member(id: &str, life: u64) -> Member {
    Member {
        lifecycle: life,
        domain: format!("shop-{id}"),
        namespace: format!("shop-{id}"),
        namespace_uid: format!("ns-{id}-{life}"),
        projection_uid: format!("cm-{id}-{life}"),
        valid_until: Some(now() + 600),
    }
}

impl Lab {
    fn new() -> Test<(Self, Fence)> {
        let fixture = Fixture::new("preview")?;
        let mut keys = BTreeMap::new();
        for name in [
            "member",
            "review",
            "observer",
            "activation",
            "writer",
            "publisher",
            "drain",
            "recovery",
            "witness",
        ] {
            keys.insert(name, signer()?);
        }
        let key = |name| keys.get(name).map(Signer::public_key).ok_or("missing role");
        let dir = std::env::temp_dir().join(format!("apsides-fence-{}", digest(&fixture.cluster)?));
        fs::create_dir(&dir)?;
        let path = dir.join("profile.db");
        let policy = Policy {
            instance: "test-profile".into(),
            cluster_binding: "preview".into(),
            cluster: fixture.cluster.clone(),
            max_targets: 3,
            checkpoint_path: dir.join("independent.json"),
            checkpoint_key: key("witness")?,
            membership_key: key("member")?,
            observer_key: key("observer")?,
            review_key: key("review")?,
            activation_key: key("activation")?,
            writer_key: key("writer")?,
            publisher_key: key("publisher")?,
            drain_key: key("drain")?,
            recovery_key: key("recovery")?,
        };
        let mut db = Fence::create(&path, policy.clone())?;
        let lab = Self {
            fixture,
            keys,
            policy,
            dir,
            path,
        };
        let genesis = db.execute_live(Command::Status)?;
        assert!(!genesis.anchored);
        lab.anchor(&genesis.head)?;
        lab.submit(
            &mut db,
            Operation::Refresh {
                snapshot: lab.snapshot(1)?,
            },
        )?;
        Ok((lab, db))
    }

    fn key(&self, name: &str) -> Test<&Signer> {
        self.keys.get(name).ok_or_else(|| "unknown role".into())
    }

    fn anchor(&self, head: &Head) -> Test {
        let pin = self.key("witness")?.sign(
            CHECKPOINT_PURPOSE,
            Checkpoint {
                head: head.clone(),
                issued_at: now(),
                expires_at: now() + 60,
            },
        )?;
        fs::write(&self.policy.checkpoint_path, serde_json::to_vec(&pin)?)?;
        Ok(())
    }

    fn snapshot(&self, epoch: u64) -> Test<Signed<Snapshot>> {
        let mut value = self.fixture.snapshot("preview")?.payload;
        let at = OffsetDateTime::now_utc();
        value.epoch = epoch;
        value.captured_at = at.unix_timestamp();
        value.profile.profile_revision = epoch + 16;
        value.observation.profile_revision = epoch + 16;
        value.observation.observed_at = format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            at.year(),
            u8::from(at.month()),
            at.day(),
            at.hour(),
            at.minute(),
            at.second()
        );
        if epoch > 1 {
            value.profile.routing.dns_zone = format!("v{epoch}.preview.example.com");
        }
        Ok(self.fixture.key.sign(SNAPSHOT_PURPOSE, value)?)
    }

    fn publication(&self, id: &str) -> Test<Publication> {
        Ok(Publication {
            id: id.into(),
            next_revision: 18,
            next_digest: digest(&self.snapshot(2)?.payload.profile)?,
        })
    }

    fn command(&self, head: &Head, op: Operation) -> Test<Command> {
        let signer = match op {
            Operation::Enroll { .. } | Operation::Retire { .. } => "member",
            Operation::Freeze { .. } | Operation::Publish { .. } => "publisher",
            Operation::Project { .. }
            | Operation::Replace { .. }
            | Operation::Refresh { .. }
            | Operation::Suspend => "observer",
            Operation::Approve { .. } => "review",
            Operation::Reserve {
                kind: Kind::Activation,
                ..
            } => "activation",
            Operation::Reserve {
                kind: Kind::Write, ..
            } => "writer",
            Operation::Finish { .. } | Operation::Drain { .. } => "drain",
            Operation::Pause { .. } | Operation::Resume { .. } => "recovery",
        };
        let request = self.key(signer)?.sign(
            COMMAND_PURPOSE,
            Request {
                expected: head.clone(),
                issued_at: now(),
                expires_at: now() + 60,
                operation: op,
            },
        )?;
        let raw = serde_json::to_string(&Command::Apply {
            request: Box::new(request),
        })?;
        Ok(fleet::decode(&raw, 131_072, "fence command")?)
    }

    fn submit(&self, db: &mut Fence, op: Operation) -> Test<Reply> {
        let head = db.execute_live(Command::Status)?.head;
        let reply = db.execute_live(self.command(&head, op)?)?;
        assert_eq!(reply.head.sequence, head.sequence + 1);
        assert!(!reply.anchored);
        self.anchor(&reply.head)?;
        Ok(reply)
    }

    fn proof(&self, state: &Reply, id: &str) -> Test<Drain> {
        Ok(Drain {
            binding_digest: digest(&state.binding(&self.policy, id)?)?,
            evidence_digest: digest(&("proxy-drain", id, &state.head))?,
            fenced: true,
            in_flight: 0,
        })
    }

    fn project(&self, state: &Reply, id: &str) -> Test<Operation> {
        let binding = state.binding(&self.policy, id)?;
        let projection = self.fixture.key.sign(
            PROJECTION_PURPOSE,
            Projection {
                binding: binding.clone(),
                snapshot: self.snapshot(state.epoch)?.payload,
                expires_at: now() + 60,
            },
        )?;
        Ok(Operation::Project {
            target: id.into(),
            namespace_uid: binding.namespace_uid,
            object_uid: binding.projection_uid,
            projection: Box::new(projection),
        })
    }

    fn plan(&self, state: &Reply, id: &str) -> Test<Plan> {
        let binding = state.binding(&self.policy, id)?;
        let prior = state
            .targets
            .get(id)
            .ok_or("target missing")?
            .approved
            .as_ref();
        let generation = prior.map_or(1, |p| p.generation + 1);
        Ok(Plan {
            generation,
            plan_digest: digest(&("release", id, generation, &binding))?,
            binding_digest: digest(&binding)?,
        })
    }

    fn drain(&self, state: &Reply, target: &str, publication_id: &str) -> Test<Operation> {
        Ok(Operation::Drain {
            target: target.into(),
            publication_id: publication_id.into(),
            proof: self.proof(state, target)?,
        })
    }

    fn setup(&self, db: &mut Fence) -> Test {
        for id in ["142", "143"] {
            for op in ["enroll", "project", "approve", "activate", "finish"] {
                self.run(db, &format!("{op} {id}"))?;
            }
        }
        Ok(())
    }

    fn run(&self, db: &mut Fence, line: &str) -> Test<Reply> {
        let mut words = line.split_whitespace();
        let verb = words.next().ok_or("empty action")?;
        let id = words.next().unwrap_or_default();
        let state = db.execute_live(Command::Status)?;
        let target = id.to_owned();
        let item = || state.targets.get(id).ok_or("missing target");
        let op = match verb {
            "enroll" => Operation::Enroll {
                target,
                member: member(id, state.retired.get(id).map_or(1, |m| m.lifecycle + 1)),
            },
            "retire" => {
                let lifecycle = words.next().ok_or("missing lifecycle")?.parse()?;
                let certificate = self.key("drain")?.sign(
                    RETIREMENT_PURPOSE,
                    Retirement {
                        expected: state.head.clone(),
                        target: target.clone(),
                        lifecycle,
                        issued_at: now(),
                        expires_at: now() + 60,
                        proof: self.proof(&state, id)?,
                    },
                )?;
                Operation::Retire {
                    target,
                    close_digest: digest(&line)?,
                    certificate,
                }
            }
            "expire" => Operation::Suspend,
            "refresh" => Operation::Refresh {
                snapshot: self.snapshot(state.epoch)?,
            },
            "project" => self.project(&state, id)?,
            "replace" => Operation::Replace {
                target,
                lifecycle: item()?.member.lifecycle,
            },
            "approve" => Operation::Approve {
                target,
                plan: self.plan(&state, id)?,
            },
            "activate" | "write" => {
                let kind = if verb == "activate" {
                    Kind::Activation
                } else {
                    Kind::Write
                };
                let plan = item()?.approved.clone().unwrap_or(self.plan(&state, id)?);
                Operation::Reserve {
                    target,
                    kind,
                    plan,
                    operation_digest: digest(&line)?,
                }
            }
            "finish" => Operation::Finish {
                target,
                permit_id: item()?.pending.as_ref().ok_or("missing permit")?.id.clone(),
                applied: true,
                proof: self.proof(&state, id)?,
            },
            "freeze" => Operation::Freeze {
                publication: self.publication(id)?,
            },
            "publish" => {
                // The abstract publish step refines into a signed per-member
                // drain barrier, a protected source CAS and observed publication.
                if let Some(frozen) = &state.frozen
                    && frozen.publication.id == id
                    && state.targets.values().all(|t| t.pending.is_none())
                    && state.incident.is_none()
                {
                    for name in frozen
                        .cohort
                        .difference(&frozen.drains.keys().cloned().collect())
                    {
                        self.submit(db, self.drain(&state, name, id)?)?;
                    }
                    db.check_publication_live(&frozen.publication)?;
                }
                Operation::Publish {
                    publication_id: id.into(),
                    snapshot: self.snapshot(state.epoch + 1)?,
                }
            }
            "crash" => Operation::Pause {
                incident: "incident".into(),
            },
            "recover" => Operation::Resume {
                incident: "incident".into(),
                evidence_digest: digest(&line)?,
            },
            _ => return Err("unknown profile trace action".into()),
        };
        self.submit(db, op)
    }
}

#[test]
fn replay_every_shared_preview_vector() -> Test {
    let traces: BTreeMap<String, Vec<String>> = serde_json::from_str(TRACES)?;
    assert_eq!(traces.len(), 4);
    for (name, commands) in traces {
        let (lab, mut db) = Lab::new()?;
        lab.setup(&mut db)?;
        if name == "sharedFence" {
            // The model starts with a reviewed plan. Stage a successor so
            // the actual activation is a strictly increasing generation.
            lab.run(&mut db, "approve 142")?;
        }
        for raw in commands {
            let prior = db.execute_live(Command::Status)?;
            let result = lab.run(&mut db, raw.trim_start_matches('!'));
            if raw.starts_with('!') {
                assert!(result.is_err(), "{name} unexpectedly accepted {raw}");
                assert_eq!(db.execute_live(Command::Status)?.head, prior.head);
            } else {
                result.map_err(|e| format!("{name} failed {raw}: {e}"))?;
            }
            if raw == "crash" {
                drop(db);
                db = Fence::open(&lab.path, lab.policy.clone())?;
            }
        }
    }
    Ok(())
}

fn deployed(lab: &Lab, state: &Reply, id: &str) -> Test<(Binding, Plan)> {
    let plan = state
        .targets
        .get(id)
        .and_then(|t| t.active.clone())
        .ok_or("no active plan")?;
    Ok((state.binding(&lab.policy, id)?, plan))
}

#[test]
fn cutover_demands_all_idle_members_and_rejects_old_signed_projection() -> Test {
    let (lab, mut db) = Lab::new()?;
    lab.setup(&mut db)?;
    let mut admission = Fence::open_read_only(&lab.path, lab.policy.clone())?;
    let publication = lab.publication("first")?;
    let state = lab.run(&mut db, "freeze first")?;
    let old = lab.project(&state, "142")?;
    let (binding, approved) = deployed(&lab, &state, "142")?;
    assert!(
        admission
            .check_writer_live(&binding, 1, &approved.plan_digest)
            .is_err()
    );
    let publish = Operation::Publish {
        publication_id: publication.id.clone(),
        snapshot: lab.snapshot(2)?,
    };
    assert!(lab.submit(&mut db, publish.clone()).is_err());
    let mut wrong = lab.proof(&state, "142")?;
    wrong.in_flight = 1;
    let mut open = lab.proof(&state, "142")?;
    open.fenced = false;
    for proof in [wrong, open, lab.proof(&state, "143")?] {
        let bad = Operation::Drain {
            target: "142".into(),
            publication_id: publication.id.clone(),
            proof,
        };
        assert!(lab.submit(&mut db, bad).is_err());
    }
    let first = lab.drain(&state, "142", "first")?;
    let next = lab.submit(&mut db, first.clone())?;
    assert!(lab.submit(&mut db, first).is_err());
    assert!(admission.check_publication_live(&publication).is_err());
    assert!(lab.submit(&mut db, publish).is_err());
    lab.submit(&mut db, lab.drain(&next, "143", "first")?)?;
    admission.check_publication_live(&publication)?;
    let mut swapped = publication.clone();
    swapped.next_digest = digest(&"unreviewed")?;
    assert!(admission.check_publication_live(&swapped).is_err());
    let invalid = Operation::Publish {
        publication_id: publication.id.clone(),
        snapshot: lab.snapshot(1)?,
    };
    assert!(lab.submit(&mut db, invalid).is_err());
    admission.check_publication_live(&publication)?;
    let new = lab.run(&mut db, "publish first")?;
    assert_eq!(new.epoch, 2);
    assert!(admission.check_publication_live(&publication).is_err());
    assert!(lab.submit(&mut db, old).is_err());
    lab.run(&mut db, "project 142")?;
    assert!(lab.run(&mut db, "write 142").is_err());
    lab.run(&mut db, "approve 142")?;
    lab.run(&mut db, "activate 142")?;
    let fresh = lab.run(&mut db, "finish 142")?;
    let (current, active) = deployed(&lab, &fresh, "142")?;
    assert!(
        admission
            .check_writer_live(&binding, 1, &approved.plan_digest)
            .is_err()
    );
    admission.check_writer_live(&current, 2, &active.plan_digest)?;
    Ok(())
}

#[test]
fn read_only_admission_excludes_racing_activations_and_binds_every_permit_field() -> Test {
    let (lab, mut db) = Lab::new()?;
    lab.setup(&mut db)?;
    let mut reader = Fence::open_read_only(&lab.path, lab.policy.clone())?;
    let prior = db.execute_live(Command::Status)?;
    let (binding, plan) = deployed(&lab, &prior, "142")?;
    let suspend = lab.command(&prior.head, Operation::Suspend)?;
    assert!(reader.execute_live(suspend).is_err());
    let check = |reader: &mut Fence| reader.check_writer_live(&binding, 1, &plan.plan_digest);
    check(&mut reader)?;
    let mut altered = binding.clone();
    altered.namespace_uid.push('x');
    assert!(
        reader
            .check_writer_live(&altered, 1, &plan.plan_digest)
            .is_err()
    );
    assert!(
        reader
            .check_writer_live(&binding, 2, &plan.plan_digest)
            .is_err()
    );
    assert!(
        reader
            .check_writer_live(&binding, 1, &digest(&"another")?)
            .is_err()
    );
    lab.run(&mut db, "approve 142")?;
    assert!(check(&mut reader).is_err());
    let status = lab.run(&mut db, "activate 142")?;
    let ticket = status
        .targets
        .get("142")
        .and_then(|t| t.pending.as_ref())
        .ok_or("missing ticket")?;
    assert!(check(&mut reader).is_err());
    assert!(lab.run(&mut db, "approve 142").is_err());
    assert!(lab.run(&mut db, "write 142").is_err());
    let permit = |reader: &mut Fence, id: &str, op: &str, kind: Kind| {
        reader.check_permit_live(&binding, id, 2, &ticket.plan.plan_digest, op, kind)
    };
    permit(
        &mut reader,
        &ticket.id,
        &ticket.operation_digest,
        Kind::Activation,
    )?;
    assert!(
        permit(
            &mut reader,
            "unknown",
            &ticket.operation_digest,
            Kind::Activation
        )
        .is_err()
    );
    assert!(permit(&mut reader, &ticket.id, "wrong", Kind::Activation).is_err());
    assert!(
        permit(
            &mut reader,
            &ticket.id,
            &ticket.operation_digest,
            Kind::Write
        )
        .is_err()
    );
    lab.run(&mut db, "freeze first")?;
    assert!(
        permit(
            &mut reader,
            &ticket.id,
            &ticket.operation_digest,
            Kind::Activation
        )
        .is_err()
    );
    assert!(lab.run(&mut db, "publish first").is_err());
    let wrong_ticket = Operation::Finish {
        target: "142".into(),
        permit_id: digest(&"different")?,
        applied: false,
        proof: lab.proof(&status, "142")?,
    };
    assert!(lab.submit(&mut db, wrong_ticket).is_err());
    lab.run(&mut db, "finish 142")?;
    lab.run(&mut db, "publish first")?;
    Ok(())
}

#[test]
fn restored_consistent_old_database_fails_against_independent_checkpoint() -> Test {
    let (lab, mut db) = Lab::new()?;
    lab.setup(&mut db)?;
    let live = db.execute_live(Command::Status)?;
    let (binding, plan) = deployed(&lab, &live, "142")?;
    let backup = lab.dir.join("restored.db");
    rusqlite::Connection::open(&lab.path)?.execute(
        "VACUUM INTO ?1",
        [backup.to_str().ok_or("invalid backup path")?],
    )?;
    let restore = rusqlite::Connection::open(&backup)?;
    restore.execute_batch("PRAGMA journal_mode=WAL")?;
    drop(restore);
    let signed = lab.command(&live.head, Operation::Suspend)?;
    let frozen = lab.run(&mut db, "freeze first")?;
    let mut stale = Fence::open(&backup, lab.policy.clone())?;
    let restored = stale.execute_live(Command::Status)?;
    assert_eq!(restored.head, live.head);
    assert!(!restored.anchored);
    assert!(
        stale
            .check_writer_live(&binding, 1, &plan.plan_digest)
            .is_err()
    );
    assert!(stale.execute_live(signed.clone()).is_err());
    assert!(db.execute_live(signed).is_err());
    let mut forged = lab.policy.clone();
    forged.instance = "other-partition".into();
    assert!(Fence::open(&lab.path, forged).is_err());
    fs::remove_file(&lab.policy.checkpoint_path)?;
    assert!(!db.execute_live(Command::Status)?.anchored);
    assert!(lab.run(&mut db, "refresh").is_err());
    lab.anchor(&frozen.head)?;
    lab.run(&mut db, "refresh")?;
    Ok(())
}

#[test]
fn simultaneous_enrollment_and_freeze_commit_only_one_witnessed_parent() -> Test {
    let (lab, mut db) = Lab::new()?;
    lab.setup(&mut db)?;
    let previous = db.execute_live(Command::Status)?;
    let mut concurrent = Fence::open(&lab.path, lab.policy.clone())?;
    let enroll = lab.command(
        &previous.head,
        Operation::Enroll {
            target: "144".into(),
            member: member("144", 1),
        },
    )?;
    let freeze = lab.command(
        &previous.head,
        Operation::Freeze {
            publication: lab.publication("first")?,
        },
    )?;
    let barrier = Arc::new(Barrier::new(2));
    let gate = Arc::clone(&barrier);
    let worker = thread::spawn(move || {
        gate.wait();
        concurrent.execute_live(freeze).is_ok()
    });
    barrier.wait();
    let enrolled = db.execute_live(enroll.clone()).is_ok();
    let frozen = worker.join().map_err(|_| "freeze thread failed")?;
    assert_ne!(enrolled, frozen);
    let committed = db.execute_live(Command::Status)?;
    assert!(!committed.anchored);
    assert_eq!(committed.head.sequence, previous.head.sequence + 1);
    assert_eq!(committed.frozen.is_some(), frozen);
    assert_eq!(committed.targets.contains_key("144"), enrolled);
    let (binding, plan) = deployed(&lab, &committed, "142")?;
    assert!(
        db.check_writer_live(&binding, 1, &plan.plan_digest)
            .is_err()
    );
    lab.anchor(&committed.head)?;
    assert!(db.execute_live(enroll).is_err());
    if enrolled {
        db.check_writer_live(&binding, 1, &plan.plan_digest)?;
        let all = lab.run(&mut db, "freeze cutover")?;
        assert!(
            all.frozen
                .as_ref()
                .is_some_and(|f| f.cohort.contains("144"))
        );
    }
    Ok(())
}
