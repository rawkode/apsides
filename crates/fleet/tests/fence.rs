#![cfg(feature = "coordinator")]

mod common;
use common::{Fixture, Test, signer};
use compiler_core::digest;
use fleet::fence::{RECONCILIATION_PURPOSE, Reconciliation};
use fleet::{
    catalog::Binding,
    fence::{
        CHECKPOINT_PURPOSE, COMMAND_PURPOSE, Checkpoint, Command, Drain, Fence, Head, Kind, Member,
        Operation, Plan, Policy, Publication, RETIREMENT_PURPOSE, Reply, Request, Retirement,
        Witness,
    },
    profile::{SNAPSHOT_PURPOSE, Snapshot},
    projection::{PROJECTION_PURPOSE, Projection},
    signature::{Signed, Signer},
};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::{Arc, Barrier},
    thread,
    time::Duration,
};
use time::OffsetDateTime;

const TRACES: &str = include_str!("../../../verification/traces/profile.json");

struct Lab {
    fixture: Fixture,
    keys: BTreeMap<&'static str, Signer>,
    policy: Policy,
    witness: RefCell<Witness>,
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
            witness: RefCell::new(Witness::genesis(&policy)?),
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
        assert_eq!(self.witness.borrow().head(), head);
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
            Operation::Finish { .. } | Operation::Drain { .. } | Operation::Quiesce { .. } => {
                "drain"
            }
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
        let command = self.command(&head, op)?;
        self.accept(db, &command)
    }

    fn accept(&self, db: &mut Fence, command: &Command) -> Test<Reply> {
        let reply = db.execute_live(command.clone())?;
        self.confirm(command, &reply)?;
        Ok(reply)
    }

    fn confirm(&self, command: &Command, reply: &Reply) -> Test {
        let Command::Apply { request } = command else {
            return Err("missing signed proposal".into());
        };
        assert_eq!(reply.head.sequence, request.payload.expected.sequence + 1);
        assert!(!reply.anchored);
        let next = self.witness.borrow().confirm(
            &self.policy,
            request,
            &reply.head,
            reply.accepted_at,
            now(),
        )?;
        self.witness.replace(next);
        self.anchor(&reply.head)?;
        Ok(())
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
        let next = self.submit(db, op)?;
        if verb == "activate" && item()?.active.is_some() {
            return self.submit(db, self.quiesce(&next, id)?);
        }
        Ok(next)
    }

    fn quiesce(&self, state: &Reply, id: &str) -> Test<Operation> {
        let permit = state
            .targets
            .get(id)
            .and_then(|t| t.pending.as_ref())
            .ok_or("no reservation")?;
        Ok(Operation::Quiesce {
            target: id.into(),
            permit_id: permit.id.clone(),
            proof: self.proof(state, id)?,
        })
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
    let last = lab.run(&mut db, "publish first")?;
    db.execute_live(lab.command(&last.head, Operation::Suspend)?)?;
    assert!(matches!(
        check(&mut reader),
        Err(fleet::Error::Unwitnessed(_))
    ));
    Ok(())
}

#[test]
fn restored_consistent_old_database_fails_against_independent_checkpoint() -> Test {
    let (lab, mut db) = Lab::new()?;
    lab.setup(&mut db)?;
    let live = db.execute_live(Command::Status)?;
    let (binding, plan) = deployed(&lab, &live, "142")?;
    let backup = lab.dir.join("restored.db");
    for (original, copy) in [
        (lab.path.clone(), backup.clone()),
        (
            lab.path.with_added_extension("clock"),
            backup.with_added_extension("clock"),
        ),
    ] {
        rusqlite::Connection::open(original)?.execute(
            "VACUUM INTO ?1",
            [copy.to_str().ok_or("invalid backup path")?],
        )?;
        let restore = rusqlite::Connection::open(copy)?;
        restore.execute_batch("PRAGMA journal_mode=WAL")?;
    }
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
fn cannot_reenroll_retired_uids_across_many_lifecycles() -> Test {
    let (lab, mut db) = Lab::new()?;
    for line in ["enroll 142", "retire 142 1", "enroll 142", "retire 142 2"] {
        lab.run(&mut db, line)?;
    }
    let original = member("142", 1);
    for stale in [
        Member {
            namespace_uid: original.namespace_uid,
            ..member("142", 3)
        },
        Member {
            projection_uid: original.projection_uid,
            ..member("142", 3)
        },
    ] {
        let operation = Operation::Enroll {
            target: "142".to_owned(),
            member: stale,
        };
        assert!(lab.submit(&mut db, operation).is_err());
    }
    lab.run(&mut db, "enroll 142")?;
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
    let race = freeze.clone();
    let worker = thread::spawn(move || {
        gate.wait();
        concurrent.execute_live(race).is_ok()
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
    lab.confirm(if enrolled { &enroll } else { &freeze }, &committed)?;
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

fn brief(lab: &Lab, state: &Reply, role: &str, operation: Operation) -> Test<Command> {
    let t = now();
    let request = lab.key(role)?.sign(
        COMMAND_PURPOSE,
        Request {
            expected: state.head.clone(),
            issued_at: t,
            expires_at: t + 3,
            operation,
        },
    )?;
    Ok(Command::Apply {
        request: Box::new(request),
    })
}

#[test]
fn deadline_expires_permission_without_proving_a_stopped_writer() -> Test {
    let (lab, mut db) = Lab::new()?;
    lab.setup(&mut db)?;
    let state = db.execute_live(Command::Status)?;
    let (binding, plan) = deployed(&lab, &state, "142")?;
    let op = digest(&"conditional-update")?;
    let command = brief(
        &lab,
        &state,
        "writer",
        Operation::Reserve {
            target: "142".into(),
            kind: Kind::Write,
            plan: plan.clone(),
            operation_digest: op.clone(),
        },
    )?;
    let acknowledged = lab.accept(&mut db, &command)?;
    let ticket = acknowledged
        .targets
        .get("142")
        .and_then(|m| m.pending.as_ref())
        .ok_or("ticket missing")?;
    let allowed = |db: &mut Fence| {
        db.check_permit_live(&binding, &ticket.id, 1, &plan.plan_digest, &op, Kind::Write)
    };
    allowed(&mut db)?;
    assert!(
        db.check_writer_live(&binding, 1, &plan.plan_digest)
            .is_err()
    );
    drop(db);
    thread::sleep(Duration::from_secs(3));
    let mut reader = Fence::open_read_only(&lab.path, lab.policy.clone())?;
    assert!(allowed(&mut reader).is_err());
    drop(reader);
    let persisted: i64 = rusqlite::Connection::open(lab.path.with_added_extension("clock"))?
        .query_one("SELECT watermark FROM clock_v1", [], |r| r.get(0))?;
    assert!(persisted >= ticket.expires_at);
    let mut db = Fence::open(&lab.path, lab.policy.clone())?;
    assert!(allowed(&mut db).is_err());
    assert!(lab.run(&mut db, "approve 142").is_err());
    assert!(lab.run(&mut db, "retire 142 1").is_err());
    let frozen = lab.run(&mut db, "freeze first")?;
    assert!(
        lab.submit(&mut db, lab.drain(&frozen, "142", "first")?)
            .is_err()
    );
    assert!(lab.run(&mut db, "publish first").is_err());
    lab.run(&mut db, "finish 142")?;
    lab.run(&mut db, "publish first")?;
    Ok(())
}

#[test]
fn journal_rechecks_and_renews_each_external_drain_at_cutover() -> Test {
    let (lab, mut db) = Lab::new()?;
    lab.setup(&mut db)?;
    let publication = lab.publication("first")?;
    let state = lab.run(&mut db, "freeze first")?;
    let command = brief(&lab, &state, "drain", lab.drain(&state, "142", "first")?)?;
    let next = lab.accept(&mut db, &command)?;
    let both = lab.submit(&mut db, lab.drain(&next, "143", "first")?)?;
    db.check_publication_live(&publication)?;
    thread::sleep(Duration::from_secs(3));
    assert!(db.check_publication_live(&publication).is_err());
    let early = Operation::Publish {
        publication_id: "first".into(),
        snapshot: lab.snapshot(2)?,
    };
    assert!(lab.submit(&mut db, early).is_err());
    lab.submit(&mut db, lab.drain(&both, "142", "first")?)?;
    db.check_publication_live(&publication)?;
    lab.run(&mut db, "publish first")?;
    Ok(())
}

#[test]
fn only_the_correct_authority_and_witness_can_advance_a_live_head() -> Test {
    let (lab, mut db) = Lab::new()?;
    let prior = db.execute_live(Command::Status)?;
    let mut policy = lab.policy.clone();
    policy.drain_key.clone_from(&policy.observer_key);
    assert!(Witness::genesis(&policy).is_err());
    let unauthorized = brief(&lab, &prior, "member", Operation::Suspend)?;
    assert!(db.execute_live(unauthorized).is_err());
    let command = lab.command(&prior.head, Operation::Suspend)?;
    let Command::Apply { request } = &command else {
        return Err("proposal missing".into());
    };
    let mut stale = request.payload.clone();
    stale.issued_at -= 2;
    stale.expires_at = stale.issued_at + 1;
    let expired = lab.key("observer")?.sign(COMMAND_PURPOSE, stale)?;
    assert!(
        db.execute_live(Command::Apply {
            request: Box::new(expired)
        })
        .is_err()
    );
    let candidate = db.execute_live(command.clone())?;
    assert!(!candidate.anchored);
    drop(db);
    let mut db = Fence::open(&lab.path, lab.policy.clone())?;
    let pending = db.execute_live(Command::Status)?;
    assert_eq!(pending.head, candidate.head);
    assert!(!pending.anchored);
    assert!(lab.run(&mut db, "refresh").is_err());
    let independent: Witness = fleet::decode(
        &serde_json::to_string(&*lab.witness.borrow())?,
        1_048_576,
        "witness",
    )?;
    let mut forged = pending.head.clone();
    forged.digest = digest(&"alternate history")?;
    assert!(
        independent
            .confirm(&lab.policy, request, &forged, pending.accepted_at, now())
            .is_err()
    );
    assert!(
        independent
            .confirm(
                &lab.policy,
                request,
                &pending.head,
                pending.accepted_at - 1,
                now()
            )
            .is_err()
    );
    lab.confirm(&command, &pending)?;
    assert!(db.execute_live(command).is_err());
    let fake = lab.key("drain")?.sign(
        CHECKPOINT_PURPOSE,
        Checkpoint {
            head: pending.head.clone(),
            issued_at: now(),
            expires_at: now() + 60,
        },
    )?;
    fs::write(&lab.policy.checkpoint_path, serde_json::to_vec(&fake)?)?;
    assert!(!db.execute_live(Command::Status)?.anchored);
    assert!(lab.run(&mut db, "refresh").is_err());
    lab.anchor(&pending.head)?;
    lab.run(&mut db, "refresh")?;
    Ok(())
}

#[test]
fn successor_needs_an_independent_predecessor_drain_before_activation() -> Test {
    let (lab, mut db) = Lab::new()?;
    lab.setup(&mut db)?;
    let prior = lab.run(&mut db, "approve 142")?;
    let plan = prior
        .targets
        .get("142")
        .and_then(|m| m.approved.clone())
        .ok_or("plan")?;
    let binding = prior.binding(&lab.policy, "142")?;
    let operation_digest = digest(&"activate-successor")?;
    let held = lab.submit(
        &mut db,
        Operation::Reserve {
            target: "142".into(),
            kind: Kind::Activation,
            plan: plan.clone(),
            operation_digest: operation_digest.clone(),
        },
    )?;
    let ticket = held
        .targets
        .get("142")
        .and_then(|m| m.pending.as_ref())
        .ok_or("permit")?;
    let check = |db: &mut Fence| {
        db.check_permit_live(
            &binding,
            &ticket.id,
            plan.generation,
            &plan.plan_digest,
            &operation_digest,
            Kind::Activation,
        )
    };
    assert!(check(&mut db).is_err());
    assert!(lab.run(&mut db, "finish 142").is_err());
    let untrusted = brief(&lab, &held, "activation", lab.quiesce(&held, "142")?)?;
    assert!(db.execute_live(untrusted).is_err());
    let quiesce = lab.quiesce(&held, "142")?;
    lab.submit(&mut db, quiesce.clone())?;
    check(&mut db)?;
    assert!(lab.submit(&mut db, quiesce).is_err());
    lab.run(&mut db, "crash")?;
    drop(db);
    let mut db = Fence::open(&lab.path, lab.policy.clone())?;
    let resumed = lab.run(&mut db, "recover")?;
    assert!(check(&mut db).is_err());
    lab.submit(&mut db, lab.quiesce(&resumed, "142")?)?;
    check(&mut db)?;
    lab.run(&mut db, "finish 142")?;
    assert!(check(&mut db).is_err());
    db.check_writer_live(&binding, plan.generation, &plan.plan_digest)?;
    Ok(())
}

#[test]
fn expired_unwitnessed_commit_needs_independent_signed_recovery() -> Test {
    let (lab, mut db) = Lab::new()?;
    let prior = db.execute_live(Command::Status)?;
    let command = brief(&lab, &prior, "observer", Operation::Suspend)?;
    let Command::Apply { request } = &command else {
        return Err("proposal missing".into());
    };
    let committed = db.execute_live(command.clone())?;
    assert!(!committed.anchored);
    drop(db);
    thread::sleep(Duration::from_secs(3));
    let mut db = Fence::open(&lab.path, lab.policy.clone())?;
    let after = db.execute_live(Command::Status)?;
    assert_eq!(after.head, committed.head);
    assert!(lab.run(&mut db, "refresh").is_err());
    let witness = lab.witness.borrow().clone();
    assert!(
        witness
            .confirm(&lab.policy, request, &after.head, after.accepted_at, now())
            .is_err()
    );
    let statement = Reconciliation {
        candidate: after.head.clone(),
        accepted_at: after.accepted_at,
        evidence_digest: digest(&"retained audit and read-back")?,
        issued_at: now(),
        expires_at: now() + 60,
    };
    let wrong = lab
        .key("observer")?
        .sign(RECONCILIATION_PURPOSE, statement.clone())?;
    assert!(
        witness
            .reconcile(&lab.policy, request, &wrong, now())
            .is_err()
    );
    let mut changed = statement.clone();
    changed.candidate.digest = digest(&"invented successor")?;
    let wrong = lab.key("recovery")?.sign(RECONCILIATION_PURPOSE, changed)?;
    assert!(
        witness
            .reconcile(&lab.policy, request, &wrong, now())
            .is_err()
    );
    let signed = lab
        .key("recovery")?
        .sign(RECONCILIATION_PURPOSE, statement)?;
    let recovered = witness.reconcile(&lab.policy, request, &signed, now())?;
    assert!(
        recovered
            .reconcile(&lab.policy, request, &signed, now())
            .is_err()
    );
    lab.witness.replace(recovered);
    lab.anchor(&committed.head)?;
    lab.run(&mut db, "refresh")?;
    Ok(())
}

#[test]
fn admission_checks_reject_clock_regression_and_cannot_recreate_a_missing_clock() -> Test {
    let (lab, mut db) = Lab::new()?;
    lab.setup(&mut db)?;
    let state = db.execute_live(Command::Status)?;
    let (binding, plan) = deployed(&lab, &state, "142")?;
    db.check_writer_live(&binding, 1, &plan.plan_digest)?;
    drop(db);
    let clock = lab.path.with_added_extension("clock");
    let future = now() + 15;
    let changed = rusqlite::Connection::open(&clock)?
        .execute("UPDATE clock_v1 SET watermark=?1 WHERE id=1", [future])?;
    assert_eq!(changed, 1);
    let mut reader = Fence::open_read_only(&lab.path, lab.policy.clone())?;
    assert!(
        reader
            .check_writer_live(&binding, 1, &plan.plan_digest)
            .is_err()
    );
    drop(reader);
    let mut db = Fence::open(&lab.path, lab.policy.clone())?;
    assert!(db.execute_live(Command::Status).is_err());
    drop(db);
    fs::remove_file(&clock)?;
    assert!(Fence::open_read_only(&lab.path, lab.policy.clone()).is_err());
    assert!(Fence::open(&lab.path, lab.policy.clone()).is_err());
    assert!(!clock.exists());
    Ok(())
}
