//! CI-side commands. No API credential is accepted by the compiler.
use clap::{Args, Subcommand};
use std::path::PathBuf;

#[derive(Subcommand, Debug)]
pub enum Action {
    /// Use one protected durable occurrence lane. Commands carry signed receipts.
    Inbox {
        /// Protected policy for this lane.
        #[arg(long)]
        policy: PathBuf,
        #[arg(long)]
        database: PathBuf,
        /// Create a new lane once. A missing database never implies a new lane.
        #[arg(long, conflicts_with = "command", required_unless_present = "command")]
        initialize: bool,
        /// Strict JSON command for a previously initialized lane.
        #[arg(long)]
        command: Option<PathBuf>,
    },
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
