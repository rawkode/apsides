//! Durable, ordered occurrence bridge. One protected SQLite file per source lane.
//!
//! No external effect is performed or authorized here. The bridge stores a
//! signed input, checks a matching advisory result, and journals a handoff to
//! an independent owner. Confirmation requires that owner's signed read-back.
//! See `INBOX.md` for the wire protocol, clock and storage assumptions.

mod decisions;
mod storage;

use crate::{Error, Result, label, require, sha256, signature::Signed};
use compiler_core::digest;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

pub const INPUT_PURPOSE: &str = "apsides.dev/occurrence-input/v1";
pub const RECEIPT_PURPOSE: &str = "apsides.dev/occurrence-receipt/v1";
pub const CHECKPOINT_PURPOSE: &str = "apsides.dev/occurrence-checkpoint/v1";
pub const RECOVERY_PURPOSE: &str = "apsides.dev/occurrence-recovery/v1";

const MAX_SEQUENCE: u64 = (1 << 53) - 1;
const MAX_TIME: u64 = 253_402_300_799;
const MAX_AGE: u64 = 300;
pub type Data = BTreeMap<String, String>;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum Scenario {
    Promotion,
    Incident,
    Migration,
    Workflow,
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Scope {
    pub tenant: String,
    pub domain: String,
    pub generation: u64,
    pub scenario: Scenario,
    pub subject_digest: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Policy {
    pub scope: Scope,
    pub first_sequence: u64,
    pub receipt_limit: u16,
    pub max_attempts: u8,
    pub ingress_key: String,
    pub receipt_key: String,
    pub recovery_key: String,
}

impl Policy {
    fn validate(&self) -> Result<()> {
        let scope = &self.scope;
        require(
            label(&scope.tenant)
                && label(&scope.domain)
                && scope.generation > 0
                && sha256(&scope.subject_digest)
                && (1..=MAX_SEQUENCE).contains(&self.first_sequence)
                && (1..=64).contains(&self.receipt_limit)
                && (1..=8).contains(&self.max_attempts),
            "invalid occurrence lane policy",
        )?;
        for key in [&self.ingress_key, &self.receipt_key, &self.recovery_key] {
            require(
                key.len() == 44 && crate::signature::public_key(key).is_ok(),
                "invalid occurrence public key",
            )?;
        }
        require(
            self.ingress_key != self.receipt_key
                && self.ingress_key != self.recovery_key
                && self.receipt_key != self.recovery_key,
            "occurrence roles require separate keys",
        )
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub scope: Scope,
    pub data: Data,
}

/// Identifies one dispatch. The idempotency key stays constant across attempts.
/// The independent owner must not infer authorization from this record.
#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Ticket {
    pub key: String,
    pub input_digest: String,
    pub decision_digest: String,
    pub attempt: u8,
    pub issued_at: u64,
    pub expires_at: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    Applied,
    AbsentAndDrained,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Settlement {
    pub ticket: Ticket,
    pub outcome: Outcome,
    pub observed_at: u64,
    pub expires_at: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum Resolution {
    Replay,
    Retire,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Recovery {
    pub key: String,
    pub input_digest: String,
    pub attempts: u8,
    pub resolution: Resolution,
    pub observed_at: u64,
    pub expires_at: u64,
}

/// The workflow owner observed a waiting checkpoint without any side effect.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Checkpoint {
    pub key: String,
    pub input_digest: String,
    pub decision: Data,
    pub observed_at: u64,
    pub expires_at: u64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, tag = "command", rename_all = "kebab-case")]
pub enum Command {
    Status,
    Accept { input: Signed<Input> },
    Publish,
    Dispatch { key: String, decision: Data },
    Resolve { receipt: Signed<Settlement> },
    Checkpoint { ack: Signed<Checkpoint> },
    Recover { order: Signed<Recovery> },
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum Phase {
    Ready,
    Uncertain,
    Dead,
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Outstanding {
    pub key: String,
    pub input_digest: String,
    pub phase: Phase,
    pub attempts: u8,
    pub ready_at: u64,
    pub expires_at: u64,
    pub ticket: Option<Ticket>,
    pub dead_at: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub enum CompletionKind {
    Applied,
    Waiting,
    Retired,
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Completion {
    pub sequence: u64,
    pub key: String,
    pub evidence_digest: String,
    pub kind: CompletionKind,
}

/// Only Publish includes raw (schema-validated, non-secret) input data.
/// Uncertain tickets in status are for lookup, never permission to resend.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Reply {
    pub cursor: u64,
    pub checkpoint: String,
    pub outstanding: Option<Outstanding>,
    pub receipts: Vec<Completion>,
    pub publication: Option<Data>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    accepted_at: u64,
    input: Signed<Input>,
    status: Outstanding,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Lane {
    policy: String,
    clock: u64,
    cursor: u64,
    pending: Option<Pending>,
    receipts: Vec<Completion>,
}

pub struct Inbox {
    connection: Connection,
    policy: Policy,
}

impl Inbox {
    /// Create a new, explicitly enrolled local lane. Never reinitialize a store.
    ///
    /// # Errors
    /// Rejects invalid policy, a non-absolute or existing path, or storage errors.
    pub fn create(path: &Path, policy: Policy) -> Result<Self> {
        policy.validate()?;
        let connection = storage::create(path, &policy)?;
        Ok(Self { connection, policy })
    }

    /// Reopen an existing lane without resetting the durable replay cursor.
    ///
    /// # Errors
    /// Rejects missing, corrupt, incompatible or differently bound stores.
    pub fn open(path: &Path, policy: Policy) -> Result<Self> {
        policy.validate()?;
        let connection = storage::open(path, &policy)?;
        Ok(Self { connection, policy })
    }

    /// Make a transition with a supplied clock for deterministic replay.
    /// Live callers use [`Self::execute_live`] to sample after lock acquisition.
    /// No response is
    /// returned before commit. Never dispatch again after an ambiguous failure.
    ///
    /// # Errors
    /// Returns a redacted error on failed verification, stale evidence, a
    /// conflicting transition, an exhausted budget or a storage failure.
    pub fn execute(&mut self, command: Command, now: u64) -> Result<Reply> {
        storage::execute(&mut self.connection, &self.policy, command, || Ok(now))
    }

    /// Run a command using a fresh clock sampled under the SQLite writer lock.
    /// Expiry and clock observations persist even on a rejected command.
    ///
    /// # Errors
    /// As [`Self::execute`], including unavailable or regressing system time.
    pub fn execute_live(&mut self, command: Command) -> Result<Reply> {
        storage::execute(&mut self.connection, &self.policy, command, || {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_secs())
                .map_err(|_| Error::Invalid("occurrence clock unavailable"))
        })
    }
}

fn fresh(observed: u64, expires: u64, now: u64) -> Result<()> {
    require(
        observed > 0
            && observed <= now
            && now < expires
            && expires <= MAX_TIME
            && expires - observed <= MAX_AGE,
        "stale or invalid occurrence deadline",
    )
}

impl Lane {
    fn observe(&mut self, now: u64) -> Result<()> {
        require(
            now >= self.clock && (1..=MAX_TIME).contains(&now),
            "occurrence clock regressed or out of bounds",
        )?;
        if let Some(item) = &mut self.pending
            && item.status.phase == Phase::Ready
            && now >= item.status.expires_at
        {
            item.status.phase = Phase::Dead;
            item.status.dead_at = Some(item.status.expires_at);
        }
        self.clock = now;
        Ok(())
    }

    fn apply(&mut self, policy: &Policy, command: Command, now: u64) -> Result<Option<Data>> {
        match command {
            Command::Accept { input } => self.accept(policy, input, now)?,
            Command::Checkpoint { ack } => self.checkpoint(policy, &ack, now)?,
            Command::Resolve { receipt } => self.resolve(policy, &receipt, now)?,
            Command::Recover { order } => self.recover(policy, &order, now)?,
            Command::Dispatch { key, decision } => {
                self.ready(now)?.dispatch(&key, &decision, now)?;
            }
            Command::Publish => return Ok(Some(self.ready(now)?.input.payload.data.clone())),
            Command::Status => {}
        }
        Ok(None)
    }

    fn accept(&mut self, policy: &Policy, input: Signed<Input>, now: u64) -> Result<()> {
        require(self.pending.is_none(), "occurrence lane occupied")?;
        let event = decisions::verify(&input, policy, now)?;
        require(
            event.sequence == self.cursor + 1
                && self.receipts.iter().all(|old| old.key != event.key),
            "replayed or out-of-order occurrence",
        )?;
        let status = Outstanding {
            key: event.key,
            input_digest: digest(&input)?,
            phase: Phase::Ready,
            attempts: 0,
            ready_at: now,
            expires_at: event.expires,
            ticket: None,
            dead_at: None,
        };
        self.pending = Some(Pending {
            accepted_at: now,
            input,
            status,
        });
        Ok(())
    }

    fn pending(&mut self) -> Result<&mut Pending> {
        self.pending
            .as_mut()
            .ok_or(Error::Invalid("occurrence lane empty"))
    }

    fn ready(&mut self, now: u64) -> Result<&mut Pending> {
        let item = self.pending()?;
        require(
            item.status.phase == Phase::Ready && now >= item.status.ready_at,
            "occurrence held or awaiting retry",
        )?;
        Ok(item)
    }

    fn checkpoint(&mut self, policy: &Policy, ack: &Signed<Checkpoint>, now: u64) -> Result<()> {
        let proof = ack.verify(CHECKPOINT_PURPOSE, &policy.receipt_key)?;
        fresh(proof.observed_at, proof.expires_at, now)?;
        let item = self.ready(now)?;
        require(
            policy.scope.scenario == Scenario::Workflow
                && item.status.attempts == 0
                && proof.key == item.status.key
                && proof.input_digest == item.status.input_digest
                && proof.observed_at >= item.accepted_at
                && proof.decision.get("decision").is_some_and(|v| v == "wait")
                && proof.decision == decisions::expected(&item.input.payload)?,
            "no matching waiting checkpoint",
        )?;
        self.complete(policy, digest(ack)?, CompletionKind::Waiting);
        Ok(())
    }

    fn resolve(&mut self, policy: &Policy, receipt: &Signed<Settlement>, now: u64) -> Result<()> {
        let proof = receipt.verify(RECEIPT_PURPOSE, &policy.receipt_key)?;
        fresh(proof.observed_at, proof.expires_at, now)?;
        let status = &mut self.pending()?.status;
        require(
            status.phase == Phase::Uncertain
                && status.ticket.as_ref() == Some(&proof.ticket)
                && proof.observed_at >= proof.ticket.issued_at,
            "receipt does not match outstanding dispatch",
        )?;
        match proof.outcome {
            Outcome::Applied => self.complete(policy, digest(receipt)?, CompletionKind::Applied),
            Outcome::AbsentAndDrained => {
                // Stable jitter per key and attempt avoids synchronizing lanes.
                let delay = 1_u64 << (status.attempts - 1);
                let jitter = status.key.bytes().fold(0_u64, |n, b| n + u64::from(b)) % (delay + 1);
                status.ready_at = now + delay + jitter;
                status.ticket = None;
                status.phase = if status.attempts >= policy.max_attempts
                    || status.ready_at >= status.expires_at
                {
                    status.dead_at = Some(now);
                    Phase::Dead
                } else {
                    Phase::Ready
                };
            }
        }
        Ok(())
    }

    fn recover(&mut self, policy: &Policy, order: &Signed<Recovery>, now: u64) -> Result<()> {
        let proof = order.verify(RECOVERY_PURPOSE, &policy.recovery_key)?;
        fresh(proof.observed_at, proof.expires_at, now)?;
        let status = &mut self.pending()?.status;
        require(
            status.phase == Phase::Dead
                && status.key == proof.key
                && status.input_digest == proof.input_digest
                && status.attempts == proof.attempts
                && status.dead_at.is_some_and(|t| t <= proof.observed_at),
            "recovery requires a matching dead letter",
        )?;
        match proof.resolution {
            Resolution::Retire => self.complete(policy, digest(order)?, CompletionKind::Retired),
            Resolution::Replay => {
                // One extra operator-approved attempt. Never reset the attempt
                // number or hand out a ticket after the original deadline.
                require(
                    status.attempts == policy.max_attempts
                        && now < status.expires_at
                        && status.ready_at < status.expires_at,
                    "dead letter cannot be replayed",
                )?;
                status.phase = Phase::Ready;
                status.dead_at = None;
            }
        }
        Ok(())
    }

    fn complete(&mut self, policy: &Policy, evidence_digest: String, kind: CompletionKind) {
        if let Some(item) = self.pending.take() {
            self.cursor += 1;
            self.receipts.push(Completion {
                sequence: self.cursor,
                key: item.status.key,
                evidence_digest,
                kind,
            });
            if self.receipts.len() > usize::from(policy.receipt_limit) {
                self.receipts.remove(0);
            }
        }
    }
}

impl Pending {
    fn dispatch(&mut self, key: &str, decision: &Data, now: u64) -> Result<()> {
        require(self.status.key == key, "stale occurrence key")?;
        let expected = decisions::expected(&self.input.payload)?;
        require(*decision == expected, "mismatched occurrence result")?;
        require(
            !matches!(
                decision.get("decision").map(String::as_str),
                Some("hold" | "manual" | "wait")
            ),
            "advisory requires a hold or operator review",
        )?;
        self.status.attempts += 1;
        self.status.phase = Phase::Uncertain;
        self.status.ticket = Some(Ticket {
            key: key.to_owned(),
            input_digest: self.status.input_digest.clone(),
            decision_digest: digest(decision)?,
            attempt: self.status.attempts,
            issued_at: now,
            expires_at: self.status.expires_at,
        });
        Ok(())
    }
}
