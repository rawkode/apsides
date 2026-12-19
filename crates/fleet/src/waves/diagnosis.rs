//! A redacted, point-in-time explanation of the witnessed ledger. This
//! view carries no signatures, approval objects or reusable writer tickets.
use super::{Book, Head, Policy, Progress, Result, Review, Stage, digest};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Diagnosis {
    pub head: Head,
    pub as_of: i64,
    pub checkpoint_expires_at: i64,
    pub revision: Option<u64>,
    pub review_expires_at: Option<i64>,
    pub plan_digest: Option<String>,
    pub targets: BTreeMap<String, TargetHistory>,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Lifecycle {
    Unallocated,
    Reserved,
    Interrupted,
    Recovered,
    AwaitingReadback,
    Committed,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Observation {
    Missing,
    Unhealthy,
    Expired,
    Mismatched,
    Matched,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetHistory {
    pub stage: Stage,
    pub lifecycle: Lifecycle,
    pub health: Observation,
    pub health_age_seconds: Option<i64>,
    pub health_expires_at: Option<i64>,
    pub approval_expires_at: Option<i64>,
    pub preview_expires_at: Option<i64>,
    pub pending_age_seconds: Option<i64>,
    pub interrupted_phase: Option<deploy::Phase>,
    pub reviewed_generation: String,
    pub recorded_generation: Option<String>,
    pub reviewed_input: String,
    pub reviewed_candidate: String,
    pub reviewed_enrollment: String,
    pub reviewed_target: String,
    pub observation_differences: Vec<&'static str>,
    pub unverified_predecessors: Vec<String>,
    pub hold: Option<String>,
}

impl Progress {
    const fn lifecycle(&self) -> Lifecycle {
        if self.interrupted.is_some() {
            Lifecycle::Interrupted
        } else if self.recovered.is_some() {
            Lifecycle::Recovered
        } else if self.pending.is_some() {
            Lifecycle::Reserved
        } else if self.retained.is_some() {
            Lifecycle::AwaitingReadback
        } else if self.committed.is_some() {
            Lifecycle::Committed
        } else {
            Lifecycle::Unallocated
        }
    }

    fn health_limit(&self, policy: &Policy) -> Option<i64> {
        self.health.as_ref().map(|h| {
            h.expires_at
                .min(h.tls_valid_until)
                .min(h.observed_at.saturating_add(policy.health_ttl_seconds))
        })
    }
}

impl Book {
    fn target_history(
        &self,
        id: &str,
        policy: &Policy,
        review: &Review,
        now: i64,
    ) -> Result<TargetHistory> {
        let target = review.resolution.checked_target(id)?;
        let progress = self
            .progress
            .get(id)
            .ok_or(super::Error::Invalid("missing delivery progress"))?;
        let release = review
            .releases
            .get(id)
            .ok_or(super::Error::Invalid("missing reviewed release"))?;
        let health = progress.health.as_ref();
        let limit = progress.health_limit(policy);
        let observation = match health {
            None => Observation::Missing,
            Some(h) if !h.healthy => Observation::Unhealthy,
            Some(_) if limit.is_some_and(|end| now >= end) => Observation::Expired,
            Some(_) if self.verified(policy, id, now).is_ok() => Observation::Matched,
            Some(_) => Observation::Mismatched,
        };
        let lifecycle = progress.lifecycle();
        // Reuse the live gates. A matched health record can still have
        // unverified dependencies. Never treat an absent hold as approval.
        let hold = match (&progress.pending, lifecycle) {
            (Some(pending), _) => self.authorized(policy, pending, now).err(),
            (None, Lifecycle::Committed) => self.verified(policy, id, now).err(),
            (None, Lifecycle::Interrupted) => Some(super::Error::Invalid(
                "interrupted transition needs independent recovery",
            )),
            _ => self.gate(policy, id, now).err().or_else(|| {
                (lifecycle == Lifecycle::Unallocated && !self.available(policy))
                    .then_some(super::Error::Invalid("delivery parallelism limit reached"))
            }),
        };
        let recorded = progress
            .committed
            .as_ref()
            .or(progress.retained.as_ref())
            .or(progress.recovered.as_ref());
        Ok(TargetHistory {
            stage: target.stage,
            lifecycle,
            health: observation,
            health_age_seconds: health.map(|h| now.saturating_sub(h.observed_at)),
            health_expires_at: limit,
            approval_expires_at: progress.approval.as_ref().map(|a| a.expires_at),
            preview_expires_at: target.preview.as_ref().map(|p| p.expires_at),
            pending_age_seconds: progress
                .pending
                .as_ref()
                .map(|p| now.saturating_sub(p.issued_at)),
            interrupted_phase: progress.interrupted.as_ref().map(|p| p.point.phase),
            reviewed_generation: release.generation.clone(),
            recorded_generation: recorded.map(|r| r.generation.clone()),
            reviewed_input: target.input_digest.clone(),
            reviewed_candidate: target.candidate_digest.clone(),
            reviewed_enrollment: target.enrollment_digest.clone(),
            reviewed_target: digest(target)?,
            // Failed observations can contain arbitrary strings. Emit only field names.
            observation_differences: health
                .into_iter()
                .flat_map(|h| {
                    [
                        ("input", h.observed_input != target.input_digest),
                        ("candidate", h.observed_candidate != target.candidate_digest),
                        ("generation", h.observed_generation != release.generation),
                        (
                            "profile",
                            h.observed_profile != target.input.profile.profile_digest,
                        ),
                        ("route", h.hostname != target.route.hostname),
                        (
                            "service",
                            recorded.is_none_or(|r| h.service_uid != r.service_uid),
                        ),
                    ]
                })
                .filter_map(|(name, changed)| changed.then_some(name))
                .collect(),
            unverified_predecessors: target
                .requires
                .iter()
                .filter(|peer| self.verified(policy, peer, now).is_err())
                .cloned()
                .collect(),
            hold: hold.map(|err| err.to_string()),
        })
    }

    pub(super) fn diagnosis(
        &self,
        head: Head,
        policy: &Policy,
        as_of: i64,
        checkpoint_expires_at: i64,
    ) -> Result<Diagnosis> {
        let review = self.review.as_ref().map(|r| &r.payload);
        let mut targets = BTreeMap::new();
        if let Some(review) = review {
            for id in review.resolution.targets.keys() {
                targets.insert(id.clone(), self.target_history(id, policy, review, as_of)?);
            }
        }
        Ok(Diagnosis {
            head,
            as_of,
            checkpoint_expires_at,
            revision: review.map(|r| r.revision),
            review_expires_at: review.map(|r| r.expires_at),
            plan_digest: review.map(|r| digest(&r.resolution)).transpose()?,
            targets,
        })
    }
}
