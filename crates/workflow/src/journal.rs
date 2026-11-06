use std::fmt;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize, Serializer};
use sha2::{Digest, Sha256};

use crate::{Error, Result};

const SCHEMA: &str = "apsides.dev/workflow-journal/v1";
const MAX_ID_BYTES: usize = 128;
const MAX_KIND_BYTES: usize = 64;
pub const MAX_EFFECTS: usize = 128;
pub const MAX_ARGUMENT_BYTES: usize = 16 * 1024;
pub const MAX_RESULT_BYTES: usize = 4 * 1024;
pub const MAX_JOURNAL_BYTES: usize = 256 * 1024;
/// The largest integer exactly representable by the repository's JSON contract.
pub const MAX_TIMESTAMP_MILLIS: u64 = 9_007_199_254_740_991;

/// Immutable identity of a single execution, including its exact inputs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunIdentity {
    pub cluster_binding: String,
    pub domain_id: String,
    pub middleware_id: String,
    pub target_id: String,
    pub run_id: String,
    pub generation_id: String,
    /// Lowercase, unprefixed SHA-256, as used by embedded handler bundles.
    pub bundle_sha256: String,
    /// A `sha256:` digest of the canonical middleware configuration.
    pub config_digest: String,
    /// A `sha256:` or keyed `hmac-sha256:` desired-state revision.
    pub desired_revision: String,
}

impl RunIdentity {
    fn validate(&self) -> Result<()> {
        if [
            &self.cluster_binding,
            &self.domain_id,
            &self.middleware_id,
            &self.target_id,
            &self.run_id,
            &self.generation_id,
        ]
        .into_iter()
        .any(|id| !valid_identifier(id, MAX_ID_BYTES))
            || !valid_hex(&self.bundle_sha256)
            || !valid_digest(&self.config_digest)
            || !valid_revision(&self.desired_revision)
        {
            return Err(Error::InvalidIdentity);
        }
        Ok(())
    }
}

/// A recorded call's value. Errors are data for replay, not journal errors.
/// The bytes are deliberately redacted from `Debug` output.
#[derive(Clone, PartialEq, Eq)]
pub enum EffectOutcome {
    Success(Vec<u8>),
    Failure(Vec<u8>),
}

impl fmt::Debug for EffectOutcome {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Success(_) => "Success",
            Self::Failure(_) => "Failure",
        };
        formatter.debug_tuple(name).field(&"<redacted>").finish()
    }
}

/// A call's replay result. `Dispatched` is ambiguous after executor loss.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallStatus {
    New,
    Prepared,
    Dispatched,
    Unknown,
    Completed(EffectOutcome),
}

/// A checked call completion in one journal transition.
///
/// Arguments are not stored in the journal; compare the host's independently
/// reconstructed canonical bytes before accepting any associated state delta.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletedCall {
    pub index: u32,
    pub name: String,
    pub outcome: EffectOutcome,
    arguments_digest: String,
}

impl CompletedCall {
    /// Check the operation and exact argument bytes that produced this result.
    ///
    /// # Errors
    /// Rejects an invalid operation name or oversized argument bytes.
    pub fn matches(&self, name: &str, arguments: &[u8]) -> Result<bool> {
        Ok(self.name == name && self.arguments_digest == call_digest(name, arguments)?)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimerStatus {
    New,
    Pending { deadline_millis: u64 },
    Completed { deadline_millis: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RunStatus {
    Running,
    Succeeded,
    Failed,
    Blocked,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Record {
    schema_version: String,
    identity: RunIdentity,
    revision: u32,
    status: RunStatus,
    entries: Vec<Entry>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Entry {
    index: u32,
    command: Command,
    state: EntryState,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Command {
    Call {
        name: String,
        arguments_digest: String,
    },
    Wait {
        duration_millis: u64,
        started_millis: u64,
        deadline_millis: u64,
    },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase", deny_unknown_fields)]
enum EntryState {
    Prepared,
    Dispatched,
    Unknown,
    Completed { outcome: StoredOutcome },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    content = "bytes",
    rename_all = "camelCase",
    deny_unknown_fields
)]
enum StoredOutcome {
    Success(EncodedBytes),
    Failure(EncodedBytes),
}

/// Serialized as canonical base64, never as a JSON array of integers.
#[derive(Clone, PartialEq, Eq)]
struct EncodedBytes(Vec<u8>);

impl Serialize for EncodedBytes {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for EncodedBytes {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        use serde::de::Error as _;

        let encoded = String::deserialize(deserializer)?;
        let maximum_encoded = MAX_RESULT_BYTES.div_ceil(3) * 4;
        if encoded.len() > maximum_encoded {
            return Err(D::Error::custom("workflow result too large"));
        }
        let bytes = STANDARD
            .decode(encoded.as_bytes())
            .map_err(|_| D::Error::custom("invalid workflow result"))?;
        if bytes.len() > MAX_RESULT_BYTES || STANDARD.encode(&bytes) != encoded {
            return Err(D::Error::custom("invalid workflow result"));
        }
        Ok(Self(bytes))
    }
}

impl StoredOutcome {
    fn new(outcome: EffectOutcome) -> Result<Self> {
        let (success, bytes) = match outcome {
            EffectOutcome::Success(bytes) => (true, bytes),
            EffectOutcome::Failure(bytes) => (false, bytes),
        };
        if bytes.len() > MAX_RESULT_BYTES {
            return Err(Error::ValueTooLarge);
        }
        Ok(if success {
            Self::Success(EncodedBytes(bytes))
        } else {
            Self::Failure(EncodedBytes(bytes))
        })
    }

    fn outcome(&self) -> EffectOutcome {
        match self {
            Self::Success(bytes) => EffectOutcome::Success(bytes.0.clone()),
            Self::Failure(bytes) => EffectOutcome::Failure(bytes.0.clone()),
        }
    }
}

/// A single run's journal. Construct or read it through the methods below.
/// It is intentionally not `Debug`: recorded results can be sensitive.
#[derive(Clone, PartialEq, Eq)]
pub struct Journal(Record);

/// The host must discard an invocation that has suspended or failed replay,
/// even if user code catches the corresponding exception.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayState {
    Active,
    Suspended,
    Rejected,
}

/// A single handler invocation's ordered traversal of a journal.
///
/// Completed entries advance the cursor. A new, pending, or unknown entry
/// suspends it; a failed comparison poisons it. The host must discard a
/// suspended invocation even if user code catches the suspension.
pub struct Replay {
    journal: Journal,
    next_index: u32,
    state: ReplayState,
}

impl Replay {
    #[must_use]
    pub const fn next_index(&self) -> u32 {
        self.next_index
    }

    #[must_use]
    pub const fn state(&self) -> ReplayState {
        self.state
    }

    /// Replay the next call in order. After any non-completed result, start a
    /// fresh replay against the next durably committed journal record.
    ///
    /// # Errors
    /// Rejects mismatches, invalid arguments or use after suspension.
    pub fn call(&mut self, name: &str, arguments: &[u8]) -> Result<CallStatus> {
        if self.state != ReplayState::Active {
            return Err(Error::EffectState);
        }
        let status = match self.journal.call_status(self.next_index, name, arguments) {
            Ok(status) => status,
            Err(error) => {
                self.state = ReplayState::Rejected;
                return Err(error);
            }
        };
        if matches!(status, CallStatus::Completed(_)) {
            self.next_index = self.next_index.checked_add(1).ok_or(Error::Capacity)?;
        } else {
            self.state = ReplayState::Suspended;
        }
        Ok(status)
    }

    /// Replay the next timer in order, suspending if it is not complete.
    ///
    /// # Errors
    /// Rejects mismatches, invalid duration or use after suspension.
    pub fn timer(&mut self, duration_millis: u64) -> Result<TimerStatus> {
        if self.state != ReplayState::Active {
            return Err(Error::EffectState);
        }
        let status = match self.journal.timer_status(self.next_index, duration_millis) {
            Ok(status) => status,
            Err(error) => {
                self.state = ReplayState::Rejected;
                return Err(error);
            }
        };
        if matches!(status, TimerStatus::Completed { .. }) {
            self.next_index = self.next_index.checked_add(1).ok_or(Error::Capacity)?;
        } else {
            self.state = ReplayState::Suspended;
        }
        Ok(status)
    }

    /// Finish only when this invocation has consumed the entire recorded
    /// prefix in order without encountering a new or unresolved effect.
    /// The adapter must CAS-persist the returned terminal record.
    ///
    /// # Errors
    /// Rejects an incomplete/poisoned replay or a stale journal revision.
    pub fn finish(&self, expected_revision: u32, success: bool) -> Result<Journal> {
        if self.state != ReplayState::Active
            || usize::try_from(self.next_index).ok() != Some(self.journal.0.entries.len())
        {
            return Err(Error::ReplayMismatch);
        }
        self.journal.finish(expected_revision, success)
    }
}

impl Journal {
    /// Start an empty run with a distinct immutable identity.
    ///
    /// # Errors
    /// Rejects malformed or oversized identity fields.
    pub fn new(identity: RunIdentity) -> Result<Self> {
        identity.validate()?;
        let journal = Self(Record {
            schema_version: SCHEMA.into(),
            identity,
            revision: 0,
            status: RunStatus::Running,
            entries: Vec::new(),
        });
        journal.validate()?;
        Ok(journal)
    }

    /// Decode a bounded, strictly parsed record and bind it to the expected run.
    ///
    /// # Errors
    /// Rejects malformed, truncated, duplicate-key, oversized, inconsistent or
    /// differently bound records. A correct expected identity is independently
    /// supplied by the trusted adapter, never derived from the stored bytes.
    pub fn from_bytes(bytes: &[u8], expected: &RunIdentity) -> Result<Self> {
        expected.validate()?;
        if bytes.len() > MAX_JOURNAL_BYTES {
            return Err(Error::Capacity);
        }
        let input = std::str::from_utf8(bytes).map_err(|_| Error::InvalidEncoding)?;
        let value = compiler_core::parse_bounded(input, MAX_JOURNAL_BYTES, "workflow journal")
            .map_err(|_| Error::InvalidEncoding)?;
        let record: Record = serde_json::from_value(value).map_err(|_| Error::InvalidEncoding)?;
        let journal = Self(record);
        journal.validate()?;
        if &journal.0.identity != expected {
            return Err(Error::IdentityMismatch);
        }
        Ok(journal)
    }

    /// Encode the validated journal in canonical JSON.
    ///
    /// # Errors
    /// Rejects inconsistent or oversized state.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        self.validate()?;
        encode(&self.0)
    }

    #[must_use]
    pub const fn identity(&self) -> &RunIdentity {
        &self.0.identity
    }

    #[must_use]
    pub const fn revision(&self) -> u32 {
        self.0.revision
    }

    #[must_use]
    pub const fn status(&self) -> RunStatus {
        self.0.status
    }

    #[must_use]
    pub const fn effect_count(&self) -> usize {
        self.0.entries.len()
    }

    /// Verify that this record makes exactly one allowed transition from the
    /// previous record, preserving the immutable identity and effect prefix.
    /// A storage adapter must check this *and* perform its own atomic CAS;
    /// this method does not establish that either record was persisted.
    /// Starting or superseding a run is a separate authority decision.
    ///
    /// # Errors
    /// Rejects forged prefixes, identities, revisions or state transitions.
    pub fn validate_successor(&self, previous: &Self) -> Result<()> {
        self.validate()?;
        previous.validate()?;
        if self.0.identity != previous.0.identity
            || previous.0.status != RunStatus::Running
            || previous.0.revision.checked_add(1) != Some(self.0.revision)
        {
            return Err(Error::InvalidTransition);
        }
        let prior_len = previous.0.entries.len();
        let next_len = self.0.entries.len();
        if next_len == prior_len + 1 {
            if self.0.status == RunStatus::Running
                && self.0.entries[..prior_len] == previous.0.entries
                && matches!(self.0.entries[prior_len].state, EntryState::Prepared)
            {
                return Ok(());
            }
            return Err(Error::InvalidTransition);
        }
        if next_len != prior_len {
            return Err(Error::InvalidTransition);
        }
        if self.0.entries == previous.0.entries {
            return if matches!(self.0.status, RunStatus::Succeeded | RunStatus::Failed) {
                Ok(())
            } else {
                Err(Error::InvalidTransition)
            };
        }
        let (Some(next), Some(prior)) = (self.0.entries.last(), previous.0.entries.last()) else {
            return Err(Error::InvalidTransition);
        };
        if self.0.entries[..prior_len - 1] != previous.0.entries[..prior_len - 1]
            || next.index != prior.index
            || next.command != prior.command
        {
            return Err(Error::InvalidTransition);
        }
        let allowed = matches!(
            (&prior.command, &prior.state, &next.state, self.0.status),
            (
                Command::Call { .. },
                EntryState::Prepared,
                EntryState::Dispatched,
                RunStatus::Running,
            ) | (
                Command::Call { .. },
                EntryState::Dispatched,
                EntryState::Completed { .. },
                RunStatus::Running,
            ) | (
                Command::Call { .. },
                EntryState::Dispatched,
                EntryState::Unknown,
                RunStatus::Blocked,
            ) | (
                Command::Wait { .. },
                EntryState::Prepared,
                EntryState::Completed { .. },
                RunStatus::Running,
            )
        );
        if allowed {
            Ok(())
        } else {
            Err(Error::InvalidTransition)
        }
    }

    /// Describe a call completion only after verifying this is one valid
    /// successor transition. A caller must still establish storage CAS and
    /// validate any state delta against independently reconstructed arguments.
    ///
    /// # Errors
    /// Rejects anything other than a valid one-step successor.
    pub fn completed_call_from(&self, previous: &Self) -> Result<Option<CompletedCall>> {
        self.validate_successor(previous)?;
        let (Some(next), Some(prior)) = (self.0.entries.last(), previous.0.entries.last()) else {
            return Ok(None);
        };
        if self.0.entries.len() != previous.0.entries.len()
            || !matches!(prior.state, EntryState::Dispatched)
        {
            return Ok(None);
        }
        match (&next.command, &next.state) {
            (
                Command::Call {
                    name,
                    arguments_digest,
                },
                EntryState::Completed { outcome },
            ) => Ok(Some(CompletedCall {
                index: next.index,
                name: name.clone(),
                arguments_digest: arguments_digest.clone(),
                outcome: outcome.outcome(),
            })),
            _ => Ok(None),
        }
    }

    /// Start replay at the first recorded effect for one handler invocation.
    ///
    /// # Errors
    /// Rejects an invalid journal.
    pub fn replay(&self) -> Result<Replay> {
        self.validate()?;
        Ok(Replay {
            journal: self.clone(),
            next_index: 0,
            state: ReplayState::Active,
        })
    }

    /// Check a call without executing it. The exact canonical argument bytes
    /// and name must match the stored digest at this index.
    ///
    /// # Errors
    /// Rejects invalid inputs, a gap, or any replay mismatch.
    pub fn call_status(&self, index: u32, name: &str, arguments: &[u8]) -> Result<CallStatus> {
        self.validate()?;
        let digest = call_digest(name, arguments)?;
        let Some(entry) = self.entry_or_new(index)? else {
            return Ok(CallStatus::New);
        };
        match &entry.command {
            Command::Call {
                name: recorded,
                arguments_digest,
            } if recorded == name && arguments_digest == &digest => {}
            _ => return Err(Error::ReplayMismatch),
        }
        Ok(match &entry.state {
            EntryState::Prepared => CallStatus::Prepared,
            EntryState::Dispatched => CallStatus::Dispatched,
            EntryState::Unknown => CallStatus::Unknown,
            EntryState::Completed { outcome } => CallStatus::Completed(outcome.outcome()),
        })
    }

    /// Create a call intent. CAS-persist this returned record before dispatch.
    ///
    /// # Errors
    /// Rejects a stale revision, mismatch, gap, outstanding effect or capacity
    /// insufficient to record the maximum permitted outcome.
    pub fn prepare_call(
        &self,
        expected_revision: u32,
        index: u32,
        name: &str,
        arguments: &[u8],
    ) -> Result<Self> {
        if self.call_status(index, name, arguments)? != CallStatus::New {
            return Err(Error::EffectState);
        }
        if self.0.entries.len() >= MAX_EFFECTS {
            return Err(Error::Capacity);
        }
        let digest = call_digest(name, arguments)?;
        let next = self.changed(expected_revision, |record| {
            record.entries.push(Entry {
                index,
                command: Command::Call {
                    name: name.into(),
                    arguments_digest: digest,
                },
                state: EntryState::Prepared,
            });
            Ok(())
        })?;
        next.reserve_completion(index)?;
        Ok(next)
    }

    /// Mark a prepared call as potentially dispatched. CAS-persist this record
    /// before issuing the external operation. A recovered `Dispatched` state
    /// does not authorize blindly issuing it again.
    ///
    /// # Errors
    /// Rejects a stale revision, mismatch or non-prepared call.
    pub fn dispatch_call(
        &self,
        expected_revision: u32,
        index: u32,
        name: &str,
        arguments: &[u8],
    ) -> Result<Self> {
        if self.call_status(index, name, arguments)? != CallStatus::Prepared {
            return Err(Error::EffectState);
        }
        self.changed(expected_revision, |record| {
            entry_mut(record, index)?.state = EntryState::Dispatched;
            Ok(())
        })
    }

    /// Record a successful *or failed* call result for subsequent replay.
    /// For a recovered dispatch, the adapter must first establish this result
    /// using the effect provider's own qualified recovery semantics.
    ///
    /// # Errors
    /// Rejects a stale revision, mismatch, oversized value or non-dispatched call.
    pub fn complete_call(
        &self,
        expected_revision: u32,
        index: u32,
        name: &str,
        arguments: &[u8],
        outcome: EffectOutcome,
    ) -> Result<Self> {
        if self.call_status(index, name, arguments)? != CallStatus::Dispatched {
            return Err(Error::EffectState);
        }
        let outcome = StoredOutcome::new(outcome)?;
        self.changed(expected_revision, |record| {
            entry_mut(record, index)?.state = EntryState::Completed { outcome };
            Ok(())
        })
    }

    /// Block a run whose dispatched call's outcome cannot be established.
    /// There is deliberately no implicit retry or automatic unblock.
    ///
    /// # Errors
    /// Rejects a stale revision, mismatch or non-dispatched call.
    pub fn mark_unknown(
        &self,
        expected_revision: u32,
        index: u32,
        name: &str,
        arguments: &[u8],
    ) -> Result<Self> {
        if self.call_status(index, name, arguments)? != CallStatus::Dispatched {
            return Err(Error::EffectState);
        }
        self.changed(expected_revision, |record| {
            entry_mut(record, index)?.state = EntryState::Unknown;
            record.status = RunStatus::Blocked;
            Ok(())
        })
    }

    /// Check a timer by its original duration. Its absolute deadline is the
    /// one recorded at its creation, including after a process restart.
    ///
    /// # Errors
    /// Rejects invalid duration, a gap or replay mismatch.
    pub fn timer_status(&self, index: u32, duration_millis: u64) -> Result<TimerStatus> {
        self.validate()?;
        if duration_millis > MAX_TIMESTAMP_MILLIS {
            return Err(Error::InvalidDeadline);
        }
        let Some(entry) = self.entry_or_new(index)? else {
            return Ok(TimerStatus::New);
        };
        let Command::Wait {
            duration_millis: recorded,
            deadline_millis,
            ..
        } = &entry.command
        else {
            return Err(Error::ReplayMismatch);
        };
        if *recorded != duration_millis {
            return Err(Error::ReplayMismatch);
        }
        match entry.state {
            EntryState::Prepared => Ok(TimerStatus::Pending {
                deadline_millis: *deadline_millis,
            }),
            EntryState::Completed { .. } => Ok(TimerStatus::Completed {
                deadline_millis: *deadline_millis,
            }),
            EntryState::Dispatched | EntryState::Unknown => Err(Error::InvalidState),
        }
    }

    /// Persist a timer's initial instant and absolute deadline before waiting.
    ///
    /// # Errors
    /// Rejects a stale revision, mismatch, gap, outstanding effect, overflow or
    /// insufficient capacity to finish the timer and run.
    pub fn start_timer(
        &self,
        expected_revision: u32,
        index: u32,
        duration_millis: u64,
        now_millis: u64,
    ) -> Result<Self> {
        if self.timer_status(index, duration_millis)? != TimerStatus::New {
            return Err(Error::EffectState);
        }
        if self.0.entries.len() >= MAX_EFFECTS {
            return Err(Error::Capacity);
        }
        let deadline_millis = now_millis
            .checked_add(duration_millis)
            .filter(|deadline| *deadline <= MAX_TIMESTAMP_MILLIS)
            .ok_or(Error::InvalidDeadline)?;
        let next = self.changed(expected_revision, |record| {
            record.entries.push(Entry {
                index,
                command: Command::Wait {
                    duration_millis,
                    started_millis: now_millis,
                    deadline_millis,
                },
                state: EntryState::Prepared,
            });
            Ok(())
        })?;
        next.reserve_completion(index)?;
        Ok(next)
    }

    /// Finish a timer only when the caller's qualified clock reaches its
    /// recorded deadline. Clock trust and forward jumps are adapter concerns;
    /// a backward reading cannot satisfy an unexpired deadline.
    ///
    /// # Errors
    /// Rejects a stale revision, mismatch, invalid clock or unexpired timer.
    pub fn complete_timer(
        &self,
        expected_revision: u32,
        index: u32,
        duration_millis: u64,
        now_millis: u64,
    ) -> Result<Self> {
        if now_millis > MAX_TIMESTAMP_MILLIS {
            return Err(Error::InvalidDeadline);
        }
        let TimerStatus::Pending { deadline_millis } = self.timer_status(index, duration_millis)?
        else {
            return Err(Error::EffectState);
        };
        if now_millis < deadline_millis {
            return Err(Error::TimerNotReady);
        }
        self.changed(expected_revision, |record| {
            entry_mut(record, index)?.state = EntryState::Completed {
                outcome: StoredOutcome::Success(EncodedBytes(Vec::new())),
            };
            Ok(())
        })
    }

    // Only Replay::finish can call this: completion must establish that the
    // current invocation consumed every recorded effect in order.
    fn finish(&self, expected_revision: u32, success: bool) -> Result<Self> {
        self.changed(expected_revision, |record| {
            if record
                .entries
                .iter()
                .any(|entry| !matches!(entry.state, EntryState::Completed { .. }))
            {
                return Err(Error::EffectState);
            }
            record.status = if success {
                RunStatus::Succeeded
            } else {
                RunStatus::Failed
            };
            Ok(())
        })
    }

    fn entry_or_new(&self, index: u32) -> Result<Option<&Entry>> {
        let index = usize::try_from(index).map_err(|_| Error::OutOfSequence)?;
        if let Some(entry) = self.0.entries.get(index) {
            return Ok(Some(entry));
        }
        if index != self.0.entries.len() {
            return Err(Error::OutOfSequence);
        }
        if self.0.status != RunStatus::Running {
            return Err(Error::NotRunning);
        }
        if self
            .0
            .entries
            .last()
            .is_some_and(|entry| !matches!(entry.state, EntryState::Completed { .. }))
        {
            return Err(Error::EffectState);
        }
        Ok(None)
    }

    fn changed(
        &self,
        expected_revision: u32,
        update: impl FnOnce(&mut Record) -> Result<()>,
    ) -> Result<Self> {
        self.validate()?;
        if self.0.revision != expected_revision {
            return Err(Error::RevisionConflict);
        }
        if self.0.status != RunStatus::Running {
            return Err(Error::NotRunning);
        }
        let mut next = self.clone();
        update(&mut next.0)?;
        next.0.revision = next.0.revision.checked_add(1).ok_or(Error::Capacity)?;
        next.validate()?;
        Ok(next)
    }

    /// Reserve the largest legal call outcome plus the terminal run state
    /// before allowing the caller to persist an intent or execute an effect.
    fn reserve_completion(&self, index: u32) -> Result<()> {
        let mut projected = self.clone();
        let entry = entry_mut(&mut projected.0, index)?;
        let is_call = matches!(entry.command, Command::Call { .. });
        entry.state = EntryState::Completed {
            outcome: if is_call {
                StoredOutcome::Failure(EncodedBytes(vec![255; MAX_RESULT_BYTES]))
            } else {
                StoredOutcome::Success(EncodedBytes(Vec::new()))
            },
        };
        projected.0.status = RunStatus::Succeeded;
        projected.0.revision = projected
            .0
            .revision
            .checked_add(if is_call { 3 } else { 2 })
            .ok_or(Error::Capacity)?;
        projected.validate()
    }

    fn validate(&self) -> Result<()> {
        self.0.identity.validate()?;
        if self.0.schema_version != SCHEMA || self.0.entries.len() > MAX_EFFECTS {
            return Err(Error::InvalidState);
        }
        let mut revision = 0_u32;
        let mut unknown = false;
        let mut all_completed = true;
        for (index, entry) in self.0.entries.iter().enumerate() {
            if usize::try_from(entry.index).ok() != Some(index) {
                return Err(Error::InvalidState);
            }
            let completed = matches!(entry.state, EntryState::Completed { .. });
            if !completed && index + 1 != self.0.entries.len() {
                return Err(Error::InvalidState);
            }
            all_completed &= completed;
            let transitions = match (&entry.command, &entry.state) {
                (
                    Command::Call {
                        name,
                        arguments_digest,
                    },
                    state,
                ) => {
                    if !valid_identifier(name, MAX_KIND_BYTES) || !valid_digest(arguments_digest) {
                        return Err(Error::InvalidState);
                    }
                    match state {
                        EntryState::Prepared => 1,
                        EntryState::Dispatched => 2,
                        EntryState::Unknown => {
                            unknown = true;
                            3
                        }
                        EntryState::Completed { outcome } => {
                            validate_outcome(outcome)?;
                            3
                        }
                    }
                }
                (
                    Command::Wait {
                        duration_millis,
                        started_millis,
                        deadline_millis,
                    },
                    state,
                ) => {
                    if *deadline_millis > MAX_TIMESTAMP_MILLIS
                        || started_millis.checked_add(*duration_millis) != Some(*deadline_millis)
                    {
                        return Err(Error::InvalidState);
                    }
                    match state {
                        EntryState::Prepared => 1,
                        EntryState::Completed {
                            outcome: StoredOutcome::Success(bytes),
                        } if bytes.0.is_empty() => 2,
                        _ => return Err(Error::InvalidState),
                    }
                }
            };
            revision = revision
                .checked_add(transitions)
                .ok_or(Error::InvalidState)?;
        }
        match self.0.status {
            RunStatus::Running if !unknown => {}
            RunStatus::Blocked if unknown => {}
            RunStatus::Succeeded | RunStatus::Failed if all_completed => {
                revision = revision.checked_add(1).ok_or(Error::InvalidState)?;
            }
            _ => return Err(Error::InvalidState),
        }
        if revision != self.0.revision {
            return Err(Error::InvalidState);
        }
        encode(&self.0).map(|_| ())
    }
}

const fn validate_outcome(outcome: &StoredOutcome) -> Result<()> {
    let bytes = match outcome {
        StoredOutcome::Success(bytes) | StoredOutcome::Failure(bytes) => &bytes.0,
    };
    if bytes.len() > MAX_RESULT_BYTES {
        return Err(Error::ValueTooLarge);
    }
    Ok(())
}

fn encode(record: &Record) -> Result<Vec<u8>> {
    let bytes = compiler_core::canonical_bytes(record).map_err(|_| Error::InvalidEncoding)?;
    if bytes.len() > MAX_JOURNAL_BYTES {
        return Err(Error::Capacity);
    }
    Ok(bytes)
}

fn entry_mut(record: &mut Record, index: u32) -> Result<&mut Entry> {
    let index = usize::try_from(index).map_err(|_| Error::OutOfSequence)?;
    record.entries.get_mut(index).ok_or(Error::OutOfSequence)
}

fn call_digest(name: &str, arguments: &[u8]) -> Result<String> {
    if !valid_identifier(name, MAX_KIND_BYTES) {
        return Err(Error::InvalidState);
    }
    if arguments.len() > MAX_ARGUMENT_BYTES {
        return Err(Error::ValueTooLarge);
    }
    Ok(format!("sha256:{:x}", Sha256::digest(arguments)))
}

fn valid_identifier(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn valid_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_digest(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(valid_hex)
}

fn valid_revision(value: &str) -> bool {
    valid_digest(value)
        || value
            .strip_prefix("hmac-sha256:")
            .and_then(|value| value.split_once(':'))
            .is_some_and(|(key, digest)| valid_identifier(key, MAX_ID_BYTES) && valid_hex(digest))
}
