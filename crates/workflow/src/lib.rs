#![forbid(unsafe_code)]
//! A bounded, provider-neutral journal for replaying serial workflow effects.
//!
//! This crate is a pure model. It does not store records, perform effects,
//! fence writers, verify a clock, or establish that an external operation ran.
//! A trusted adapter must commit each returned record with real storage CAS,
//! fence the executor, and only issue a call after its `Dispatched` record is
//! durably committed. In particular, a record revision is not a storage CAS.
//!
//! Call arguments are supplied as deterministic canonical bytes by the host.
//! Only their digest is stored. Completed results are stored verbatim as
//! bounded bytes, so the storage adapter must enforce its confidentiality policy.

mod journal;

pub use journal::{
    CallStatus, CompletedCall, EffectOutcome, Journal, MAX_ARGUMENT_BYTES, MAX_EFFECTS,
    MAX_JOURNAL_BYTES, MAX_RESULT_BYTES, MAX_TIMESTAMP_MILLIS, Replay, ReplayState, RunIdentity,
    RunStatus, TimerStatus,
};

/// Errors intentionally contain no caller-provided data or effect results.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("invalid workflow identity")]
    InvalidIdentity,
    #[error("workflow identity does not match")]
    IdentityMismatch,
    #[error("invalid workflow journal encoding")]
    InvalidEncoding,
    #[error("invalid workflow journal state")]
    InvalidState,
    #[error("workflow journal revision changed")]
    RevisionConflict,
    #[error("workflow replay does not match the recorded effect")]
    ReplayMismatch,
    #[error("workflow effect is out of sequence")]
    OutOfSequence,
    #[error("workflow run is not active")]
    NotRunning,
    #[error("workflow effect has an incompatible state")]
    EffectState,
    #[error("workflow journal is not a valid single-step successor")]
    InvalidTransition,
    #[error("workflow journal capacity exceeded")]
    Capacity,
    #[error("workflow effect value exceeds its limit")]
    ValueTooLarge,
    #[error("workflow timer deadline is invalid")]
    InvalidDeadline,
    #[error("workflow timer has not reached its deadline")]
    TimerNotReady,
}

pub type Result<T> = std::result::Result<T, Error>;
