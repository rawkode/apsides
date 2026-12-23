#![cfg(feature = "coordinator")]
mod common;
#[path = "waves/diagnosis.rs"]
mod diagnosis;
#[path = "common/matrix.rs"]
mod matrix;
#[path = "waves/recovery.rs"]
mod recovery;
#[path = "waves/retention.rs"]
mod retention;

use common::{NOW, Test, signer};
use compiler_core::digest;
use fleet::{
    signature::Signer,
    waves::{
        Approval, CHECKPOINT, Checkpoint, Command, DRAIN, Drain, HEALTH, Head, Health, Journal,
        PRODUCTION, Policy, RECEIPT, REVALIDATION, REVIEW, Receipt, Release, Reply, Revalidation,
        Review, Ticket,
    },
};
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

// The second short grant must last through approval and intent commits.
// expireApproval still waits for the signed deadline on the journal clock.
const SHORT_APPROVAL_SECONDS: u32 = 10;

fn now() -> Test<i64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_secs()
        .try_into()?)
}

fn target(n: &str) -> Test<&'static str> {
    Ok(match n {
        "1" => "qa",
        "2" => "stg-eu",
        "3" => "stg-us",
        "4" => "pre",
        "5" => "prod",
        "6" => "142",
        _ => return Err("unknown target".into()),
    })
}

struct Lab {
    root: PathBuf,
    db: PathBuf,
    policy: Policy,
    review: Review,
    journal: Option<Journal>,
    owner: Signer,
    operator: Signer,
    probe: Signer,
    witness: Signer,
    recovery: Signer,
    sequence: u64,
    state: Reply,
}
impl Drop for Lab {
    fn drop(&mut self) {
        self.journal.take();
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Lab {
    fn new() -> Test<Self> {
        Self::setup(false)
    }

    fn setup(with_previews: bool) -> Test<Self> {
        Self::with_custodian(with_previews, signer()?.public_key())
    }

    fn with_custodian(with_previews: bool, retention_key: String) -> Test<Self> {
        Self::with_deadline(with_previews, retention_key, None)
    }

    fn with_deadline(
        with_previews: bool,
        retention_key: String,
        deadline: Option<i64>,
    ) -> Test<Self> {
        let owner = signer()?;
        let operator = signer()?;
        let probe = signer()?;
        let witness = signer()?;
        let recovery = signer()?;
        let root = std::env::temp_dir().join(format!(
            "wave-{}",
            digest(&witness.public_key())?.replace(':', "-")
        ));
        fs::create_dir(&root)?;
        let db = root.join("journal");
        let (mut c, mut p, mut s) = matrix::matrix()?;
        if !with_previews {
            for id in ["142", "143"] {
                c.targets.remove(id);
                p.targets.remove(id);
            }
            p.clusters.remove("preview");
            s.remove("preview");
        }
        if with_previews && let Some(deadline) = deadline {
            p.targets
                .get_mut("142")
                .and_then(|target| target.preview.as_mut())
                .ok_or("missing preview")?
                .expires_at = deadline;
        }
        let resolution = c.resolve(&p, &s, NOW)?;
        let policy = Policy {
            targets: p.targets.clone(),
            fleet_id: "primary".into(),
            repository: "example/shop".into(),
            application: "shop".into(),
            review_key: owner.public_key(),
            production_key: operator.public_key(),
            observer_key: probe.public_key(),
            recovery_key: recovery.public_key(),
            retention_key,
            checkpoint_key: witness.public_key(),
            checkpoint_path: root.join("witness"),
            max_parallel: 2,
            health_ttl_seconds: 120,
            rollback_window_seconds: 3600,
        };
        let mut releases = BTreeMap::new();
        for (n, id) in resolution.targets.keys().enumerate() {
            let registry = format!("00000000-0000-0000-0000-{n:012}");
            let names = deploy::allocation_names(&registry, 1)?;
            releases.insert(
                id.clone(),
                Release {
                    release_digest: digest(&("artifact", id))?,
                    ir_digest: digest(&("ir", id))?,
                    surface_digest: digest(&("surface", id))?,
                    policy_digest: digest(&"policy")?,
                    trust_policy_digest: digest(&"trust")?,
                    registry_uid: registry,
                    sequence: 1,
                    expected_generation: None,
                    generation: names.generation_id,
                    transition: names.transition_id,
                },
            );
        }
        let now = now()?;
        let review = Review {
            retained_receipts: BTreeMap::new(),
            interruptions: BTreeMap::new(),
            fleet_id: policy.fleet_id.clone(),
            revision: 1,
            issued_at: now,
            expires_at: deadline.filter(|_| !with_previews).unwrap_or(now + 3600),
            retain_until: now + 7200,
            resolution,
            releases,
        };
        let mut journal = Journal::create(&db, policy.clone())?;
        let state = journal.execute_live(Command::Status)?;
        let mut lab = Self {
            root,
            db,
            policy,
            journal: Some(journal),
            review,
            owner,
            operator,
            probe,
            witness,
            recovery,
            sequence: 0,
            state,
        };
        lab.anchor(&lab.state.head)?;
        lab.submit()?;
        Ok(lab)
    }

    fn anchor(&self, head: &Head) -> Test {
        let now = now()?;
        let record = self.witness.sign(
            CHECKPOINT,
            Checkpoint {
                head: head.clone(),
                issued_at: now,
                expires_at: now + 60,
            },
        )?;
        fs::write(&self.policy.checkpoint_path, serde_json::to_vec(&record)?)?;
        Ok(())
    }

    fn send(&mut self, cmd: Command) -> Test {
        let intended = digest(&cmd)?;
        let parent = self.state.head.clone();
        self.state = self
            .journal
            .as_mut()
            .ok_or("process offline")?
            .execute_live(cmd)?;
        assert!(!self.state.anchored);
        let proposal = self.journal.as_ref().ok_or("offline")?.proposal()?;
        assert_eq!(proposal.parent, parent);
        assert_eq!(proposal.head, self.state.head);
        assert_eq!(proposal.command_digest, intended);
        assert!(proposal.accepted_at <= now()?);
        self.anchor(&self.state.head)
    }

    fn submit(&mut self) -> Test {
        self.send(Command::Review {
            review: Box::new(self.owner.sign(REVIEW, self.review.clone())?),
        })
    }

    fn replace(&mut self) -> Test {
        let r = &mut self.review;
        r.revision += 1;
        let image = format!("example.com/shop@sha256:{}", "d".repeat(64));
        r.resolution.candidate_digest = digest(&(&image, &r.resolution.sources))?;
        for (id, t) in &mut r.resolution.targets {
            t.input.image.clone_from(&image);
            t.input_digest = digest(&t.input)?;
            t.candidate_digest
                .clone_from(&r.resolution.candidate_digest);
            let release = r.releases.get_mut(id).ok_or("release")?;
            let sequence =
                release.sequence + u64::from(self.state.progress[id].committed.is_some());
            let names = deploy::allocation_names(&release.registry_uid, sequence)?;
            release.expected_generation = self.state.progress[id]
                .committed
                .as_ref()
                .map(|c| c.generation.clone());
            release.sequence = sequence;
            release.generation = names.generation_id;
            release.transition = names.transition_id;
            release.release_digest = digest(&("new artifact", id))?;
            release.ir_digest = digest(&("new IR", id))?;
        }
        self.submit()
    }

    fn ticket(&self, id: &str) -> Test<Ticket> {
        Ok(self.state.progress[id]
            .pending
            .clone()
            .ok_or("missing pending ticket")?)
    }

    fn health(&mut self, id: &str, revision: u64, exact: bool, fresh: bool) -> Test {
        self.sequence += 1;
        let subject = self.review.subject(id)?;
        let target = self.review.resolution.checked_target(id)?;
        let sample = Health {
            observed_at: now()?,
            sequence: self.sequence,
            expires_at: now()? + 90,
            hostname: target.route.hostname.clone(),
            service_uid: format!("service-{id}"),
            tls_valid_until: if fresh { now()? + 300 } else { now()? },
            observed_candidate: if revision == subject.revision {
                subject.candidate_digest.clone()
            } else {
                digest(&"old")?
            },
            observed_input: if exact {
                target.input_digest.clone()
            } else {
                digest(&"wrong")?
            },
            observed_generation: subject.release.generation.clone(),
            observed_profile: target.input.profile.profile_digest.clone(),
            healthy: true,
            evidence_digest: digest(&self.sequence)?,
            subject,
        };
        self.send(Command::Observe {
            health: Box::new(self.probe.sign(HEALTH, sample)?),
        })
    }

    // Exercise the production journal clock, including the exact second of
    // expiry. No caller-controlled clock is exposed by the live API.
    fn expire_approval(&self) -> Test {
        let grant = self.state.progress["prod"]
            .approval
            .as_ref()
            .ok_or("no approval")?;
        let deadline = UNIX_EPOCH + std::time::Duration::from_secs(grant.expires_at.try_into()?);
        let remaining = deadline
            .duration_since(SystemTime::now())
            .unwrap_or_default();
        assert!(remaining <= std::time::Duration::from_secs(SHORT_APPROVAL_SECONDS.into()));
        std::thread::sleep(remaining);
        assert!(now()? >= grant.expires_at);
        Ok(())
    }

    fn retain_all(&mut self) -> Test {
        self.review.revision += 1;
        self.review.issued_at = now()?;
        self.review.retained_receipts.clear();
        for (id, progress) in &self.state.progress {
            if let Some(r) = progress.committed.as_ref().or(progress.retained.as_ref()) {
                self.review.retained_receipts.insert(id.clone(), digest(r)?);
            }
        }
        Ok(())
    }

    fn retarget_eu(&mut self) -> Test {
        self.retain_all()?;
        let id = "stg-eu";
        self.review.retained_receipts.remove(id);
        let graph = &mut self.review.resolution;
        graph.platform_digest = digest(&"next platform")?;
        let eu = graph.targets.get_mut(id).ok_or("missing staging")?;
        eu.enrollment_digest = digest(&"changed EU profile")?;
        eu.input.profile.profile_digest = digest(&"next DNS zone")?;
        eu.input.profile.epoch += 1;
        "shop.next.example.com".clone_into(&mut eu.input.hostname);
        eu.route.hostname.clone_from(&eu.input.hostname);
        eu.input_digest = digest(&eu.input)?;
        let release = self.review.releases.get_mut(id).ok_or("missing release")?;
        release.expected_generation = Some(release.generation.clone());
        release.sequence += 1;
        let names = deploy::allocation_names(&release.registry_uid, release.sequence)?;
        release.generation = names.generation_id;
        release.transition = names.transition_id;
        release.release_digest = digest(&("next artifact", id))?;
        release.ir_digest = digest(&("next IR", id))?;
        self.submit()
    }

    fn read_back(&self, id: &str) -> Test<Revalidation> {
        let receipt = self.state.progress[id]
            .retained
            .as_ref()
            .ok_or("no retained receipt")?;
        let subject = self.review.subject(id)?;
        let predecessor_digest = digest(
            &self
                .review
                .resolution
                .checked_target(id)?
                .requires
                .iter()
                .map(|key| (key, &self.state.progress[key].health))
                .collect::<BTreeMap<_, _>>(),
        )?;
        Ok(Revalidation {
            predecessor_digest,
            evidence_digest: digest(&("independent read", &subject))?,
            subject,
            observed_at: now()?,
            prior_receipt_digest: digest(receipt)?,
            generation: receipt.generation.clone(),
            service_uid: receipt.service_uid.clone(),
            registry_revision: receipt.registry_revision.clone(),
            artifact_digest: receipt.artifact_digest.clone(),
        })
    }

    fn confirm(&mut self, proof: Revalidation) -> Test {
        self.send(Command::Revalidate {
            revalidation: Box::new(self.probe.sign(REVALIDATION, proof)?),
        })
    }

    fn step(&mut self, cmd: &str) -> Test {
        let args: Vec<_> = cmd.split_whitespace().collect();
        match args.as_slice() {
            ["start", t, c] => self.send(Command::Start {
                target: target(t)?.into(),
                executor: "github-201-1".into(),
                revision: c.parse()?,
            }),
            ["finish", t, c] => {
                let ticket = self.ticket(target(t)?)?;
                assert_eq!(ticket.subject.revision, c.parse::<u64>()?);
                let receipt = Receipt {
                    observed_at: now()?,
                    generation: ticket.subject.release.generation.clone(),
                    artifact_digest: ticket.subject.release.release_digest.clone(),
                    registry_revision: "rv-1".into(),
                    service_uid: format!("service-{}", ticket.subject.target),
                    evidence_digest: digest(&ticket)?,
                    ticket,
                };
                self.send(Command::Complete {
                    receipt: Box::new(self.probe.sign(RECEIPT, receipt)?),
                })
            }
            ["health" | "wrongConfig", t, c] => {
                self.health(target(t)?, c.parse()?, args[0] == "health", true)
            }
            ["replacedService", t, c] => {
                let mut health = self.state.progress[target(t)?]
                    .health
                    .clone()
                    .ok_or("missing prior health")?;
                assert_eq!(health.subject.revision, c.parse::<u64>()?);
                self.sequence += 1;
                health.sequence = self.sequence;
                "replacement-service".clone_into(&mut health.service_uid);
                self.send(Command::Observe {
                    health: Box::new(self.probe.sign(HEALTH, health)?),
                })
            }
            ["expire", t] => self.health(target(t)?, self.review.revision, true, false),
            ["expireApproval"] => self.expire_approval(),
            ["approve" | "approveShort", c] => {
                assert_eq!(self.review.revision, c.parse::<u64>()?);
                let issued_at = now()?;
                let lifetime = if args[0] == "approveShort" {
                    SHORT_APPROVAL_SECONDS
                } else {
                    120
                };
                let a = Approval {
                    subject: self.review.subject("prod")?,
                    predecessor_digest: digest(&BTreeMap::from([(
                        "pre",
                        &self.state.progress["pre"].health,
                    )]))?,
                    issued_at,
                    expires_at: issued_at + i64::from(lifetime),
                };
                self.send(Command::Approve {
                    approval: Box::new(self.operator.sign(PRODUCTION, a)?),
                })
            }
            ["abandon", t] => {
                let ticket = self.ticket(target(t)?)?;
                let proof = Drain {
                    observed_at: now()?,
                    stopped: true,
                    no_pending_writes: true,
                    observed_generation: ticket.subject.release.expected_generation.clone(),
                    observed_next_sequence: ticket.subject.release.sequence,
                    evidence_digest: digest(&"drain")?,
                    ticket,
                };
                self.send(Command::Abandon {
                    drain: Box::new(self.recovery.sign(DRAIN, proof)?),
                })
            }
            ["retargetEu"] => self.retarget_eu(),
            ["revalidate" | "wrongRegistry", t, c] => {
                let mut proof = self.read_back(target(t)?)?;
                assert_eq!(proof.subject.revision, c.parse::<u64>()?);
                if args[0] == "wrongRegistry" {
                    "rv-2".clone_into(&mut proof.registry_revision);
                }
                self.confirm(proof)
            }
            ["supersede"] => self.replace(),
            ["crash"] => {
                self.journal.take();
                Ok(())
            }
            ["recover"] => {
                let journal = Journal::open(&self.db, self.policy.clone())?;
                assert_eq!(journal.audit()?, self.state.head);
                self.journal = Some(journal);
                Ok(())
            }
            _ => Err("unknown vector command".into()),
        }
    }
}

#[test]
fn replay_quint_waves_against_the_persistent_journal() -> Test {
    let traces: BTreeMap<String, Vec<String>> =
        serde_json::from_str(include_str!("../../../verification/traces/waves.json"))?;
    assert_eq!(traces.len(), 8);
    for (name, trace) in traces {
        let mut lab = Lab::new()?;
        for op in trace {
            let before = lab.state.head.clone();
            if let Some(command) = op.strip_prefix('!') {
                let error = lab
                    .step(command)
                    .err()
                    .ok_or_else(|| format!("{name} accepted {command}"))?;
                if name == "supersededPlan" && command == "start 1 2" {
                    assert!(
                        error
                            .to_string()
                            .contains("superseded executor needs independent drain"),
                        "wrong global hold: {error}"
                    );
                }
                if matches!(
                    name.as_str(),
                    "replacedBeforeIntent" | "replacedBeforeActivation" | "approvalExpires"
                ) {
                    assert!(
                        error.to_string().contains("production approval required"),
                        "{name} rejected {command} for the wrong reason: {error}"
                    );
                }
                let journal = Journal::open(&lab.db, lab.policy.clone())?;
                assert_eq!(
                    journal.audit()?,
                    before,
                    "{name} mutated on denial {command}"
                );
            } else {
                lab.step(&op)
                    .map_err(|e| format!("{name} rejected {op}: {e}"))?;
            }
        }
        assert_eq!(
            lab.journal.as_ref().ok_or("offline")?.audit()?,
            lab.state.head
        );
    }
    Ok(())
}

#[test]
fn retained_activations_require_a_matching_identity_and_fresh_readback() -> Test {
    let mut lab = Lab::new()?;
    for step in ["start 1 1", "finish 1 1", "health 1 1"] {
        lab.step(step)?;
    }
    let prior = lab.state.progress["qa"]
        .committed
        .clone()
        .ok_or("missing receipt")?;
    let old = lab.state.progress["qa"]
        .health
        .clone()
        .ok_or("missing health")?;
    lab.retain_all()?;
    let reviewed = lab.review.clone();
    lab.review
        .retained_receipts
        .insert("qa".to_owned(), digest(&"different receipt")?);
    assert!(lab.submit().is_err());
    lab.review = reviewed.clone();
    lab.review
        .resolution
        .targets
        .get_mut("qa")
        .ok_or("QA")?
        .enrollment_digest = digest(&"other CA")?;
    assert!(lab.submit().is_err());
    lab.review = reviewed.clone();
    lab.review
        .releases
        .get_mut("qa")
        .ok_or("QA")?
        .trust_policy_digest = digest(&"other trust")?;
    assert!(lab.submit().is_err());
    lab.review = reviewed;
    lab.submit()?;
    let state = lab
        .journal
        .as_mut()
        .ok_or("offline")?
        .execute_live(Command::Status)?;
    assert_eq!(state.revalidatable, ["qa"]);
    assert!(state.eligible.is_empty() && state.verified.is_empty());
    let proof = lab.read_back("qa")?;
    let wrong_role = lab.operator.sign(REVALIDATION, proof.clone())?;
    assert!(
        lab.send(Command::Revalidate {
            revalidation: Box::new(wrong_role)
        })
        .is_err()
    );
    for mutate in [
        |r: &mut Revalidation| r.observed_at = 0,
        |r: &mut Revalidation| r.service_uid.push('x'),
        |r: &mut Revalidation| r.artifact_digest.push('x'),
        |r: &mut Revalidation| r.generation.push('x'),
        |r: &mut Revalidation| r.prior_receipt_digest.push('x'),
        |r: &mut Revalidation| r.subject.revision -= 1,
    ] {
        let mut mismatched = proof.clone();
        mutate(&mut mismatched);
        assert!(lab.confirm(mismatched).is_err());
    }
    lab.retain_all()?;
    lab.submit()?;
    assert!(lab.confirm(proof).is_err());
    let next = lab.read_back("qa")?;
    lab.confirm(next.clone())?;
    assert!(lab.confirm(next).is_err());
    assert_eq!(lab.state.progress["qa"].committed, Some(prior));
    assert!(
        lab.send(Command::Observe {
            health: Box::new(lab.probe.sign(HEALTH, old)?)
        })
        .is_err()
    );
    assert!(lab.step("start 2 3").is_err());
    lab.step("health 1 3")?;
    lab.step("start 2 3")?;
    Ok(())
}

#[test]
fn peer_observation_must_follow_the_current_predecessor_proof() -> Test {
    let mut lab = Lab::new()?;
    for op in [
        "start 1 1",
        "finish 1 1",
        "health 1 1",
        "start 3 1",
        "finish 3 1",
        "health 3 1",
    ] {
        lab.step(op)?;
    }
    lab.retain_all()?;
    lab.submit()?;
    lab.step("revalidate 1 2")?;
    let before = lab.read_back("stg-us")?;
    std::thread::sleep(std::time::Duration::from_millis(1100));
    lab.step("health 1 2")?;
    let first = lab.read_back("stg-us")?;
    let mut predating = first.clone();
    predating.observed_at = before.observed_at;
    assert!(lab.confirm(predating).is_err());
    lab.step("health 1 2")?;
    // Even a same-second replacement has a new health sequence.
    assert!(lab.confirm(first).is_err());
    lab.step("revalidate 3 2")?;
    Ok(())
}

#[test]
fn production_revalidation_requires_new_approval_after_each_wave() -> Test {
    let mut lab = Lab::new()?;
    for t in 1..=5 {
        if t == 5 {
            lab.step("approve 1")?;
        }
        for op in ["start", "finish", "health"] {
            lab.step(&format!("{op} {t} 1"))?;
        }
    }
    lab.retain_all()?;
    lab.submit()?;
    for t in 1..=4 {
        lab.step(&format!("revalidate {t} 2"))?;
        lab.step(&format!("health {t} 2"))?;
    }
    assert!(lab.step("revalidate 5 2").is_err());
    lab.step("approve 2")?;
    assert!(lab.step("start 5 2").is_err());
    lab.step("revalidate 5 2")?;
    lab.step("health 5 2")?;
    assert_eq!(
        lab.state.progress["prod"]
            .committed
            .as_ref()
            .ok_or("missing activation")?
            .ticket
            .subject
            .revision,
        1
    );
    assert_eq!(
        lab.state.progress["prod"]
            .health
            .as_ref()
            .ok_or("missing production health")?
            .subject
            .revision,
        2
    );
    let state = lab
        .journal
        .as_mut()
        .ok_or("offline")?
        .execute_live(Command::Status)?;
    assert_eq!(state.verified.len(), 5);
    assert!(state.eligible.is_empty() && state.revalidatable.is_empty());
    Ok(())
}

#[test]
fn approval_integrity_anchor_and_negative_evidence() -> Test {
    let mut lab = Lab::new()?;
    let old = lab.state.head.clone();
    lab.step("start 1 1")?;
    let ticket = lab.ticket("qa")?;
    lab.anchor(&old)?;
    let journal = lab.journal.as_mut().ok_or("journal")?;
    assert!(journal.authorize_live(&ticket).is_err());
    assert!(!journal.execute_live(Command::Status)?.anchored);
    assert!(lab.step("finish 1 1").is_err());
    lab.anchor(&lab.state.head)?;
    let journal = lab.journal.as_mut().ok_or("journal")?;
    let current = journal.authorize_live(&ticket)?;
    assert_eq!(current.review, lab.review);
    let mut bad = ticket.clone();
    bad.subject.release.ir_digest = digest(&"bad")?;
    assert!(journal.authorize_live(&bad).is_err());
    lab.step("finish 1 1")?;
    lab.step("health 1 1")?;
    lab.step("start 2 1")?;
    lab.step("wrongConfig 1 1")?;
    assert!(lab.step("finish 2 1").is_err());
    assert!(lab.step("start 3 1").is_err());
    lab.step("health 1 1")?;
    lab.step("finish 2 1")?;
    assert!(lab.step("start 2 1").is_err());
    Ok(())
}

#[test]
fn malformed_graph_or_in_place_rollback_cannot_be_approved() -> Test {
    let mut lab = Lab::new()?;
    lab.step("start 1 1")?;
    lab.step("finish 1 1")?;
    let original = lab.review.clone();
    lab.review.revision += 1;
    assert!(lab.submit().is_err());
    lab.review
        .resolution
        .targets
        .get_mut("pre")
        .ok_or("pre")?
        .requires
        .pop();
    assert!(lab.submit().is_err());
    lab.review = original;
    lab.replace()?;
    assert!(lab.step("start 1 1").is_err());
    lab.step("start 1 2")?;
    Ok(())
}

#[test]
fn reviewer_cannot_swap_production_and_qa_under_unchanged_platform_digest() -> Test {
    let mut lab = Lab::new()?;
    lab.review.revision = 2;
    let targets = &mut lab.review.resolution.targets;
    targets.get_mut("prod").ok_or("prod")?.stage = fleet::catalog::Stage::Qa;
    targets.get_mut("qa").ok_or("qa")?.stage = fleet::catalog::Stage::Production;
    targets.get_mut("prod").ok_or("prod")?.requires.clear();
    targets.get_mut("qa").ok_or("qa")?.requires = vec!["pre".into()];
    for id in ["stg-eu", "stg-us"] {
        targets.get_mut(id).ok_or("stage")?.requires = vec!["prod".into()];
    }
    let result = lab
        .submit()
        .err()
        .ok_or("unenrolled production was admitted")?;
    assert!(result.to_string().contains("protected enrollment"));
    assert!(lab.step("start 5 1").is_err());
    Ok(())
}

#[test]
fn peer_commands_hold_a_running_activation_only_until_witnessed() -> Test {
    let mut lab = Lab::new()?;
    for op in ["start 1 1", "finish 1 1", "health 1 1", "start 2 1"] {
        lab.step(op)?;
    }
    let ticket = lab.ticket("stg-eu")?;
    let previous = lab.state.head.clone();
    let journal = lab.journal.as_mut().ok_or("offline")?;
    let review = journal.authorize_live(&ticket)?.review;
    lab.state = journal.execute_live(Command::Start {
        target: "stg-us".into(),
        executor: "github-202-1".into(),
        revision: 1,
    })?;
    assert!(matches!(
        journal.authorize_live(&ticket),
        Err(fleet::Error::Unwitnessed(_))
    ));
    lab.anchor(&lab.state.head)?;
    let journal = lab.journal.as_mut().ok_or("offline")?;
    assert_eq!(journal.authorize_live(&ticket)?.review, review);

    // A diverging or restored journal is never mistaken for a slow witness.
    let mut ahead = lab.state.head.clone();
    ahead.sequence += 1;
    let mut diverged = lab.state.head.clone();
    diverged.checksum = previous.checksum;
    for head in [ahead, diverged] {
        lab.anchor(&head)?;
        let journal = lab.journal.as_mut().ok_or("offline")?;
        assert!(matches!(
            journal.authorize_live(&ticket),
            Err(fleet::Error::Invalid(_))
        ));
    }
    Ok(())
}

#[test]
fn abandoned_before_allocation_recovers_physical_sequence_and_rejects_old_authority() -> Test {
    let mut lab = Lab::new()?;
    lab.step("start 1 1")?;
    let old = lab.ticket("qa")?;
    lab.replace()?;
    assert!(lab.step("start 1 2").is_err());
    lab.step("abandon 1")?;
    lab.step("crash")?;
    lab.step("recover")?;
    lab.step("start 1 2")?;
    let fresh = lab.ticket("qa")?;
    assert_eq!(fresh.subject.release.sequence, 1);
    assert_eq!(
        fresh.subject.release.transition,
        old.subject.release.transition
    );
    assert_ne!(fresh.subject.revision, old.subject.revision);
    let journal = lab.journal.as_mut().ok_or("journal unavailable")?;
    assert!(journal.authorize_live(&old).is_err());
    journal.authorize_live(&fresh)?;
    Ok(())
}

#[test]
fn only_the_enrolled_preview_lifetime_can_be_reviewed() -> Test {
    let mut lab = Lab::setup(true)?;
    lab.review.revision = 2;
    let t = lab
        .review
        .resolution
        .targets
        .get_mut("142")
        .ok_or("missing preview")?;
    let pr = t.preview.as_mut().ok_or("missing lifecycle")?;
    pr.expires_at += 100;
    t.input.profile.valid_until = Some(pr.expires_at);
    t.input_digest = digest(&t.input)?;
    assert!(lab.submit().is_err());
    Ok(())
}

#[test]
fn untouched_allocations_survive_supersession() -> Test {
    let mut lab = Lab::new()?;
    lab.step("start 1 1")?;
    lab.step("finish 1 1")?;
    lab.replace()?;
    lab.step("start 1 2")?;
    lab.step("finish 1 2")?;
    lab.step("health 1 2")?;
    lab.step("start 2 2")?;
    let id = target("2")?;
    assert_eq!(lab.ticket(id)?.subject.release.sequence, 1);
    lab.step("abandon 2")?;
    lab.step("start 2 2")?;
    assert_eq!(lab.ticket(id)?.subject.release.sequence, 1);
    Ok(())
}

#[test]
fn approval_follows_exact_predecessor_and_earliest_deadline_survives_later_io() -> Test {
    let mut lab = Lab::new()?;
    for id in 1..=4 {
        lab.step(&format!("start {id} 1"))?;
        lab.step(&format!("finish {id} 1"))?;
        lab.step(&format!("health {id} 1"))?;
    }
    let mut sample = lab.state.progress["pre"]
        .health
        .clone()
        .ok_or("no pre-prod")?;
    sample.sequence += 1;
    sample.tls_valid_until = now()? + 15;
    lab.send(Command::Observe {
        health: Box::new(lab.probe.sign(HEALTH, sample)?),
    })?;
    lab.step("approve 1")?;
    lab.step("start 5 1")?;
    let ticket = lab.ticket("prod")?;
    let authorization = lab
        .journal
        .as_mut()
        .ok_or("offline")?
        .authorize_live(&ticket)?;
    assert_eq!(
        authorization.expires_at,
        lab.state.progress["pre"]
            .health
            .as_ref()
            .ok_or("pre")?
            .tls_valid_until
    );
    authorization.check_at(authorization.expires_at - 1)?;
    assert!(authorization.check_at(authorization.expires_at).is_err());
    assert!(
        authorization
            .check_at(authorization.checked_at - 1)
            .is_err()
    );
    lab.sequence += 1;
    lab.step("health 4 1")?;
    assert!(
        lab.journal
            .as_mut()
            .ok_or("offline")?
            .authorize_live(&ticket)
            .is_err()
    );
    assert!(lab.step("finish 5 1").is_err());
    Ok(())
}

#[test]
fn negative_host_or_profile_displaces_green_for_both_ci_and_promotion() -> Test {
    let mut lab = Lab::new()?;
    lab.step("start 1 1")?;
    lab.step("finish 1 1")?;
    lab.step("health 1 1")?;
    let status = |lab: &mut Lab| -> Test<Reply> {
        Ok(lab
            .journal
            .as_mut()
            .ok_or("offline")?
            .execute_live(Command::Status)?)
    };
    assert_eq!(status(&mut lab)?.verified, ["qa"]);
    let sample = lab.state.progress["qa"].health.clone().ok_or("no health")?;
    for bad in [
        Health {
            sequence: 2,
            hostname: "peer.invalid".into(),
            ..sample.clone()
        },
        Health {
            sequence: 3,
            observed_profile: digest(&"other")?,
            ..sample
        },
    ] {
        lab.send(Command::Observe {
            health: Box::new(lab.probe.sign(HEALTH, bad)?),
        })?;
        let seen = status(&mut lab)?;
        assert!(seen.anchored && seen.verified.is_empty() && seen.eligible.is_empty());
    }
    Ok(())
}

#[test]
fn same_name_service_replacement_displaces_staging_health() -> Test {
    let mut lab = Lab::new()?;
    for id in [1, 2, 3] {
        for action in ["start", "finish", "health"] {
            lab.step(&format!("{action} {id} 1"))?;
        }
    }
    let current = lab.state.progress["stg-eu"]
        .health
        .clone()
        .ok_or("staging health missing")?;
    let mut replaced = current.clone();
    replaced.sequence += 1;
    "replacement-service".clone_into(&mut replaced.service_uid);
    lab.send(Command::Observe {
        health: Box::new(lab.probe.sign(HEALTH, replaced)?),
    })?;
    assert!(lab.step("start 4 1").is_err());
    let status = lab
        .journal
        .as_mut()
        .ok_or("offline")?
        .execute_live(Command::Status)?;
    assert!(status.verified.iter().any(|s| s == "stg-us"));
    assert!(!status.verified.iter().any(|s| s == "stg-eu"));
    assert!(
        lab.send(Command::Observe {
            health: Box::new(lab.probe.sign(HEALTH, current)?),
        })
        .is_err()
    );
    assert!(lab.step("start 4 1").is_err());
    Ok(())
}

#[test]
fn lost_external_success_needs_two_attestations_and_new_review() -> Test {
    let mut lab = Lab::new()?;
    lab.step("start 1 1")?;
    let old = lab.ticket("qa")?;
    lab.replace()?;
    assert!(lab.step("finish 1 1").is_err());
    let generation = old.subject.release.generation.clone();
    let receipt = Receipt {
        ticket: old.clone(),
        observed_at: now()?,
        generation: generation.clone(),
        artifact_digest: old.subject.release.release_digest.clone(),
        registry_revision: "rv-4".into(),
        service_uid: "service-qa".into(),
        evidence_digest: digest(&"observed")?,
    };
    let mut drain = Drain {
        ticket: old,
        observed_at: now()?,
        stopped: true,
        no_pending_writes: false,
        observed_next_sequence: 2,
        observed_generation: Some(generation.clone()),
        evidence_digest: digest(&"stopped")?,
    };
    let observed = lab.probe.sign(RECEIPT, receipt)?;
    assert!(
        lab.send(Command::Reconcile {
            receipt: Box::new(observed.clone()),
            drain: Box::new(lab.recovery.sign(DRAIN, drain.clone())?)
        })
        .is_err()
    );
    drain.no_pending_writes = true;
    lab.send(Command::Reconcile {
        receipt: Box::new(observed),
        drain: Box::new(lab.recovery.sign(DRAIN, drain)?),
    })?;
    lab.step("crash")?;
    lab.step("recover")?;
    assert!(lab.state.progress["qa"].committed.is_none());
    assert!(lab.step("start 1 2").is_err());
    assert!(lab.step("start 2 2").is_err());
    lab.review.revision = 3;
    assert!(lab.submit().is_err());
    let release = lab.review.releases.get_mut("qa").ok_or("missing QA")?;
    release.expected_generation = Some(generation);
    let names = deploy::allocation_names(&release.registry_uid, 2)?;
    release.sequence = 2;
    release.generation = names.generation_id;
    release.transition = names.transition_id;
    lab.submit()?;
    lab.step("start 1 3")?;
    assert!(lab.step("start 2 3").is_err());
    Ok(())
}
