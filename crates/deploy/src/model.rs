use compiler_core::{Capability, CompiledPlan, DeletionPolicy, PermissionCeiling};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GenerationPlan {
    pub generation_id: String,
    pub artifact_digest: String,
    pub compiled: CompiledPlan,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceIdentity {
    pub api_group: String,
    pub resource: String,
    pub namespace: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ClaimState {
    Active,
    Reserved,
    Releasing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProtectedClaim {
    pub identity: ResourceIdentity,
    pub domain_id: String,
    pub generation_id: String,
    pub transition_id: String,
    pub state: ClaimState,
    pub uid: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RegistrySnapshot {
    pub registry_uid: String,
    #[serde(with = "crate::allocation_counter")]
    pub next_sequence: u64,
    pub revision: String,
    pub claims: Vec<ProtectedClaim>,
    pub generation_history: GenerationHistory,
}

/// Bounded platform-owned committed allocation for one domain.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GenerationHistory {
    pub domain_id: String,
    pub cluster_binding: String,
    pub revision: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub active_allocation: Option<GenerationAllocation>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GenerationAllocation {
    pub registry_uid: String,
    #[serde(with = "crate::allocation_counter")]
    pub sequence: u64,
    pub generation_id: String,
    pub service_account_name: String,
    pub transition_id: String,
    pub artifact_digest: String,
    pub ir_digest: String,
    /// Protected commitment to approved identity/lifecycle metadata, never values.
    pub inventory_metadata_digest: String,
}

/// Metadata used to authenticate predecessor state without retaining its
/// compiled artifact or source.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PredecessorGeneration {
    pub allocation: GenerationAllocation,
    pub scope: inventory::InventoryScope,
    pub control_namespace: String,
    pub inventory: inventory::InventorySnapshot,
    pub retirement_role_binding_namespaces: Vec<String>,
}

/// Runtime-written information is diagnostic input only. It does not grant
/// lifecycle authority, add claims or substitute for trusted UID evidence.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RuntimeObservation {
    pub identity: ResourceIdentity,
    pub uid: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeploymentRequest {
    pub transition_id: String,
    pub previous: Option<Box<PredecessorGeneration>>,
    pub next: GenerationPlan,
    pub runtime_ceiling: PermissionCeiling,
    pub cleanup_ceiling: PermissionCeiling,
    pub registry: RegistrySnapshot,
    pub observations: Vec<RuntimeObservation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ownership_intents: Vec<crate::OwnershipIntent>,
}

impl DeploymentRequest {
    /// Return the authenticated predecessor metadata supplied for planning.
    #[must_use]
    pub fn predecessor(&self) -> Option<&PredecessorGeneration> {
        self.previous.as_deref()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CleanupItem {
    pub identity: ResourceIdentity,
    pub api_version: String,
    pub kind: String,
    pub policy: DeletionPolicy,
    pub expected_uid: Option<String>,
    pub prior_generation_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClaimReservation {
    pub identity: ResourceIdentity,
    pub prior_generation_id: Option<String>,
    pub next_generation_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TransitionPlan {
    pub schema_version: String,
    pub plan_digest: String,
    pub request: DeploymentRequest,
    pub reservations: Vec<ClaimReservation>,
    pub generation_reservation: GenerationAllocation,
    pub cleanup: Vec<CleanupItem>,
    pub cleanup_capabilities: Vec<Capability>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    Planned,
    Staged,
    Quiesced,
    Activated,
    Cleaning,
    Committed,
    Blocked,
}

/// Exact protected read-back for resuming an interrupted deployment.
///
/// The digest covers the entire stored transition including approvals, executor
/// binding, capacity, retirement evidence and all within-phase progress.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RecoveryPoint {
    pub registry_uid: String,
    pub resource_version: String,
    pub transition: String,
    pub generation: String,
    pub logical_executor: String,
    pub revision: u64,
    pub phase: Phase,
    pub stored_digest: String,
    pub upgrade: bool,
    pub drain_started: bool,
}

impl RecoveryPoint {
    #[must_use]
    pub const fn resumable(&self) -> bool {
        matches!(
            self.phase,
            Phase::Planned | Phase::Staged | Phase::Quiesced | Phase::Activated | Phase::Cleaning
        )
    }

    #[must_use]
    pub const fn can_resize(&self) -> bool {
        self.upgrade && !self.drain_started && matches!(self.phase, Phase::Planned | Phase::Staged)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EventReceipt {
    pub event_id: String,
    pub evidence_digest: String,
    pub event: Event,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TransitionRecord {
    pub schema_version: String,
    pub transition_id: String,
    pub plan_digest: String,
    pub executor_id: String,
    pub revision: u64,
    pub verification_epoch: u64,
    pub phase: Phase,
    pub blocked_from: Option<Phase>,
    pub blocked_reason: Option<String>,
    pub receipts: Vec<EventReceipt>,
}

/// These are executor evidence records, not self-proving attestations. The
/// trusted adapter must verify and persist their source artifacts independently.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TerminationEvidence {
    pub generation_id: String,
    pub executor_id: String,
    pub verification_epoch: u64,
    pub environment_qualification_digest: String,
    pub process_termination_receipt_digest: String,
    pub access_revocation_receipt_digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Quiescence {
    InitialInstallation { verification_epoch: u64 },
    OldGeneration(TerminationEvidence),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CleanupOutcome {
    OrphanReleased,
    Deleted,
    AlreadyAbsent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CleanupReceipt {
    pub identity: ResourceIdentity,
    pub expected_uid: Option<String>,
    pub outcome: CleanupOutcome,
    pub evidence_digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Event {
    Staged {
        event_id: String,
        generation_id: String,
        service_account_name: String,
        registry_cas_receipt_digest: String,
        verification_epoch: u64,
    },
    Quiesced {
        event_id: String,
        evidence: Quiescence,
    },
    Activated {
        event_id: String,
        generation_id: String,
        activation_receipt_digest: String,
        verification_epoch: u64,
    },
    Cleaning {
        event_id: String,
    },
    Committed {
        event_id: String,
        cleanup_receipts: Vec<CleanupReceipt>,
        obsolete_identity_retirement_digest: String,
    },
    Blocked {
        event_id: String,
        reason: String,
    },
    Resume {
        event_id: String,
        recovery_receipt_digest: String,
    },
}

impl Event {
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Staged { event_id, .. }
            | Self::Quiesced { event_id, .. }
            | Self::Activated { event_id, .. }
            | Self::Cleaning { event_id }
            | Self::Committed { event_id, .. }
            | Self::Blocked { event_id, .. }
            | Self::Resume { event_id, .. } => event_id,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LiveCleanupObject {
    Absent,
    Present {
        uid: String,
        finalizers: Vec<String>,
        deletion_started: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CleanupDecision {
    ReleaseOrphanClaim,
    AlreadyAbsent,
    DeleteWithUidPrecondition { uid: String },
    WaitForFinalizers,
}
