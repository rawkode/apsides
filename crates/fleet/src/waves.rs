//! Same-candidate promotion and recovery for an authenticated release graph.
//!
//! Review, production, read-back, rollback custody, recovery and checkpointing
//! have independent trust roots. A controller commit does not establish health.
mod admission;
mod diagnosis;
mod recovery;
mod storage;

use crate::{
    Error, Result,
    catalog::{Enrollment, Resolution, Resolved, Stage},
    label, require, sha256,
    signature::{Signed, public_key},
    uid,
};
use compiler_core::digest;
pub use diagnosis::{Destination, Diagnosis, Lifecycle, Observation, TargetHistory};
pub use recovery::{Action, INTERRUPT, Interruption, OBSERVE_RECOVERY, RECOVERY, Recovery};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};
pub use storage::{Authorization, Journal, Proposal};

pub const REVIEW: &str = "apsides.dev/delivery-review/v1";
pub const PRODUCTION: &str = "apsides.dev/production-approval/v1";
pub const HEALTH: &str = "apsides.dev/target-health/v1";
pub const RECEIPT: &str = "apsides.dev/activation-receipt/v1";
pub const REVALIDATION: &str = "apsides.dev/generation-revalidation/v1";
pub const DRAIN: &str = "apsides.dev/delivery-drain/v1";
pub const CHECKPOINT: &str = "apsides.dev/delivery-checkpoint/v1";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Policy {
    pub fleet_id: String,
    pub repository: String,
    pub application: String,
    /// Independent copy of the protected target enrollment. Reviewers cannot
    /// move a target to another stage or disable an edge by relabeling it.
    pub targets: BTreeMap<String, Enrollment>,
    pub review_key: String,
    pub production_key: String,
    pub observer_key: String,
    pub recovery_key: String,
    pub retention_key: String,
    pub checkpoint_key: String,
    pub checkpoint_path: PathBuf,
    pub max_parallel: u32,
    pub health_ttl_seconds: i64,
    pub rollback_window_seconds: i64,
}

impl Policy {
    pub(crate) fn validate(&self) -> Result<()> {
        let mut unique = BTreeSet::new();
        for key in [
            &self.review_key,
            &self.production_key,
            &self.observer_key,
            &self.recovery_key,
            &self.retention_key,
            &self.checkpoint_key,
        ] {
            require(
                unique.insert(public_key(key)?),
                "delivery authorities must be independent",
            )?;
        }
        require(
            label(&self.fleet_id)
                && label(&self.application)
                && self
                    .repository
                    .split_once('/')
                    .is_some_and(|(o, n)| label(o) && !n.is_empty() && !n.contains('/'))
                && self.checkpoint_path.is_absolute()
                && (1..=32).contains(&self.max_parallel)
                && (1..=300).contains(&self.health_ttl_seconds)
                && (3600..=31_536_000).contains(&self.rollback_window_seconds),
            "invalid delivery policy",
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Release {
    pub release_digest: String,
    pub ir_digest: String,
    pub surface_digest: String,
    pub policy_digest: String,
    pub trust_policy_digest: String,
    pub registry_uid: String,
    pub sequence: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_generation: Option<String>,
    pub generation: String,
    pub transition: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Review {
    pub fleet_id: String,
    pub revision: u64,
    pub issued_at: i64,
    pub expires_at: i64,
    pub retain_until: i64,
    pub resolution: Resolution,
    pub releases: BTreeMap<String, Release>,
    /// Deliberate opt-in per unchanged target, bound to its original receipt.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub retained_receipts: BTreeMap<String, String>,
    /// A new review must explicitly acknowledge every stopped allocation.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub interruptions: BTreeMap<String, String>,
}

/// Commitments include target membership, every source, approval generation,
/// cluster identity, exact IR, permission surface and release manifest.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Subject {
    pub revision: u64,
    pub review_digest: String,
    pub target: String,
    pub candidate_digest: String,
    pub input_digest: String,
    pub release: Release,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Approval {
    pub subject: Subject,
    /// Canonical digest of the required predecessor IDs and exact health records.
    pub predecessor_digest: String,
    pub issued_at: i64,
    pub expires_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Ticket {
    pub subject: Subject,
    /// Frozen source vector and target, even across later review revisions.
    pub target_digest: String,
    pub executor: String,
    pub issued_at: i64,
    pub nonce: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery: Option<Box<Recovery>>,
}

impl Ticket {
    /// The immutable transition identity stays fixed across runs. The
    /// external OIDC exchange always authenticates the current executor.
    #[must_use]
    pub fn logical_executor(&self) -> &str {
        self.recovery
            .as_ref()
            .map_or(&self.executor, |r| &r.point.logical_executor)
    }
}

/// Independent read-back required. Neither a lost response nor a success
/// exit code substitutes for observing the actual registry and artifact.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Receipt {
    pub ticket: Ticket,
    pub observed_at: i64,
    pub generation: String,
    pub artifact_digest: String,
    pub registry_revision: String,
    /// UID read from the applied workload inventory by the independent observer.
    /// A DNS name and a TLS certificate alone do not identify the Service.
    pub service_uid: String,
    pub evidence_digest: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Revalidation {
    /// Exact placement under the new review, including the unchanged release.
    pub subject: Subject,
    pub prior_receipt_digest: String,
    pub predecessor_digest: String,
    pub observed_at: i64,
    pub generation: String,
    pub artifact_digest: String,
    pub registry_revision: String,
    pub service_uid: String,
    pub evidence_digest: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Health {
    pub subject: Subject,
    pub sequence: u64,
    pub observed_at: i64,
    pub expires_at: i64,
    pub hostname: String,
    pub service_uid: String,
    pub tls_valid_until: i64,
    pub observed_candidate: String,
    pub observed_input: String,
    pub observed_generation: String,
    pub observed_profile: String,
    pub healthy: bool,
    pub evidence_digest: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Drain {
    pub ticket: Ticket,
    pub observed_at: i64,
    pub stopped: bool,
    pub no_pending_writes: bool,
    /// Read from the independently drained, UID-pinned registry.
    pub observed_next_sequence: u64,
    pub evidence_digest: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Head {
    pub fleet_id: String,
    pub sequence: u64,
    pub checksum: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Checkpoint {
    pub head: Head,
    pub issued_at: i64,
    pub expires_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "command", rename_all = "kebab-case")]
pub enum Command {
    Status,
    Review {
        review: Box<Signed<Review>>,
    },
    Preview {
        target: String,
    },
    Approve {
        approval: Box<Signed<Approval>>,
    },
    Start {
        target: String,
        executor: String,
        revision: u64,
    },
    Interrupt {
        interruption: Box<Signed<Interruption>>,
    },
    Resume {
        observation: Box<Signed<Recovery>>,
        approval: Box<Signed<Recovery>>,
    },
    Complete {
        receipt: Box<Signed<Receipt>>,
    },
    Revalidate {
        revalidation: Box<Signed<Revalidation>>,
    },
    Observe {
        health: Box<Signed<Health>>,
    },
    Reconcile {
        receipt: Box<Signed<Receipt>>,
        drain: Box<Signed<Drain>>,
    },
    Abandon {
        drain: Box<Signed<Drain>>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Progress {
    /// Only signed drain evidence may correct a speculative review's allocation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drained_sequence: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovered: Option<Receipt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending: Option<Ticket>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interrupted: Option<Interruption>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub retired_executors: BTreeSet<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub committed: Option<Receipt>,
    /// A physical activation awaiting independent read-back. No write ticket
    /// is issued for an unchanged release or inferred from an old receipt.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retained: Option<Receipt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revalidation: Option<Revalidation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub health: Option<Health>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval: Option<Approval>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Reply {
    pub head: Head,
    pub anchored: bool,
    pub revision: u64,
    pub progress: BTreeMap<String, Progress>,
    pub eligible: Vec<String>,
    /// Read-only confirmations eligible at this witnessed head.
    pub revalidatable: Vec<String>,
    /// Targets with fresh, matching evidence at this witnessed head.
    pub verified: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requested_subject: Option<Subject>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Book {
    clock: i64,
    review: Option<Signed<Review>>,
    progress: BTreeMap<String, Progress>,
}

const fn timely(observed: i64, now: i64, ttl: i64) -> bool {
    observed > 0 && observed <= now && now.saturating_sub(observed) < ttl
}

impl Review {
    /// Construct the exact payload for an external approval service.
    ///
    /// # Errors
    /// Fails on missing targets or inconsistent reviewed inputs.
    pub fn subject(&self, target: &str) -> Result<Subject> {
        let entry = self.resolution.checked_target(target)?;
        let release = self
            .releases
            .get(target)
            .ok_or(Error::Invalid("missing target release"))?;
        Ok(Subject {
            revision: self.revision,
            review_digest: digest(self)?,
            target: target.into(),
            candidate_digest: entry.candidate_digest.clone(),
            input_digest: entry.input_digest.clone(),
            release: release.clone(),
        })
    }

    fn target_digest(&self, id: &str) -> Result<String> {
        Ok(digest(&(
            "apsides.dev/activation-inputs/v1",
            &self.resolution.sources,
            self.resolution.checked_target(id)?,
        ))?)
    }

    fn verify_graph(&self, policy: &Policy) -> Result<()> {
        let graph = &self.resolution;
        require(
            self.fleet_id == policy.fleet_id
                && self.revision > 0
                && graph
                    .sources
                    .get("application")
                    .is_some_and(|s| s.repository == policy.repository)
                && sha256(&graph.catalog_digest)
                && sha256(&graph.platform_digest)
                && sha256(&graph.candidate_digest)
                && (1..=1024).contains(&graph.targets.len())
                && graph.targets.keys().eq(self.releases.keys())
                && graph.targets.keys().eq(policy.targets.keys()),
            "review differs from protected fleet",
        )?;
        policy.independent_custody(
            graph
                .targets
                .values()
                .map(|t| t.input.profile.publisher_key.as_str()),
        )?;
        let mut stages = BTreeSet::new();
        let mut domains = BTreeSet::new();
        for (id, release) in &self.releases {
            let entry = graph.checked_target(id)?;
            let pin = policy
                .targets
                .get(id)
                .ok_or(Error::Invalid("unenrolled delivery target"))?;
            let t = &entry.input;
            require(
                entry.stage == pin.stage
                    && t.cluster_binding == pin.cluster_binding
                    && t.domain == pin.domain
                    && t.namespace == pin.namespace
                    && t.profile.namespace_uid == pin.namespace_uid
                    && t.profile.projection_uid == pin.projection_uid
                    && t.policy_ref == pin.policy_ref
                    && t.hostname.split('.').next() == Some(pin.dns_label.as_str())
                    && entry.preview == pin.preview
                    && t.profile.valid_until == pin.preview.as_ref().map(|p| p.expires_at),
                "stage or target changed from protected enrollment",
            )?;
            if entry.stage != Stage::Preview {
                stages.insert(entry.stage);
            }
            let predecessors = graph
                .targets
                .iter()
                .filter(|(_, r)| Some(r.stage) == entry.stage.predecessor())
                .map(|(k, _)| k);
            require(
                entry.requires.iter().eq(predecessors)
                    && entry.input.application == policy.application
                    && domains.insert((&entry.input.cluster_binding, &entry.input.domain))
                    && entry.input.profile.namespace == entry.input.namespace
                    && entry.input.profile.domain == entry.input.domain
                    && entry.input.profile.cluster_binding == entry.input.cluster_binding,
                "reviewed graph skips a required target or overlaps domains",
            )?;
            release.validate()?;
        }
        require(
            stages.is_empty() || stages.len() == 4,
            "incomplete promotion path",
        )
    }
}

impl Release {
    fn validate(&self) -> Result<()> {
        let names = deploy::allocation_names(&self.registry_uid, self.sequence)
            .map_err(|_| Error::Invalid("invalid generation reservation"))?;
        require(
            [
                &self.release_digest,
                &self.ir_digest,
                &self.surface_digest,
                &self.policy_digest,
                &self.trust_policy_digest,
            ]
            .iter()
            .all(|v| sha256(v))
                && self.generation == names.generation_id
                && self.transition == names.transition_id
                && self
                    .expected_generation
                    .as_ref()
                    .is_none_or(|g| label(g) && g != &self.generation),
            "invalid release, policy, surface or generation identity",
        )
    }
}
