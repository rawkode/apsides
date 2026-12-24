//! CI-side commands. No API credential is accepted by the compiler.
use super::ReleaseInput;
use clap::{Args, Subcommand, ValueEnum, builder::NonEmptyStringValueParser};
use std::path::PathBuf;

#[derive(Subcommand, Debug)]
pub enum Action {
    /// Serve the fail-closed profile admission endpoint on a protected network.
    Admission {
        /// Trusted mTLS, journal, reader and generation enrollment settings.
        #[arg(long)]
        config: PathBuf,
    },
    /// Sign the platform collector's local placement evidence for one ticket.
    AttestPlacement(Collector),
    /// Assess signed scheduling evidence for a pending activation, without exchange.
    Preflight {
        /// The protected activation descriptor used for deployment.
        #[arg(long)]
        context: PathBuf,
    },
    /// Verify and execute a scoped, independently witnessed activation.
    Deploy {
        /// Protected descriptor naming all evidence, identity and trust roots.
        #[arg(long)]
        context: PathBuf,
        /// Pin the exact signed sample from a separate preflight invocation.
        #[arg(long, requires = "retention_digest")]
        placement_digest: Option<String>,
        /// Pin both release restore probes from the same preflight invocation.
        #[arg(long, requires = "placement_digest")]
        retention_digest: Option<String>,
    },
    /// Create or resume one protected transition. `deploy` does this under a
    /// witnessed activation.
    #[command(hide = true)]
    Transition(ProtectedDeploy),
    /// Use one protected durable occurrence lane. Commands carry signed receipts.
    Inbox(Lane),
    /// Maintain a profile-wide publication barrier.
    Fence(Lane),
    /// Apply a signed release review, delivery transition or observation.
    Waves(Lane),
    /// Replay the retained promotion audit chain and compare the witnessed head.
    AuditWaves(Store),
    /// Replay a proposed head for independent witnessing. Never grants authority.
    ProposeCheckpoint(Store),
    /// Display an untrusted candidate profile pin for independent enrollment review.
    Inspect {
        /// A `ConfigMap` JSON document, e.g. from kubectl get ... -o json.
        #[arg(long)]
        object: PathBuf,
    },
    /// Read a live, pinned cluster's profile and sign a short-lived snapshot.
    Capture {
        #[command(flatten)]
        reader: Reader,
        /// Protected Ed25519 PKCS#8 DER file for this trusted collector.
        #[arg(long)]
        signing_key: PathBuf,
    },
    /// Refresh a pre-enrolled projection with a conditional update, never create it.
    Project {
        #[command(flatten)]
        reader: Reader,
        #[arg(long)]
        target: String,
        #[arg(long)]
        signing_key: PathBuf,
    },
    /// Verify the cluster source and the exact target's live projection.
    Verify {
        #[command(flatten)]
        reader: Reader,
        #[arg(long)]
        target: String,
    },
    /// Verify the fleet's signed evidence and freeze target settings and dependencies.
    Resolve(Inputs),
    /// Preserve a locked source closure and optional verified release in a local object store.
    Archive(Archive),
    /// Recover retained files after fresh enrollment and custody checks, without deploying.
    Restore(Restore),
    /// Explain witnessed delivery holds alongside current signed cluster observations.
    Diagnose {
        #[command(flatten)]
        inputs: Inputs,
        #[command(flatten)]
        store: Store,
    },
    /// Compare a previously reviewed plan with a freshly resolved fleet.
    Triage {
        #[command(flatten)]
        inputs: Inputs,
        #[arg(long)]
        previous: PathBuf,
    },
    /// Stage a target-specific source lock and compile it without cluster access.
    Compile {
        #[arg(long)]
        plan: PathBuf,
        #[arg(long)]
        target: String,
        #[arg(long)]
        source: PathBuf,
        /// Fresh directory for locked source, artifact and review.
        #[arg(long)]
        output: PathBuf,
    },
}

#[derive(Args, Debug)]
pub struct ProtectedDeploy {
    #[command(flatten)]
    pub release: ReleaseInput,
    /// Transition to create or resume.
    #[arg(long, value_parser = NonEmptyStringValueParser::new())]
    pub transition: Option<String>,
    /// Executor identity. Defaults to `APSIDES_EXECUTOR_ID` or the CI run identity.
    #[arg(long, value_parser = NonEmptyStringValueParser::new())]
    pub executor: Option<String>,
    /// Resources to adopt, by object name.
    #[arg(long, value_delimiter = ',', value_parser = NonEmptyStringValueParser::new())]
    pub ownership_intents: Vec<String>,
    /// Expand an existing untouched upgrade that outgrew its admitted capacity,
    /// then review and resume it with a fresh session.
    #[arg(long, value_enum, requires = "transition")]
    pub capacity: Option<Capacity>,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capacity {
    Resize,
}

#[derive(Args, Debug)]
pub struct Archive {
    #[command(flatten)]
    pub inputs: Inputs,
    #[arg(long)]
    pub target: String,
    /// Entry point alongside the canonical source lock.
    #[arg(long)]
    pub source: PathBuf,
    /// Existing directory managed exclusively by the storage custodian.
    #[arg(long)]
    pub store: PathBuf,
    /// Complete signed release directory for deployment-grade custody.
    #[arg(long, requires = "trust_policy")]
    pub release: Option<PathBuf>,
    /// Separately administered signature and compiler policy.
    #[arg(long, requires = "release")]
    pub trust_policy: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct Restore {
    /// Current protected fleet policy with the custodian public key.
    #[arg(long)]
    pub policy: PathBuf,
    /// Signed storage receipt, outside the object store.
    #[arg(long)]
    pub pin: PathBuf,
    /// Independent selection from a reviewed rollback request.
    #[arg(long)]
    pub manifest_digest: String,
    #[arg(long)]
    pub target: String,
    #[arg(long)]
    pub platform: PathBuf,
    /// Current signed snapshots of the enrolled clusters.
    #[arg(long)]
    pub snapshots: PathBuf,
    #[arg(long)]
    pub store: PathBuf,
    /// Current inventory overrides for peer additions or removals.
    #[arg(long, requires = "catalog_digest")]
    pub catalog: Option<PathBuf>,
    /// Independently approved digest of the current rollback catalog.
    #[arg(long, requires = "catalog")]
    pub catalog_digest: Option<String>,
    /// Recover only source for a new build after trust or profile rotation.
    #[arg(long, requires = "catalog", conflicts_with = "trust_policy")]
    pub for_rebuild: bool,
    /// Required to restore a release. Never recovered from storage.
    #[arg(long)]
    pub trust_policy: Option<PathBuf>,
    /// Fresh directory under an existing, private parent.
    #[arg(long)]
    pub output: PathBuf,
}

#[derive(Args, Debug)]
pub struct Collector {
    /// Protected platform enrollment, never an application-supplied file.
    #[arg(long)]
    pub platform: PathBuf,
    #[arg(long)]
    pub cluster: String,
    #[arg(long)]
    pub target: String,
    /// Reserved ticket from the protected coordinator.
    #[arg(long)]
    pub ticket: PathBuf,
    /// Signed cluster snapshot with the inventory observed by the collector.
    #[arg(long)]
    pub snapshot: PathBuf,
    /// Trusted collector output, including ticket and observation digests.
    #[arg(long)]
    pub sample: PathBuf,
    /// Protected collector Ed25519 key in PKCS#8 DER form.
    #[arg(long)]
    pub signing_key: PathBuf,
}

#[derive(Args, Debug)]
pub struct Reader {
    /// Trusted platform enrollment, independent of the application catalog.
    #[arg(long)]
    pub platform: PathBuf,
    #[arg(long)]
    pub cluster: String,
    /// PEM file for the pinned cluster CA.
    #[arg(long)]
    pub ca: PathBuf,
    /// Short-lived, narrowly scoped bearer credential file.
    #[arg(long)]
    pub token_file: PathBuf,
}

#[derive(Args, Debug)]
pub struct Inputs {
    #[arg(long)]
    pub platform: PathBuf,
    #[arg(long)]
    pub catalog: PathBuf,
    /// Directory of signed <cluster-binding>.json snapshots.
    #[arg(long)]
    pub snapshots: PathBuf,
}

#[derive(Args, Debug)]
pub struct Store {
    /// Protected policy, independent of the application checkout.
    #[arg(long)]
    pub policy: PathBuf,
    /// Absolute path to a local SQLite journal.
    #[arg(long)]
    pub database: PathBuf,
}

#[derive(Args, Debug)]
pub struct Lane {
    #[command(flatten)]
    pub store: Store,
    /// Create a fresh journal once. Missing journals never initialize automatically.
    #[arg(long, conflicts_with = "command")]
    pub initialize: bool,
    /// A strict JSON document. Omit for a diagnostic status read.
    #[arg(long)]
    pub command: Option<PathBuf>,
}
