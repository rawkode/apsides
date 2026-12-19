//! Commands shared with the bounded recovery model. Native CAS has a
//! separate platform test and is outside this journal adapter.
use super::{Lab, Test, Ticket};
use crate::{Command, Journal, digest, now};
use deploy::Phase;
use fleet::waves::{OBSERVE_RECOVERY, RECOVERY};
use std::collections::BTreeMap;

fn replay(lab: &mut Lab, runs: &mut BTreeMap<String, Ticket>, command: &str) -> Test {
    let args = command.split_whitespace().collect::<Vec<_>>();
    match args.as_slice() {
        ["crash"] => lab.step("crash"),
        ["restart"] => lab.step("recover"),
        ["authorize", actor] => {
            lab.authorize(runs.get(*actor).ok_or("unrecognized run")?)?;
            Ok(())
        }
        ["stop", exited, revoked, pending] => {
            let mut proof = super::stopped(lab.ticket("qa")?, Phase::Staged)?;
            proof.stopped = *exited == "1";
            proof.access_revoked = *revoked == "1";
            proof.in_flight = pending.parse()?;
            lab.stop(&proof)
        }
        ["review"] => {
            let stop = lab.state.progress["qa"]
                .interrupted
                .clone()
                .ok_or("not stopped")?;
            lab.renew(&stop)
        }
        [
            mode @ ("resume" | "wrongSigner" | "wrongRevision" | "expired"),
            actor,
        ] => {
            let stop = lab.state.progress["qa"]
                .interrupted
                .as_ref()
                .ok_or("not stopped")?;
            let mut grant = lab.read_recovery(stop)?;
            grant.executor = format!("github-201-{actor}");
            if *mode == "wrongRevision" {
                grant.point.revision += 1;
            }
            if *mode == "expired" {
                grant.expires_at = now()?;
            }
            if *mode == "wrongSigner" {
                return lab.send(Command::Resume {
                    observation: Box::new(lab.recovery.sign(OBSERVE_RECOVERY, grant.clone())?),
                    approval: Box::new(lab.recovery.sign(RECOVERY, grant)?),
                });
            }
            lab.resume(&grant)?;
            let ticket = lab.ticket("qa")?;
            assert_eq!(ticket.executor, grant.executor);
            assert_eq!(ticket.logical_executor(), "github-201-1");
            assert_eq!(
                digest(&ticket.subject.release)?,
                digest(&runs["1"].subject.release)?
            );
            assert!(runs.insert((*actor).into(), ticket).is_none());
            Ok(())
        }
        _ => Err(format!("unexpected recovery opcode {command}").into()),
    }
}

#[test]
fn replay_quint_recovery_against_the_persistent_journal() -> Test {
    let traces: BTreeMap<String, Vec<String>> = serde_json::from_str(include_str!(
        "../../../../verification/traces/recovery.json"
    ))?;
    assert_eq!(traces.len(), 2);
    for (name, trace) in traces {
        let mut lab = Lab::new()?;
        lab.step("start 1 1")?;
        lab.step("finish 1 1")?;
        lab.replace()?;
        lab.step("start 1 2")?;
        let mut runs = BTreeMap::from([("1".into(), lab.ticket("qa")?)]);
        for op in trace {
            let before = lab.state.head.clone();
            if let Some(command) = op.strip_prefix('!') {
                assert!(
                    replay(&mut lab, &mut runs, command).is_err(),
                    "{name} accepted {command}"
                );
                let journal = Journal::open(&lab.db, lab.policy.clone())?;
                assert_eq!(journal.audit()?, before, "{name} changed on {command}");
            } else {
                replay(&mut lab, &mut runs, &op)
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
