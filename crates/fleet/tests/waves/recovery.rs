#[path = "replay_recovery.rs"]
mod replay_recovery;

use super::{Command, Lab, Test, Ticket, digest, now};
use deploy::{Phase, RecoveryPoint};
use fleet::waves::{Action, INTERRUPT, Interruption, OBSERVE_RECOVERY, RECOVERY, Recovery};
use std::collections::BTreeMap;

fn stopped(ticket: Ticket, phase: Phase) -> Test<Interruption> {
    let release = &ticket.subject.release;
    let point = RecoveryPoint {
        registry_uid: release.registry_uid.clone(),
        transition: release.transition.clone(),
        generation: release.generation.clone(),
        logical_executor: ticket.logical_executor().into(),
        phase,
        revision: u64::from(phase != Phase::Planned),
        resource_version: "300".into(),
        stored_digest: digest(&("transition", &ticket, phase))?,
        upgrade: release.expected_generation.is_some(),
        drain_started: false,
    };
    Ok(Interruption {
        point,
        ticket,
        stopped: true,
        access_revoked: true,
        in_flight: 0,
        evidence_digest: digest(&"provider drain")?,
        observed_at: now()?,
    })
}

impl Lab {
    fn stop(&mut self, stop: &Interruption) -> Test {
        self.send(Command::Interrupt {
            interruption: Box::new(self.recovery.sign(INTERRUPT, stop.clone())?),
        })
    }

    fn renew(&mut self, stop: &Interruption) -> Test {
        self.retain_all()?;
        self.review
            .interruptions
            .insert(stop.ticket.subject.target.clone(), digest(stop)?);
        self.submit()
    }

    fn read_recovery(&self, stop: &Interruption) -> Test<Recovery> {
        let id = &stop.ticket.subject.target;
        let mut point = stop.point.clone();
        "312".clone_into(&mut point.resource_version);
        let peers = &self.review.resolution.targets[id].requires;
        let observations = peers
            .iter()
            .map(|id| (id, &self.state.progress[id].health))
            .collect::<BTreeMap<_, _>>();
        Ok(Recovery {
            subject: self.review.subject(id)?,
            interruption_digest: digest(stop)?,
            predecessor_digest: digest(&observations)?,
            approval_digest: self.state.progress[id]
                .approval
                .as_ref()
                .map(digest)
                .transpose()?,
            point,
            action: Action::Continue,
            executor: "github-202-1".into(),
            observed_at: now()?,
            expires_at: now()? + 120,
        })
    }

    fn resume(&mut self, grant: &Recovery) -> Test {
        self.send(Command::Resume {
            observation: Box::new(self.probe.sign(OBSERVE_RECOVERY, grant.clone())?),
            approval: Box::new(self.recovery.sign(RECOVERY, grant.clone())?),
        })
    }

    fn anchored(&mut self) -> Test<super::Reply> {
        let answer = self
            .journal
            .as_mut()
            .ok_or("offline")?
            .execute_live(Command::Status)?;
        assert!(answer.anchored);
        Ok(answer)
    }

    fn authorize(&mut self, ticket: &Ticket) -> Test<i64> {
        Ok(self
            .journal
            .as_mut()
            .ok_or("offline")?
            .authorize_live(ticket)?
            .expires_at)
    }
}

#[test]
fn interrupted_native_phases_require_a_fresh_ticket_for_the_same_logical_executor() -> Test {
    for phase in [
        Phase::Planned,
        Phase::Staged,
        Phase::Quiesced,
        Phase::Activated,
        Phase::Cleaning,
    ] {
        let mut lab = Lab::new()?;
        lab.step("start 1 1")?;
        let stop = stopped(lab.ticket("qa")?, phase)?;
        lab.stop(&stop)?;
        let status = super::Journal::diagnose(&lab.db, &lab.policy)?;
        assert_eq!(status.targets["qa"].interrupted_phase, Some(phase));
        assert_eq!(
            status.targets["qa"].lifecycle,
            fleet::waves::Lifecycle::Interrupted
        );
        assert!(lab.authorize(&stop.ticket).is_err());
        assert!(!lab.anchored()?.eligible.iter().any(|s| s == "qa"));
        assert!(lab.step("start 1 1").is_err());
        assert!(lab.resume(&lab.read_recovery(&stop)?).is_err());
        lab.renew(&stop)?;
        lab.step("crash")?;
        lab.step("recover")?;
        assert!(lab.step("start 1 2").is_err());
        let grant = lab.read_recovery(&stop)?;
        lab.resume(&grant)?;
        let new = lab.ticket("qa")?;
        assert_ne!(new.nonce, stop.ticket.nonce);
        assert_eq!(new.subject.release, stop.ticket.subject.release);
        assert_eq!(new.logical_executor(), stop.ticket.executor);
        assert_eq!(new.executor, grant.executor);
        assert!(lab.authorize(&new)? <= grant.expires_at);
        assert!(lab.authorize(&stop.ticket).is_err());
        assert!(lab.resume(&grant).is_err());
        assert!(lab.step("abandon 1").is_err());
        lab.step("finish 1 2")?;
        assert!(lab.anchored()?.verified.is_empty());
        lab.step("health 1 2")?;
        assert!(lab.anchored()?.verified.iter().any(|s| s == "qa"));
        lab.step("crash")?;
        lab.step("recover")?;
    }
    Ok(())
}

#[test]
fn require_drain_and_exact_review_of_each_interrupted_allocation() -> Test {
    let mut lab = Lab::new()?;
    lab.step("start 1 1")?;
    let ticket = lab.ticket("qa")?;
    for phase in [Phase::Committed, Phase::Blocked] {
        assert!(lab.stop(&stopped(ticket.clone(), phase)?).is_err());
    }
    let stop = stopped(ticket.clone(), Phase::Quiesced)?;
    for bad in [
        Interruption {
            access_revoked: false,
            ..stop.clone()
        },
        Interruption {
            stopped: false,
            ..stop.clone()
        },
        Interruption {
            in_flight: 1,
            ..stop.clone()
        },
        Interruption {
            observed_at: now()? - 60,
            ..stop.clone()
        },
    ] {
        assert!(lab.stop(&bad).is_err());
    }
    assert!(
        lab.send(Command::Interrupt {
            interruption: Box::new(lab.probe.sign(INTERRUPT, stop.clone())?),
        })
        .is_err()
    );
    lab.authorize(&ticket)?;
    lab.stop(&stop)?;
    assert!(lab.stop(&stop).is_err());
    lab.retain_all()?;
    assert!(lab.submit().is_err());
    lab.review.interruptions.insert("qa".into(), digest(&stop)?);
    let reviewed = lab.review.clone();
    lab.review
        .releases
        .get_mut("qa")
        .ok_or("release")?
        .release_digest = digest(&"wrong")?;
    assert!(lab.submit().is_err());
    lab.review = reviewed;
    lab.submit()
}

#[test]
fn require_two_fresh_matching_signatures_over_the_interrupted_allocation() -> Test {
    let mut lab = Lab::new()?;
    lab.step("start 1 1")?;
    let ticket = lab.ticket("qa")?;
    let stop = stopped(ticket.clone(), Phase::Quiesced)?;
    lab.stop(&stop)?;
    lab.renew(&stop)?;
    let grant = lab.read_recovery(&stop)?;
    assert!(
        lab.send(Command::Resume {
            observation: Box::new(lab.recovery.sign(OBSERVE_RECOVERY, grant.clone())?),
            approval: Box::new(lab.recovery.sign(RECOVERY, grant.clone())?),
        })
        .is_err()
    );
    for incorrect in [
        Recovery {
            executor: ticket.executor,
            ..grant.clone()
        },
        Recovery {
            action: Action::Resize,
            ..grant.clone()
        },
        Recovery {
            expires_at: now()?,
            ..grant.clone()
        },
        Recovery {
            expires_at: now()? + 3600,
            ..grant.clone()
        },
        Recovery {
            predecessor_digest: digest(&"stale")?,
            ..grant.clone()
        },
        Recovery {
            interruption_digest: digest(&"another stop")?,
            ..grant.clone()
        },
        Recovery {
            point: RecoveryPoint {
                phase: Phase::Activated,
                ..grant.point.clone()
            },
            ..grant.clone()
        },
        Recovery {
            point: RecoveryPoint {
                revision: 9,
                ..grant.point.clone()
            },
            ..grant.clone()
        },
        Recovery {
            point: RecoveryPoint {
                stored_digest: digest(&"changed")?,
                ..grant.point.clone()
            },
            ..grant.clone()
        },
        Recovery {
            point: RecoveryPoint {
                logical_executor: "wrong".into(),
                ..grant.point.clone()
            },
            ..grant.clone()
        },
    ] {
        assert!(lab.resume(&incorrect).is_err());
    }
    let mut other = grant.clone();
    "github-209-1".clone_into(&mut other.executor);
    assert!(
        lab.send(Command::Resume {
            observation: Box::new(lab.probe.sign(OBSERVE_RECOVERY, other)?),
            approval: Box::new(lab.recovery.sign(RECOVERY, grant.clone())?),
        })
        .is_err()
    );
    lab.resume(&grant)?;
    lab.retain_all()?;
    lab.review.interruptions.clear();
    assert!(lab.submit().is_err());
    Ok(())
}

#[test]
fn two_stopped_peers_recover_even_if_a_review_superseded_the_second_run() -> Test {
    let mut lab = Lab::new()?;
    for cmd in [
        "start 1 1",
        "finish 1 1",
        "health 1 1",
        "start 2 1",
        "start 3 1",
    ] {
        lab.step(cmd)?;
    }
    let eu = stopped(lab.ticket("stg-eu")?, Phase::Staged)?;
    let us = stopped(lab.ticket("stg-us")?, Phase::Quiesced)?;
    lab.stop(&eu)?;
    lab.renew(&eu)?;
    assert!(lab.authorize(&us.ticket).is_err());
    lab.step("crash")?;
    lab.step("recover")?;
    lab.stop(&us)?;
    lab.renew(&us)?;
    lab.step("revalidate 1 3")?;
    lab.step("health 1 3")?;
    for stop in [&eu, &us] {
        let grant = lab.read_recovery(stop)?;
        lab.resume(&grant)?;
        let resumed = lab.ticket(&grant.subject.target)?;
        assert_eq!(resumed.target_digest, stop.ticket.target_digest);
        assert_eq!(resumed.subject.release, stop.ticket.subject.release);
        lab.authorize(&resumed)?;
    }
    Ok(())
}

#[test]
fn superseded_interruption_requires_the_original_sources_target_and_allocation() -> Test {
    let mut lab = Lab::new()?;
    lab.step("start 1 1")?;
    let stop = stopped(lab.ticket("qa")?, Phase::Quiesced)?;
    let original = lab.review.clone();
    lab.retain_all()?;
    let graph = &mut lab.review.resolution;
    graph
        .sources
        .get_mut("application")
        .ok_or("source")?
        .revision = "e".repeat(40);
    graph.candidate_digest = digest(&(&graph.targets["qa"].input.image, &graph.sources))?;
    for entry in graph.targets.values_mut() {
        entry.candidate_digest.clone_from(&graph.candidate_digest);
    }
    assert_ne!(graph.sources, original.resolution.sources);
    lab.submit()?;
    assert!(lab.authorize(&stop.ticket).is_err());
    lab.stop(&stop)?;
    // The new source vector cannot inherit an unfinished allocation,
    // even though its signed release and application image still match.
    assert!(lab.renew(&stop).is_err());
    lab.review = original;
    lab.review.revision = 2;
    lab.retain_all()?;
    lab.review.interruptions.insert("qa".into(), digest(&stop)?);
    let exact = lab.review.clone();
    lab.review
        .resolution
        .targets
        .get_mut("qa")
        .ok_or("qa")?
        .enrollment_digest = digest(&"new transport")?;
    assert!(lab.submit().is_err());
    lab.review = exact;
    lab.submit()?;
    lab.resume(&lab.read_recovery(&stop)?)?;
    assert_eq!(
        lab.ticket("qa")?.subject.release,
        stop.ticket.subject.release
    );
    Ok(())
}

#[test]
fn a_second_failure_retires_both_prior_attempts_and_keeps_the_original_binding() -> Test {
    let mut lab = Lab::new()?;
    lab.step("start 1 1")?;
    let stop = stopped(lab.ticket("qa")?, Phase::Planned)?;
    lab.stop(&stop)?;
    lab.renew(&stop)?;
    lab.resume(&lab.read_recovery(&stop)?)?;
    let another = stopped(lab.ticket("qa")?, Phase::Cleaning)?;
    lab.stop(&another)?;
    lab.renew(&another)?;
    let mut grant = lab.read_recovery(&another)?;
    for executor in [&stop.ticket.executor, &another.ticket.executor] {
        grant.executor.clone_from(executor);
        assert!(lab.resume(&grant).is_err());
    }
    "github-203-2".clone_into(&mut grant.executor);
    lab.resume(&grant)?;
    assert_eq!(lab.ticket("qa")?.logical_executor(), stop.ticket.executor);
    lab.step("finish 1 3")
}

#[test]
fn only_a_reviewed_pre_drain_upgrade_may_resize() -> Test {
    for (phase, drain_started, allowed) in [
        (Phase::Planned, false, true),
        (Phase::Staged, false, true),
        (Phase::Staged, true, false),
        (Phase::Quiesced, false, false),
    ] {
        let mut lab = Lab::new()?;
        lab.step("start 1 1")?;
        lab.step("finish 1 1")?;
        lab.replace()?;
        lab.step("start 1 2")?;
        let mut stop = stopped(lab.ticket("qa")?, phase)?;
        stop.point.drain_started = drain_started;
        lab.stop(&stop)?;
        lab.renew(&stop)?;
        let mut grant = lab.read_recovery(&stop)?;
        grant.action = Action::Resize;
        assert_eq!(lab.resume(&grant).is_ok(), allowed);
    }
    Ok(())
}

#[test]
fn production_recovery_rechecks_fresh_approval_and_predecessor_at_each_boundary() -> Test {
    let mut lab = Lab::new()?;
    for t in 1..=4 {
        for op in ["start", "finish", "health"] {
            lab.step(&format!("{op} {t} 1"))?;
        }
    }
    lab.step("approve 1")?;
    lab.step("start 5 1")?;
    let stop = stopped(lab.ticket("prod")?, Phase::Activated)?;
    lab.stop(&stop)?;
    lab.renew(&stop)?;
    for t in 1..=4 {
        lab.step(&format!("revalidate {t} 2"))?;
        lab.step(&format!("health {t} 2"))?;
    }
    assert!(lab.resume(&lab.read_recovery(&stop)?).is_err());
    lab.step("approve 2")?;
    let grant = lab.read_recovery(&stop)?;
    assert!(
        lab.resume(&Recovery {
            approval_digest: None,
            ..grant.clone()
        })
        .is_err()
    );
    lab.resume(&grant)?;
    let new = lab.ticket("prod")?;
    lab.authorize(&new)?;
    lab.step("health 4 2")?;
    assert!(lab.authorize(&new).is_err());
    assert!(lab.step("finish 5 2").is_err());
    Ok(())
}
