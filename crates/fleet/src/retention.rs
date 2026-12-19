//! Rollback archives are content-addressed. Only an independent storage
//! custodian can attest retention or report a successful restore probe.
use crate::{
    Error, Result,
    catalog::{Platform, Stage},
    label, require, sha256,
    signature::{Signed, public_key},
    waves::{Policy, Review, Ticket},
};
use compiler_core::digest;
use serde::{Deserialize, Serialize};

pub const REBUILD: &str = "apsides.dev/rollback-rebuild/v1";
pub const PIN: &str = "apsides.dev/rollback-archive/v1";
pub const AVAILABILITY: &str = "apsides.dev/rollback-availability/v1";

/// Absent for source-only archives. Deployment always requires a release.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Artifact {
    pub release_digest: String,
    pub ir_digest: String,
    pub surface_digest: String,
    pub trust_policy_digest: String,
    pub provenance_digest: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Reference {
    pub manifest_digest: String,
    pub target: String,
    pub candidate_digest: String,
    pub input_digest: String,
    pub enrollment_digest: String,
    pub sources_digest: String,
    pub image: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact: Option<Artifact>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Pin {
    pub fleet_id: String,
    pub archive: Reference,
    pub archived_at: i64,
    pub retained_until: i64,
    /// Evidence of independent storage of the workload image and external
    /// dependencies, including configuration outside the release bundle.
    pub image_receipt_digest: String,
    pub dependency_receipt_digest: String,
}

/// After enrollment or signing trust rotates, preserve the historical
/// allocation and require a separately reviewed rebuild of its exact source
/// vector and image.
///
/// Neither this approval nor custody authorizes deployment.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Rebuild {
    pub ticket_digest: String,
    pub previous_digest: String,
    pub replacement: Signed<Pin>,
}

/// Fresh re-read of both sides of an upgrade, bound to a single CI ticket.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Availability {
    pub ticket_digest: String,
    pub observed_at: i64,
    pub expires_at: i64,
    pub readback_digest: String,
    pub current: Signed<Pin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<Signed<Pin>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rebuild: Option<Signed<Rebuild>>,
}

impl Policy {
    pub(crate) fn independent_custody<'a>(
        &self,
        keys: impl Iterator<Item = &'a str>,
    ) -> Result<()> {
        let retention = public_key(&self.retention_key)?;
        for publisher in keys {
            require(
                retention != public_key(publisher)?,
                "cluster publishers cannot attest rollback custody",
            )?;
        }
        Ok(())
    }

    /// Require independent storage custody across the complete current fleet.
    ///
    /// # Errors
    /// Rejects a different application or inventory and reused signing keys.
    pub fn check_custody(&self, platform: &Platform) -> Result<()> {
        self.validate()?;
        require(
            self.repository == platform.repository
                && self.application == platform.application
                && self.targets == platform.targets,
            "rollback fleet policy differs from enrollment",
        )?;
        self.independent_custody(platform.clusters.values().map(|c| c.publisher_key.as_str()))
    }
}

impl Reference {
    fn valid(&self) -> bool {
        label(&self.target)
            && [
                &self.manifest_digest,
                &self.candidate_digest,
                &self.input_digest,
                &self.enrollment_digest,
                &self.sources_digest,
            ]
            .into_iter()
            .all(|d| sha256(d))
            && self
                .image
                .split_once('@')
                .is_some_and(|(repo, d)| !repo.is_empty() && sha256(d))
            && self.artifact.as_ref().is_none_or(|a| {
                [
                    &a.release_digest,
                    &a.ir_digest,
                    &a.surface_digest,
                    &a.trust_policy_digest,
                    &a.provenance_digest,
                ]
                .into_iter()
                .all(|d| sha256(d))
            })
    }

    fn artifact(&self) -> Result<&Artifact> {
        self.artifact.as_ref().ok_or(Error::Invalid(
            "deployment requires a retained signed release",
        ))
    }
}

impl Signed<Pin> {
    /// Authenticate the custody window using a separately administered policy.
    ///
    /// # Errors
    /// Rejects another fleet or target, missing evidence or an expired archive.
    pub fn archive(&self, policy: &Policy, target: &str, now: i64) -> Result<&Reference> {
        policy.validate()?;
        let p = self.verify(PIN, &policy.retention_key)?;
        require(
            p.fleet_id == policy.fleet_id
                && policy.targets.contains_key(target)
                && p.archive.target == target
                && p.archive.valid()
                && p.archived_at > 0
                && p.archived_at <= now
                && now < p.retained_until
                && sha256(&p.image_receipt_digest)
                && sha256(&p.dependency_receipt_digest),
            "invalid or expired rollback archive",
        )?;
        Ok(&p.archive)
    }

    fn retained(&self, policy: &Policy, review: &Review, id: &str, at: i64) -> Result<&Reference> {
        let archive = self.archive(policy, id, at)?;
        require(
            self.payload.retained_until >= review.retain_until,
            "rollback retention is shorter than the reviewed window",
        )?;
        archive.artifact()?;
        Ok(archive)
    }
}

impl Signed<Availability> {
    /// Bind the separately executed preflight to the whole signed sample.
    ///
    /// # Errors
    /// Rejects a changed report even if the next sample is independently valid.
    pub fn require_preflight(&self, expected: &str) -> Result<()> {
        require(
            digest(self)? == expected,
            "rollback availability differs from preflight",
        )
    }

    /// Check before credential exchange and again at each live boundary.
    ///
    /// # Errors
    /// Rejects stale evidence, incomplete custody, or another reviewed input.
    pub fn check(
        &self,
        policy: &Policy,
        review: &Review,
        ticket: &Ticket,
        now: i64,
    ) -> Result<&Availability> {
        let status = self.verify(AVAILABILITY, &policy.retention_key)?;
        let id = &ticket.subject.target;
        let release = &ticket.subject.release;
        policy.independent_custody(
            review
                .resolution
                .targets
                .values()
                .map(|t| t.input.profile.publisher_key.as_str()),
        )?;
        let input = review.resolution.checked_target(id)?;
        let at = status.observed_at;
        require(
            review.fleet_id == policy.fleet_id
                && ticket.subject == review.subject(id)?
                && status.ticket_digest == digest(ticket)?
                && at >= ticket.issued_at
                && at >= review.issued_at
                && at <= now
                && now < status.expires_at
                && status.expires_at <= at.saturating_add(300)
                && status.expires_at <= review.expires_at
                && status.expires_at <= review.retain_until
                && sha256(&status.readback_digest),
            "stale or mismatched rollback availability",
        )?;
        let current = status.current.retained(policy, review, id, at)?;
        let artifact = current.artifact()?;
        require(
            current.candidate_digest == ticket.subject.candidate_digest
                && current.input_digest == ticket.subject.input_digest
                && current.enrollment_digest == input.enrollment_digest
                && current.sources_digest == digest(&review.resolution.sources)?
                && current.image == input.input.image
                && artifact.release_digest == release.release_digest
                && artifact.ir_digest == release.ir_digest
                && artifact.surface_digest == release.surface_digest
                && artifact.trust_policy_digest == release.trust_policy_digest
                && status.previous.is_some() == release.expected_generation.is_some(),
            "retention differs from the approved release or rollback baseline",
        )?;
        if let Some(previous) = &status.previous {
            let prior = previous.retained(policy, review, id, at)?;
            let rollback = if let Some(rebuild) = &status.rebuild {
                let key = if input.stage == Stage::Production {
                    &policy.production_key
                } else {
                    &policy.review_key
                };
                let approval = rebuild.verify(REBUILD, key)?;
                let replacement = approval.replacement.retained(policy, review, id, at)?;
                require(
                    approval.ticket_digest == status.ticket_digest
                        && approval.previous_digest == digest(previous)?
                        && replacement.candidate_digest == prior.candidate_digest
                        && replacement.sources_digest == prior.sources_digest
                        && replacement.image == prior.image,
                    "rollback rebuild differs from predecessor or ticket",
                )?;
                replacement
            } else {
                prior
            };
            require(
                rollback.enrollment_digest == current.enrollment_digest
                    && rollback.artifact()?.trust_policy_digest == artifact.trust_policy_digest,
                "predecessor requires a verified rebuild under current enrollment and trust",
            )?;
        } else {
            require(
                status.rebuild.is_none(),
                "rollback rebuild without a predecessor",
            )?;
        }
        Ok(status)
    }
}

impl Availability {
    /// Match the actual protected allocation before reservation or recovery.
    ///
    /// # Errors
    /// Rejects a missing, replaced or unretained physical predecessor.
    pub fn check_baseline(
        &self,
        ticket: &Ticket,
        allocation: Option<&deploy::GenerationAllocation>,
    ) -> Result<()> {
        let release = &ticket.subject.release;
        match (&release.expected_generation, &self.previous, allocation) {
            (None, None, None) => Ok(()),
            (Some(id), Some(pin), Some(baseline)) => {
                let prior = pin.payload.archive.artifact()?;
                require(
                    baseline.registry_uid == release.registry_uid
                        && &baseline.generation_id == id
                        && baseline.artifact_digest == prior.release_digest
                        && baseline.ir_digest == prior.ir_digest,
                    "archived predecessor differs from the protected registry",
                )
            }
            _ => Err(Error::Invalid("incomplete protected rollback baseline")),
        }
    }
}
