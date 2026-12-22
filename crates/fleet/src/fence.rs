//! Profile-wide reservations and freeze/drain journal.
//!
//! All mutations require a signed compare-and-swap against an independently
//! witnessed head. The admission read is not an atomic API write. Every writer
//! must also be fenced and drained before publication. See FENCE.md.

mod journal;
mod store;

pub use store::Witness;

use crate::{
    Error, Result,
    catalog::Binding,
    label,
    profile::{Cluster, Snapshot},
    projection::Projection,
    require,
    signature::{Signed, public_key},
    uid,
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

pub const COMMAND_PURPOSE: &str = "apsides.dev/profile-command/v1";
pub const CHECKPOINT_PURPOSE: &str = "apsides.dev/profile-checkpoint/v1";
pub const RETIREMENT_PURPOSE: &str = "apsides.dev/profile-retirement/v1";
pub const RECONCILIATION_PURPOSE: &str = "apsides.dev/profile-reconciliation/v1";

/// Protected initial pins. The current profile revision advances in the journal.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Policy {
    pub instance: String,
    pub cluster_binding: String,
    pub cluster: Cluster,
    pub max_targets: u16,
    pub checkpoint_path: PathBuf,
    pub checkpoint_key: String,
    pub membership_key: String,
    pub observer_key: String,
    pub review_key: String,
    pub activation_key: String,
    pub writer_key: String,
    pub publisher_key: String,
    pub drain_key: String,
    pub recovery_key: String,
}

impl Policy {
    fn validate(&self, path: &Path) -> Result<()> {
        require(
            self.checkpoint_path != path
                && self.checkpoint_path != path.with_added_extension("clock"),
            "checkpoint must be independent",
        )?;
        self.validate_pins()
    }

    fn validate_pins(&self) -> Result<()> {
        self.cluster.validate()?;
        require(
            uid(&self.instance)
                && label(&self.cluster_binding)
                && (1..=128).contains(&self.max_targets)
                && self.checkpoint_path.is_absolute(),
            "invalid profile journal policy",
        )?;
        let mut distinct = BTreeSet::new();
        for key in [
            &self.checkpoint_key,
            &self.membership_key,
            &self.observer_key,
            &self.review_key,
            &self.activation_key,
            &self.writer_key,
            &self.publisher_key,
            &self.drain_key,
            &self.recovery_key,
            &self.cluster.publisher_key,
        ] {
            require(
                distinct.insert(public_key(key)?),
                "profile roles must have independent keys",
            )?;
        }
        Ok(())
    }

    fn authority(&self, op: &Operation) -> &str {
        match op {
            Operation::Enroll { .. } | Operation::Retire { .. } => &self.membership_key,
            Operation::Refresh { .. }
            | Operation::Suspend
            | Operation::Project { .. }
            | Operation::Replace { .. } => &self.observer_key,
            Operation::Approve { .. } => &self.review_key,
            Operation::Reserve {
                kind: Kind::Activation,
                ..
            } => &self.activation_key,
            Operation::Reserve {
                kind: Kind::Write, ..
            } => &self.writer_key,
            Operation::Finish { .. } | Operation::Drain { .. } | Operation::Quiesce { .. } => {
                &self.drain_key
            }
            Operation::Freeze { .. } | Operation::Publish { .. } => &self.publisher_key,
            Operation::Pause { .. } | Operation::Resume { .. } => &self.recovery_key,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Head {
    pub policy_digest: String,
    pub sequence: u64,
    pub digest: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Checkpoint {
    pub head: Head,
    pub issued_at: i64,
    pub expires_at: i64,
}

/// Independent recovery authority attests a committed request missed the
/// ordinary witness window. This can recover only the replayed exact successor.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Reconciliation {
    pub candidate: Head,
    pub accepted_at: i64,
    pub evidence_digest: String,
    pub issued_at: i64,
    pub expires_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Request {
    pub expected: Head,
    pub issued_at: i64,
    pub expires_at: i64,
    pub operation: Operation,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "command", rename_all = "kebab-case")]
pub enum Command {
    Status,
    Apply { request: Box<Signed<Request>> },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(
    deny_unknown_fields,
    tag = "action",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum Operation {
    Enroll {
        target: String,
        member: Member,
    },
    Retire {
        target: String,
        close_digest: String,
        certificate: Signed<Retirement>,
    },
    Refresh {
        snapshot: Signed<Snapshot>,
    },
    Suspend,
    Project {
        target: String,
        namespace_uid: String,
        object_uid: String,
        projection: Box<Signed<Projection>>,
    },
    Replace {
        target: String,
        lifecycle: u64,
    },
    Approve {
        target: String,
        plan: Plan,
    },
    Reserve {
        target: String,
        kind: Kind,
        plan: Plan,
        operation_digest: String,
    },
    Quiesce {
        target: String,
        permit_id: String,
        proof: Drain,
    },
    Finish {
        target: String,
        permit_id: String,
        applied: bool,
        proof: Drain,
    },
    Freeze {
        publication: Publication,
    },
    Drain {
        target: String,
        publication_id: String,
        proof: Drain,
    },
    Publish {
        publication_id: String,
        snapshot: Signed<Snapshot>,
    },
    Pause {
        incident: String,
    },
    Resume {
        incident: String,
        evidence_digest: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Member {
    pub lifecycle: u64,
    pub namespace: String,
    pub namespace_uid: String,
    pub projection_uid: String,
    pub domain: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_until: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Plan {
    pub generation: u64,
    pub plan_digest: String,
    pub binding_digest: String,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    Activation,
    Write,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Permit {
    pub id: String,
    pub kind: Kind,
    pub plan: Plan,
    pub operation_digest: String,
    pub expires_at: i64,
    pub predecessor: Option<DrainReceipt>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Target {
    pub member: Member,
    pub projected_at: i64,
    pub projection_until: i64,
    pub replaced: bool,
    pub approved: Option<Plan>,
    pub active: Option<Plan>,
    pub pending: Option<Permit>,
}

/// External verifier attestation covering all writer instances and all
/// upstream requests for this target, or the completed individual permit.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Drain {
    pub binding_digest: String,
    pub evidence_digest: String,
    pub fenced: bool,
    pub in_flight: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Retirement {
    pub expected: Head,
    pub target: String,
    pub lifecycle: u64,
    pub issued_at: i64,
    pub expires_at: i64,
    pub proof: Drain,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Publication {
    pub id: String,
    pub next_revision: u64,
    pub next_digest: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct DrainReceipt {
    pub evidence_digest: String,
    pub expires_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Frozen {
    pub publication: Publication,
    pub cohort: BTreeSet<String>,
    pub drains: BTreeMap<String, DrainReceipt>,
    pub drained_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct State {
    pub epoch: u64,
    pub profile_revision: u64,
    pub profile_digest: String,
    pub captured_at: i64,
    pub sample_until: i64,
    pub targets: BTreeMap<String, Target>,
    pub retired: BTreeMap<String, Member>,
    /// Never forget old UIDs when re-enrolling the same logical target.
    pub used_uids: BTreeSet<String>,
    pub frozen: Option<Frozen>,
    pub incident: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Reply {
    pub head: Head,
    pub accepted_at: i64,
    pub anchored: bool,
    #[serde(flatten)]
    pub state: State,
}

impl std::ops::Deref for Reply {
    type Target = State;

    fn deref(&self) -> &Self::Target {
        &self.state
    }
}

pub struct Fence {
    db: Connection,
    clock: Connection,
    policy: Policy,
}

impl Fence {
    /// Initialize an empty journal. A signed checkpoint is required before use.
    ///
    /// # Errors
    /// Rejects existing paths, invalid policy and storage failures.
    pub fn create(path: &Path, policy: Policy) -> Result<Self> {
        policy.validate(path)?;
        let db = store::create(path, &policy)?;
        let clock = store::clock(path, &policy, true)?;
        Ok(Self { db, clock, policy })
    }

    /// Reopen the journal, preserving reservations even after their deadline.
    ///
    /// # Errors
    /// Rejects absent, damaged, changed-policy and incompatible journals.
    pub fn open(path: &Path, policy: Policy) -> Result<Self> {
        policy.validate(path)?;
        let db = store::open(path, &policy)?;
        let clock = store::clock(path, &policy, false)?;
        Ok(Self { db, clock, policy })
    }

    /// Open a query-only connection for admission checks.
    /// This handle cannot execute operator commands. It must be able to
    /// advance the dedicated clock database even when rejecting an admission.
    ///
    /// # Errors
    /// Rejects absent, damaged, changed-policy and incompatible journals.
    pub fn open_read_only(path: &Path, policy: Policy) -> Result<Self> {
        policy.validate(path)?;
        let db = store::open_read_only(path, &policy)?;
        let clock = store::clock(path, &policy, false)?;
        Ok(Self { db, clock, policy })
    }

    /// Apply an authenticated transition or inspect state after acquiring the lock.
    ///
    /// # Errors
    /// Rejects invalid, stale or conflicting commands. An unanchored status
    /// remains available for comparison with the independent witness.
    pub fn execute_live(&mut self, command: Command) -> Result<Reply> {
        store::execute(self, command, store::now)
    }

    /// Check the frozen cohort and every external drain before the conditional
    /// canonical source update. The publisher must supply the same commitment.
    ///
    /// # Errors
    /// Holds for missing or divergent checkpoints, pending writers or partial drain.
    pub fn check_publication_live(&mut self, publication: &Publication) -> Result<()> {
        store::read(self, |state, _, now, _| {
            let expected = &state.publication_ready(&publication.id, now)?.publication;
            require(
                expected.next_revision == publication.next_revision
                    && expected.next_digest == publication.next_digest,
                "wrong frozen publication",
            )
        })
    }

    /// Check the actual source replacement at admission, with no signing key.
    /// The prior stable profile must match the live epoch even if its sample
    /// has expired. The new observation must be fresh and match the frozen digest.
    ///
    /// # Errors
    /// Rejects a replaced source, a competing publication or incomplete drain.
    pub fn check_source_update_live(
        &mut self,
        old: &crate::profile::Read<'_>,
        next: &crate::profile::Read<'_>,
    ) -> Result<()> {
        store::read(self, |state, policy, now, _| {
            let id = &state
                .frozen
                .as_ref()
                .ok_or(Error::Invalid("profile not frozen"))?
                .publication
                .id;
            let change = &state.publication_ready(id, now)?.publication;
            require(
                old.source_uid == policy.cluster.source_uid
                    && old.kube_system_uid == policy.cluster.kube_system_uid
                    && old.resource_version == next.resource_version
                    && old.data.len() == 2
                    && old.data.contains_key("observations.json"),
                "source precondition changed",
            )?;
            let raw = old
                .data
                .get("profile.json")
                .ok_or(Error::Invalid("missing prior profile"))?;
            let prior: crate::profile::Profile = crate::decode(raw, 32 * 1024, "prior profile")?;
            prior.validate(&policy.cluster_binding, &state.cluster(policy))?;
            let pending = Cluster {
                epoch: state
                    .epoch
                    .checked_add(1)
                    .ok_or(Error::Invalid("profile epoch exhausted"))?,
                profile_revision: change.next_revision,
                profile_digest: change.next_digest.clone(),
                ..state.cluster(policy)
            };
            Snapshot::observed(next, &policy.cluster_binding, &pending, now)?;
            Ok(())
        })
    }

    /// Check the protected admission state for ordinary runtime mutations.
    /// The caller still has to verify the live source and projection identities.
    ///
    /// # Errors
    /// Holds on conflicting approvals, pending work, faulty evidence,
    /// publication freezes, unavailable checkpoints or a stale generation.
    pub fn check_writer_live(
        &mut self,
        binding: &Binding,
        generation: u64,
        plan_digest: &str,
    ) -> Result<()> {
        store::read(self, |state, policy, now, _| {
            state.writer(policy, binding, generation, plan_digest, now)
        })
    }

    /// Check the exact identity of a reserved operation at its enforcement point.
    /// Return the earliest expiry of the permit, predecessor drain, enrollment,
    /// projection and observation. This read does not consume the ticket.
    ///
    /// # Errors
    /// Rejects mismatched, expired or unanchored permits and frozen targets.
    pub fn check_permit_live(
        &mut self,
        binding: &Binding,
        permit_id: &str,
        generation: u64,
        plan_digest: &str,
        operation_digest: &str,
        kind: Kind,
    ) -> Result<i64> {
        store::read(self, |state, policy, now, pin_until| {
            let target = state.admit(policy, binding, now)?;
            let ticket = target
                .pending
                .as_ref()
                .ok_or(Error::Invalid("missing profile reservation"))?;
            require(
                ticket.kind == kind
                    && ticket.id == permit_id
                    && ticket.expires_at > now
                    && (ticket.kind != Kind::Activation
                        || target.active.is_none()
                        || ticket
                            .predecessor
                            .as_ref()
                            .is_some_and(|proof| proof.expires_at > now))
                    && ticket.plan.generation == generation
                    && ticket.plan.plan_digest == plan_digest
                    && ticket.operation_digest == operation_digest,
                "profile reservation mismatch or expiry",
            )?;
            Ok(ticket
                .expires_at
                .min(pin_until)
                .min(target.projection_until)
                .min(state.sample_until)
                .min(
                    ticket
                        .predecessor
                        .as_ref()
                        .map_or(i64::MAX, |p| p.expires_at),
                )
                .min(target.member.valid_until.unwrap_or(i64::MAX)))
        })
    }
}
