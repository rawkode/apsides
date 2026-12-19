//! Moving execution to a fresh CI run requires a witnessed stop, a new
//! review, and two signatures over the exact native transition read-back.
//! No journal operation can unlock a missing or blocked native transition.
use super::{
    Book, Error, Policy, Result, Review, Signed, Subject, Ticket, digest, label, require, sha256,
    timely,
};
use deploy::RecoveryPoint;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const INTERRUPT: &str = "apsides.dev/interrupt-activation/v1";
pub const OBSERVE_RECOVERY: &str = "apsides.dev/observe-interrupted-transition/v1";
pub const RECOVERY: &str = "apsides.dev/authorize-transition-recovery/v1";

/// The independently protected recovery authority has disabled the old
/// executor, fenced issuance and confirmed the absence of in-flight work.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Interruption {
    pub ticket: Ticket,
    pub stopped: bool,
    pub access_revoked: bool,
    pub in_flight: u64,
    pub observed_at: i64,
    pub evidence_digest: String,
    pub point: RecoveryPoint,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    Continue,
    Resize,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Recovery {
    pub subject: Subject,
    pub interruption_digest: String,
    pub predecessor_digest: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval_digest: Option<String>,
    pub point: RecoveryPoint,
    pub action: Action,
    pub executor: String,
    pub observed_at: i64,
    pub expires_at: i64,
}

fn validate_point(ticket: &Ticket, point: &RecoveryPoint) -> Result<()> {
    let release = &ticket.subject.release;
    require(
        point.resumable()
            && point.registry_uid == release.registry_uid
            && point.transition == release.transition
            && point.generation == release.generation
            && point.upgrade == release.expected_generation.is_some()
            && point.logical_executor == ticket.logical_executor()
            && (1..=256).contains(&point.resource_version.len())
            && point.resource_version != "0"
            && point.resource_version.bytes().all(|b| b.is_ascii_graphic())
            && sha256(&point.stored_digest),
        "need exact unfinished transition and original executor binding",
    )
}

impl Book {
    pub(super) fn interrupt(
        &mut self,
        policy: &Policy,
        signed: &Signed<Interruption>,
        now: i64,
    ) -> Result<()> {
        let stop = signed.verify(INTERRUPT, &policy.recovery_key)?;
        let ticket = &stop.ticket;
        let target = &ticket.subject.target;
        // A lapsed reservation may be stopped. It cannot be used to write.
        let latest = &self
            .review
            .as_ref()
            .ok_or(Error::Invalid("missing review"))?
            .payload;
        validate_point(ticket, &stop.point)?;
        require(
            latest.subject(target)? == ticket.subject
                && stop.stopped
                && stop.access_revoked
                && stop.in_flight == 0
                && stop.observed_at >= ticket.issued_at
                && timely(stop.observed_at, now, 60)
                && sha256(&stop.evidence_digest),
            "missing independent revocation and writer drain",
        )?;
        let status = self.status_mut(target)?;
        require(
            status.pending.as_ref() == Some(ticket) && status.interrupted.is_none(),
            "only the current pending run can be stopped",
        )?;
        status.pending = None;
        status.approval = None;
        status.retired_executors.insert(ticket.executor.clone());
        status.interrupted = Some(stop.clone());
        Ok(())
    }

    pub(super) fn check_interruptions(&self, review: &Review) -> Result<()> {
        let mut required = BTreeMap::new();
        for (id, state) in &self.progress {
            require(
                state.pending.as_ref().is_none_or(|t| t.recovery.is_none()),
                "finish or stop a live recovery before superseding the review",
            )?;
            let Some(stop) = &state.interrupted else {
                continue;
            };
            let old = &self
                .review
                .as_ref()
                .ok_or(Error::Invalid("missing review"))?
                .payload;
            require(
                review.issued_at >= stop.observed_at
                    && review.releases.get(id) == Some(&stop.ticket.subject.release)
                    && old.resolution.sources == review.resolution.sources
                    && old.resolution.checked_target(id)?
                        == review.resolution.checked_target(id)?,
                "an interrupted allocation must retain its exact source, release and target",
            )?;
            required.insert(id.clone(), digest(stop)?);
        }
        require(
            required == review.interruptions,
            "review must bind every interrupted allocation",
        )
    }

    /// Also used at every subsequent authorization boundary. A fresh
    /// observation or approval invalidates the earlier recovery decision.
    pub(super) fn recovery_deadline(&self, ticket: &Ticket, now: i64) -> Result<i64> {
        let Some(grant) = &ticket.recovery else {
            return Ok(i64::MAX);
        };
        let id = &ticket.subject.target;
        let review = self.current(now)?;
        let entry = review.resolution.checked_target(id)?;
        let status = self
            .progress
            .get(id)
            .ok_or(Error::Invalid("missing target"))?;
        require(
            grant.subject == ticket.subject
                && grant.executor == ticket.executor
                && review.subject(id)? == grant.subject
                && review.interruptions.get(id) == Some(&grant.interruption_digest)
                && grant.expires_at > now
                && grant.expires_at <= review.expires_at
                && grant.observed_at >= review.issued_at
                && grant.observed_at <= now
                && grant.expires_at <= grant.observed_at.saturating_add(300)
                && grant.predecessor_digest == self.predecessor_digest(entry)?
                && grant.approval_digest == status.approval.as_ref().map(digest).transpose()?
                && status
                    .approval
                    .as_ref()
                    .is_none_or(|a| a.issued_at <= grant.observed_at)
                && entry.requires.iter().all(|peer| {
                    self.progress
                        .get(peer)
                        .and_then(|p| p.health.as_ref())
                        .is_some_and(|h| h.observed_at <= grant.observed_at)
                }),
            "stale recovery decision, predecessor evidence or production approval",
        )?;
        Ok(grant.expires_at)
    }

    pub(super) fn resume(
        &mut self,
        policy: &Policy,
        observation: &Signed<Recovery>,
        approval: &Signed<Recovery>,
        now: i64,
        head: &str,
    ) -> Result<()> {
        let grant = approval.verify(RECOVERY, &policy.recovery_key)?;
        let id = &grant.subject.target;
        let status = self.gate(policy, id, now)?;
        let stop = status
            .interrupted
            .as_ref()
            .ok_or(Error::Invalid("missing witnessed interruption"))?;
        // Other domains can legitimately advance the shared registry RV
        // during an outage. Recheck the new RV by CAS before the first effect.
        let mut expected = stop.point.clone();
        expected
            .resource_version
            .clone_from(&grant.point.resource_version);
        validate_point(&stop.ticket, &grant.point)?;
        require(
            observation.verify(OBSERVE_RECOVERY, &policy.observer_key)? == grant
                && expected == grant.point
                && grant.interruption_digest == digest(stop)?
                && grant.subject.revision > stop.ticket.subject.revision
                && grant.observed_at >= stop.observed_at
                && timely(grant.observed_at, now, 60)
                && (grant.action != Action::Resize || grant.point.can_resize())
                && label(&grant.executor)
                && !status.retired_executors.contains(&grant.executor)
                && status.pending.is_none()
                && self.available(policy),
            "recovery requires fresh, matching independent read-back and a new run",
        )?;
        let ticket = Ticket {
            subject: grant.subject.clone(),
            executor: grant.executor.clone(),
            issued_at: now,
            nonce: digest(&(head, grant, now))?,
            recovery: Some(Box::new(grant.clone())),
        };
        self.recovery_deadline(&ticket, now)?;
        let state = self.status_mut(id)?;
        state.interrupted = None;
        state.pending = Some(ticket);
        Ok(())
    }
}
