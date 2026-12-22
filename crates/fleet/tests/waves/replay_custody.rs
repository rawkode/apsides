//! Replay custody.qnt cases against the real signature, policy, preflight
//! and registry checks. The independent ticket issuer and clock are inputs.
use super::{
    AVAILABILITY, Availability, Lab, PIN, Pin, REBUILD, Rebuild, Signed, Signer, Test, Ticket,
    allocation, archive, digest, now, report, signer,
};
use std::collections::BTreeMap;

struct Run {
    lab: Lab,
    key: Signer,
    prior: Signed<Pin>,
    installed: deploy::GenerationAllocation,
    ticket: Ticket,
    clock: i64,
    serial: u32,
    sample: Option<Signed<Availability>>,
    pin: String,
    dispatches: u32,
}

impl Run {
    fn begin() -> Test<Self> {
        let key = signer()?;
        let mut lab = Lab::with_custodian(false, key.public_key())?;
        lab.step("start 1 1")?;
        let old = lab.ticket("qa")?;
        let prior = archive(&lab, &key, &old)?;
        let installed = allocation(&old)?;
        lab.step("finish 1 1")?;
        lab.replace()?;
        lab.step("start 1 2")?;
        let ticket = lab.ticket("qa")?;
        Ok(Self {
            lab,
            key,
            prior,
            installed,
            ticket,
            clock: now()?,
            serial: 0,
            sample: None,
            pin: String::new(),
            dispatches: 0,
        })
    }

    fn observe(&mut self, mode: u8) -> Test {
        let mut sample = report(&self.lab, &self.key, &self.ticket)?;
        self.serial += 1;
        sample.observed_at = self.clock;
        sample.expires_at = self.clock + 2;
        sample.readback_digest = digest(&("probe", self.serial))?;
        let mut p = self.prior.payload.clone();
        match mode {
            0 | 1 | 9 => {}
            2 => p.retained_until -= 1,
            3 => {
                p.archive
                    .artifact
                    .as_mut()
                    .ok_or("missing archive")?
                    .trust_policy_digest = digest(&"old trust")?;
            }
            4..=7 => p.archive.enrollment_digest = digest(&"old enrollment")?,
            8 | 10 => {
                let mut current = sample.current.payload;
                if mode == 8 {
                    current
                        .archive
                        .artifact
                        .as_mut()
                        .ok_or("missing archive")?
                        .release_digest = digest(&"wrong release")?;
                } else {
                    current.archive.artifact = None;
                }
                sample.current = self.key.sign(PIN, current)?;
            }
            _ => return Err("unknown custody case".into()),
        }
        let prior = self.key.sign(PIN, p)?;
        if (5..=7).contains(&mode) {
            let mut replacement = self.prior.payload.clone();
            if mode == 6 {
                replacement.archive.sources_digest = digest(&"other source")?;
            }
            let approval = Rebuild {
                ticket_digest: digest(&self.ticket)?,
                previous_digest: digest(&prior)?,
                replacement: self.key.sign(PIN, replacement)?,
            };
            let reviewer = if mode == 7 {
                &self.key
            } else {
                &self.lab.owner
            };
            sample.rebuild = Some(reviewer.sign(REBUILD, approval)?);
        }
        sample.previous = (mode != 1).then_some(prior);
        let key = if mode == 9 {
            &self.lab.owner
        } else {
            &self.key
        };
        self.sample = Some(key.sign(AVAILABILITY, sample)?);
        Ok(())
    }

    fn step(&mut self, command: &str) -> Test {
        match command.split_whitespace().collect::<Vec<_>>().as_slice() {
            ["observe", mode] => self.observe(mode.parse()?)?,
            ["tick"] => self.clock += 1,
            ["renew"] => {
                self.ticket.nonce = digest(&"new attempt")?;
                self.ticket.executor = "github-201-2".into();
                self.ticket.issued_at = self.clock;
            }
            ["replace"] => self.installed.artifact_digest = digest(&"unrelated generation")?,
            ["preflight" | "dispatch"] => {
                let proof = self.sample.as_ref().ok_or("no sample")?;
                let data =
                    proof.check(&self.lab.policy, &self.lab.review, &self.ticket, self.clock)?;
                if command == "preflight" {
                    self.pin = digest(proof)?;
                } else {
                    proof.require_preflight(&self.pin)?;
                    data.check_baseline(&self.ticket, Some(&self.installed))?;
                    self.dispatches += 1;
                }
            }
            _ => return Err("unknown custody operation".into()),
        }
        Ok(())
    }
}

#[test]
fn shared_custody_traces() -> Test {
    let traces: BTreeMap<String, Vec<String>> =
        serde_json::from_str(include_str!("../../../../verification/traces/custody.json"))?;
    assert_eq!(traces.len(), 7);
    for (name, commands) in traces {
        let mut run = Run::begin()?;
        let head = run.lab.state.head.clone();
        for cmd in commands {
            if let Some(denied) = cmd.strip_prefix('!') {
                let pin = run.pin.clone();
                let count = run.dispatches;
                assert!(run.step(denied).is_err(), "{name} allowed {denied}");
                assert_eq!(run.pin, pin, "{name} changed preflight pin");
                assert_eq!(run.dispatches, count);
            } else {
                run.step(&cmd)?;
            }
        }
        assert_eq!(run.dispatches, u32::from(name != "replacedRegistry"));
        assert_eq!(run.lab.journal.as_ref().ok_or("offline")?.audit()?, head);
    }
    Ok(())
}
