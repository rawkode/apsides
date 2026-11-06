//! One bounded checkpoint at a time for a durable middleware invocation.
//!
//! This module does not authorize or perform Kubernetes or network effects.
//! The winner of the Dispatched CAS alone receives an in-memory ticket to
//! execute the effect. Observers never retry or poison a recovered dispatch.
//! Every CAS and external operation must independently verify authority; the
//! cross-generation proxy freeze and drain must fence superseded writers.
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use engine::{
    Limits, MiddlewareContext, MiddlewareEffect, MiddlewareInvocation, MiddlewareOutcome,
    MiddlewareProgress, MiddlewareSuccess, invoke_middleware_with_watchdog,
};
use platform::{MiddlewareApplied, MiddlewareSelector, MiddlewareState, Versioned};
use workflow::{EffectOutcome, Journal, RunIdentity, RunStatus};

/// Fixed diagnostics: neither command arguments nor result bytes are logged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum DriverError {
    #[error("middleware host operation failed or its outcome is uncertain")]
    Host,
    #[error("middleware state or journal is invalid")]
    InvalidState,
    #[error("middleware isolate failed or replay was rejected")]
    Engine,
    #[error("middleware host returned an invalid effect result")]
    InvalidResult,
}

/// State changes made atomically with a confirmed successful call completion.
pub(crate) enum EffectDelta {
    None,
    Applied(MiddlewareApplied),
    Route(MiddlewareSelector),
}

/// A failure is permitted only when the host established that no durable
/// external mutation occurred. Any uncertain result must be `Unknown`.
pub(crate) enum EffectResult {
    Success {
        value: MiddlewareSuccess,
        delta: EffectDelta,
    },
    Failure {
        code: String,
    },
    Unknown,
}

/// In-memory witness issued only to the successful dispatch-CAS winner.
/// It cannot be reconstructed from a recovered state or cloned for another
/// execution. The host must separately verify generation and write authority.
pub(crate) struct DispatchTicket {
    uid: String,
    resource_version: String,
    effect: MiddlewareEffect,
}

impl DispatchTicket {
    pub(crate) fn authorizes(
        &self,
        state: &Versioned<MiddlewareState>,
        effect: &MiddlewareEffect,
    ) -> bool {
        self.uid == state.uid
            && self.resource_version == state.resource_version
            && self.effect == *effect
    }
}

/// The trusted adapter owns all I/O, capability checks and authority checks.
/// `compare_and_set` must use the exact previous UID/resourceVersion, verify
/// live authority, and atomically persist the full state. A CAS failure may be
/// ambiguous; it must return an error and never cause an automatic effect retry.
#[async_trait]
pub(crate) trait MiddlewareHost: Send {
    async fn load(&mut self) -> Result<Versioned<MiddlewareState>, DriverError>;
    async fn compare_and_set(
        &mut self,
        previous: &Versioned<MiddlewareState>,
        next: MiddlewareState,
    ) -> Result<Versioned<MiddlewareState>, DriverError>;
    /// Check safe Service initialization, live authority and all other host
    /// preconditions before any journal advance, readiness read, or effect.
    async fn preflight(&mut self, state: &Versioned<MiddlewareState>) -> Result<(), DriverError>;
    /// Check the *current* variant against its recorded UID/generation,
    /// revision and replica count. False leaves the intent Prepared.
    async fn ready(
        &mut self,
        state: &Versioned<MiddlewareState>,
        effect: &MiddlewareEffect,
    ) -> Result<bool, DriverError>;
    /// Called only after Dispatched has been durably CAS-persisted. The host
    /// must revalidate current authority and effect-specific preconditions and
    /// use conditional Kubernetes writes / the shared checked fetch pipeline.
    async fn execute(
        &mut self,
        state: &Versioned<MiddlewareState>,
        effect: &MiddlewareEffect,
        ticket: DispatchTicket,
    ) -> Result<EffectResult, DriverError>;
}

/// Clock values must come from an OS monotonic clock and UTC wall clock. A
/// missing, backward, or invalid reading keeps a timer pending.
pub(crate) trait MiddlewareClock: Sync {
    fn wall_millis(&self) -> Option<u64>;
    fn monotonic_millis(&self) -> Option<u64>;
}

pub(crate) struct SystemMiddlewareClock {
    origin: Instant,
}

impl SystemMiddlewareClock {
    pub(crate) fn new() -> Self {
        Self {
            origin: Instant::now(),
        }
    }
}

impl MiddlewareClock for SystemMiddlewareClock {
    fn wall_millis(&self) -> Option<u64> {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis();
        u64::try_from(millis)
            .ok()
            .filter(|value| *value <= workflow::MAX_TIMESTAMP_MILLIS)
    }

    fn monotonic_millis(&self) -> Option<u64> {
        u64::try_from(self.origin.elapsed().as_millis()).ok()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DriverProgress {
    /// A durable transition was made; a fresh replay may advance again.
    Advanced,
    /// Readiness or a conservative timer has not yet completed.
    Waiting,
    Succeeded,
    Failed,
    Blocked,
}

struct Dwell {
    index: u32,
    millis: u64,
    deadline_millis: u64,
    started_monotonic_millis: u64,
    last_monotonic_millis: u64,
}

/// Reuse the same instance and clock between calls. Constructing a new driver
/// conservatively requires a full fresh monotonic dwell for a pending timer.
pub(crate) struct MiddlewareDriver {
    identity: RunIdentity,
    bundle: String,
    export: String,
    context: MiddlewareContext,
    limits: Limits,
    dwell: Option<Dwell>,
}

impl MiddlewareDriver {
    pub(crate) const fn new(
        identity: RunIdentity,
        bundle: String,
        export: String,
        context: MiddlewareContext,
        limits: Limits,
    ) -> Self {
        Self {
            identity,
            bundle,
            export,
            context,
            limits,
            dwell: None,
        }
    }

    /// Load, replay and complete at most one captured effect. The host must
    /// verify authority for every checkpoint and external operation.
    pub(crate) async fn advance<H: MiddlewareHost, C: MiddlewareClock>(
        &mut self,
        host: &mut H,
        clock: &C,
    ) -> Result<DriverProgress, DriverError> {
        let current = host.load().await?;
        self.validate_state(&current)?;
        host.preflight(&current).await?;
        let Some(bytes) = current.value.journal.as_ref() else {
            if current.value.last_successful_revision.as_ref()
                == Some(&self.identity.desired_revision)
            {
                return Ok(DriverProgress::Succeeded);
            }
            let journal =
                Journal::new(self.identity.clone()).map_err(|_| DriverError::InvalidState)?;
            self.persist_journal(host, &current, &journal, None).await?;
            return Ok(DriverProgress::Advanced);
        };
        let journal = Journal::from_bytes(bytes.as_bytes(), &self.identity)
            .map_err(|_| DriverError::InvalidState)?;
        match journal.status() {
            RunStatus::Succeeded => return Ok(DriverProgress::Succeeded),
            RunStatus::Failed => return Ok(DriverProgress::Failed),
            RunStatus::Blocked => return Ok(DriverProgress::Blocked),
            RunStatus::Running => {}
        }
        let bundle = self.bundle.clone();
        let export = self.export.clone();
        let context = self.context.clone();
        let limits = self.limits;
        let snapshot = journal.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            invoke_middleware_with_watchdog(MiddlewareInvocation {
                bundle: &bundle,
                export: &export,
                context,
                journal: snapshot,
                limits,
            })
        })
        .await
        .map_err(|_| DriverError::Engine)?
        .map_err(|_| DriverError::Engine)?;
        match outcome {
            MiddlewareOutcome::Finished(next) => {
                next.validate_successor(&journal)
                    .map_err(|_| DriverError::InvalidState)?;
                let status = next.status();
                let revision = (status == RunStatus::Succeeded)
                    .then(|| self.identity.desired_revision.clone());
                self.persist_journal(host, &current, &next, revision)
                    .await?;
                match status {
                    RunStatus::Succeeded => Ok(DriverProgress::Succeeded),
                    RunStatus::Failed => Ok(DriverProgress::Failed),
                    _ => Err(DriverError::InvalidState),
                }
            }
            MiddlewareOutcome::Command(command) => {
                self.advance_effect(host, clock, current, journal, command)
                    .await
            }
        }
    }

    fn validate_state(&self, state: &Versioned<MiddlewareState>) -> Result<(), DriverError> {
        let binding = &state.value.binding;
        if state.uid.is_empty()
            || state.resource_version.is_empty()
            || state.value.middleware_id != self.identity.middleware_id
            || state.value.generation_desired_revision != self.identity.desired_revision
            || binding.cluster_binding != self.identity.cluster_binding
            || binding.domain_id != self.identity.domain_id
            || binding.generation_id != self.identity.generation_id
        {
            return Err(DriverError::InvalidState);
        }
        Ok(())
    }

    async fn persist_journal<H: MiddlewareHost>(
        &self,
        host: &mut H,
        current: &Versioned<MiddlewareState>,
        journal: &Journal,
        successful_revision: Option<String>,
    ) -> Result<Versioned<MiddlewareState>, DriverError> {
        let mut next = current.value.clone();
        next.journal = Some(
            String::from_utf8(journal.to_bytes().map_err(|_| DriverError::InvalidState)?)
                .map_err(|_| DriverError::InvalidState)?,
        );
        if let Some(revision) = successful_revision {
            next.last_successful_revision = Some(revision);
        }
        checked_cas(host, current, next).await
    }

    async fn advance_effect<H: MiddlewareHost, C: MiddlewareClock>(
        &mut self,
        host: &mut H,
        clock: &C,
        current: Versioned<MiddlewareState>,
        journal: Journal,
        command: engine::MiddlewareCommand,
    ) -> Result<DriverProgress, DriverError> {
        let engine::MiddlewareCommand {
            index,
            effect,
            progress,
        } = command;
        if let MiddlewareEffect::Sleep { millis } = effect {
            return self
                .advance_timer(host, clock, &current, &journal, (index, millis, progress))
                .await;
        }
        let args = effect.arguments().map_err(|_| DriverError::InvalidState)?;
        let operation = effect.operation();
        match progress {
            MiddlewareProgress::New => {
                let next = journal
                    .prepare_call(journal.revision(), index, operation, &args)
                    .map_err(|_| DriverError::InvalidState)?;
                self.persist_journal(host, &current, &next, None).await?;
                Ok(DriverProgress::Advanced)
            }
            MiddlewareProgress::Prepared => {
                if matches!(effect, MiddlewareEffect::Ready { .. })
                    && !host.ready(&current, &effect).await?
                {
                    return Ok(DriverProgress::Waiting);
                }
                let dispatched = journal
                    .dispatch_call(journal.revision(), index, operation, &args)
                    .map_err(|_| DriverError::InvalidState)?;
                let committed = self
                    .persist_journal(host, &current, &dispatched, None)
                    .await?;
                host.preflight(&committed).await?;
                let result = if matches!(effect, MiddlewareEffect::Ready { .. }) {
                    EffectResult::Success {
                        value: MiddlewareSuccess::Unit,
                        delta: EffectDelta::None,
                    }
                } else {
                    let ticket = DispatchTicket {
                        uid: committed.uid.clone(),
                        resource_version: committed.resource_version.clone(),
                        effect: effect.clone(),
                    };
                    host.execute(&committed, &effect, ticket)
                        .await
                        .unwrap_or(EffectResult::Unknown)
                };
                self.finish_effect(
                    host,
                    &committed,
                    &dispatched,
                    (index, &effect),
                    &args,
                    result,
                )
                .await
            }
            MiddlewareProgress::Dispatched => {
                // A different live executor may own this dispatch. An observer
                // must not poison its checkpoint or repeat its effect.
                Ok(DriverProgress::Blocked)
            }
            MiddlewareProgress::Unknown => Ok(DriverProgress::Blocked),
            MiddlewareProgress::Waiting { .. } => Err(DriverError::InvalidState),
        }
    }

    async fn finish_effect<H: MiddlewareHost>(
        &self,
        host: &mut H,
        current: &Versioned<MiddlewareState>,
        journal: &Journal,
        call: (u32, &MiddlewareEffect),
        args: &[u8],
        result: EffectResult,
    ) -> Result<DriverProgress, DriverError> {
        let (index, effect) = call;
        let operation = effect.operation();
        let (outcome, delta, successful) = match result {
            EffectResult::Unknown => {
                let next = journal
                    .mark_unknown(journal.revision(), index, operation, args)
                    .map_err(|_| DriverError::InvalidState)?;
                self.persist_journal(host, current, &next, None).await?;
                return Ok(DriverProgress::Blocked);
            }
            EffectResult::Failure { code } => {
                if code.is_empty()
                    || code.len() > 64
                    || !code.bytes().all(|byte| {
                        byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_'
                    })
                {
                    return Err(DriverError::InvalidResult);
                }
                (
                    EffectOutcome::Failure(code.into_bytes()),
                    EffectDelta::None,
                    false,
                )
            }
            EffectResult::Success { value, delta } => {
                if let MiddlewareSuccess::Applied {
                    variant_id,
                    uid,
                    generation,
                    replicas,
                    revision,
                } = &value
                {
                    let EffectDelta::Applied(receipt) = &delta else {
                        return Err(DriverError::InvalidResult);
                    };
                    if receipt.variant_id != *variant_id
                        || receipt.uid != *uid
                        || receipt.generation != *generation
                        || receipt.replicas != *replicas
                        || receipt.revision != *revision
                    {
                        return Err(DriverError::InvalidResult);
                    }
                }
                (
                    value
                        .outcome_for(effect)
                        .map_err(|_| DriverError::InvalidResult)?,
                    delta,
                    true,
                )
            }
        };
        let completed = journal
            .complete_call(journal.revision(), index, operation, args, outcome)
            .map_err(|_| DriverError::InvalidState)?;
        let mut next = current.value.clone();
        if successful {
            apply_delta(
                &mut next,
                effect,
                delta,
                &self.identity,
                self.context.target_replicas,
            )?;
        }
        next.journal = Some(
            String::from_utf8(
                completed
                    .to_bytes()
                    .map_err(|_| DriverError::InvalidState)?,
            )
            .map_err(|_| DriverError::InvalidState)?,
        );
        checked_cas(host, current, next).await?;
        Ok(DriverProgress::Advanced)
    }

    async fn advance_timer<H: MiddlewareHost, C: MiddlewareClock>(
        &mut self,
        host: &mut H,
        clock: &C,
        current: &Versioned<MiddlewareState>,
        journal: &Journal,
        timer: (u32, u64, MiddlewareProgress),
    ) -> Result<DriverProgress, DriverError> {
        let (index, millis, progress) = timer;
        match progress {
            MiddlewareProgress::New => {
                let Some(now) = clock.wall_millis() else {
                    return Ok(DriverProgress::Waiting);
                };
                let next = journal
                    .start_timer(journal.revision(), index, millis, now)
                    .map_err(|_| DriverError::InvalidState)?;
                self.persist_journal(host, current, &next, None).await?;
                self.dwell = None;
                Ok(DriverProgress::Advanced)
            }
            MiddlewareProgress::Waiting { deadline_millis } => {
                let Some(now) = clock.monotonic_millis() else {
                    self.dwell = None;
                    return Ok(DriverProgress::Waiting);
                };
                let dwell = self.dwell.get_or_insert(Dwell {
                    index,
                    millis,
                    deadline_millis,
                    started_monotonic_millis: now,
                    last_monotonic_millis: now,
                });
                if dwell.index != index
                    || dwell.millis != millis
                    || dwell.deadline_millis != deadline_millis
                    || now < dwell.last_monotonic_millis
                {
                    *dwell = Dwell {
                        index,
                        millis,
                        deadline_millis,
                        started_monotonic_millis: now,
                        last_monotonic_millis: now,
                    };
                    return Ok(DriverProgress::Waiting);
                }
                dwell.last_monotonic_millis = now;
                let Some(wall) = clock.wall_millis() else {
                    return Ok(DriverProgress::Waiting);
                };
                if wall < deadline_millis || now - dwell.started_monotonic_millis < millis {
                    return Ok(DriverProgress::Waiting);
                }
                let next = journal
                    .complete_timer(journal.revision(), index, millis, wall)
                    .map_err(|_| DriverError::InvalidState)?;
                self.persist_journal(host, current, &next, None).await?;
                self.dwell = None;
                Ok(DriverProgress::Advanced)
            }
            _ => Err(DriverError::InvalidState),
        }
    }
}

async fn checked_cas<H: MiddlewareHost>(
    host: &mut H,
    previous: &Versioned<MiddlewareState>,
    next: MiddlewareState,
) -> Result<Versioned<MiddlewareState>, DriverError> {
    let saved = host.compare_and_set(previous, next.clone()).await?;
    if saved.uid != previous.uid
        || saved.resource_version.is_empty()
        || saved.resource_version == previous.resource_version
        || saved.value != next
    {
        return Err(DriverError::Host);
    }
    Ok(saved)
}

fn apply_delta(
    state: &mut MiddlewareState,
    effect: &MiddlewareEffect,
    delta: EffectDelta,
    identity: &RunIdentity,
    desired_replicas: u32,
) -> Result<(), DriverError> {
    match (effect, delta) {
        (
            MiddlewareEffect::Apply {
                variant_id,
                replicas,
            },
            EffectDelta::Applied(applied),
        ) if applied.variant_id == *variant_id
            && applied.revision == identity.desired_revision
            && applied.replicas == replicas.unwrap_or(desired_replicas)
            && !applied.uid.is_empty()
            && applied.uid.len() <= 128
            && applied.generation > 0 =>
        {
            state.applied.retain(|item| item.variant_id != *variant_id);
            state.applied.push(applied);
            state
                .applied
                .sort_by(|a, b| a.variant_id.cmp(&b.variant_id));
            Ok(())
        }
        (
            MiddlewareEffect::ServiceRoute {
                service_id,
                variant_id,
            },
            EffectDelta::Route(route),
        ) if route.service_id == *service_id
            && route.target_resource_id.as_ref() == Some(variant_id) =>
        {
            let Some(existing) = state
                .selectors
                .iter_mut()
                .find(|item| item.service_id == *service_id)
            else {
                return Err(DriverError::InvalidResult);
            };
            *existing = route;
            Ok(())
        }
        (
            MiddlewareEffect::Ready { .. }
            | MiddlewareEffect::ServiceTarget { .. }
            | MiddlewareEffect::Fetch { .. },
            EffectDelta::None,
        ) => Ok(()),
        _ => Err(DriverError::InvalidResult),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::{MiddlewareOrigin, MiddlewareVariant};
    use sha2::{Digest, Sha256};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    struct FakeClock {
        wall: AtomicU64,
        monotonic: AtomicU64,
    }
    impl MiddlewareClock for FakeClock {
        fn wall_millis(&self) -> Option<u64> {
            Some(self.wall.load(Ordering::Relaxed))
        }
        fn monotonic_millis(&self) -> Option<u64> {
            Some(self.monotonic.load(Ordering::Relaxed))
        }
    }
    impl FakeClock {
        fn new() -> Self {
            Self {
                wall: AtomicU64::new(1000),
                monotonic: AtomicU64::new(0),
            }
        }
        fn set(&self, wall: u64, monotonic: u64) {
            self.wall.store(wall, Ordering::Relaxed);
            self.monotonic.store(monotonic, Ordering::Relaxed);
        }
    }

    #[derive(Clone, Copy)]
    enum Execution {
        Normal,
        Failed,
        Unknown,
        WrongReceipt,
    }

    struct MemoryHost {
        current: Versioned<MiddlewareState>,
        identity: RunIdentity,
        authority: bool,
        ready: bool,
        execution: Execution,
        executions: usize,
        cas_calls: usize,
        fail_cas_at: Option<usize>,
        commit_before_error: bool,
    }
    impl MemoryHost {
        fn journal(&self) -> TestResult<Journal> {
            let bytes = self.current.value.journal.as_ref().ok_or("no journal")?;
            Ok(Journal::from_bytes(bytes.as_bytes(), &self.identity)?)
        }
    }

    #[async_trait]
    impl MiddlewareHost for MemoryHost {
        async fn load(&mut self) -> Result<Versioned<MiddlewareState>, DriverError> {
            Ok(self.current.clone())
        }
        async fn compare_and_set(
            &mut self,
            previous: &Versioned<MiddlewareState>,
            next: MiddlewareState,
        ) -> Result<Versioned<MiddlewareState>, DriverError> {
            if previous.resource_version != self.current.resource_version
                || previous.uid != self.current.uid
                || previous.value != self.current.value
            {
                return Err(DriverError::Host);
            }
            if let (Some(old), Some(new)) = (&previous.value.journal, &next.journal) {
                let old = Journal::from_bytes(old.as_bytes(), &self.identity)
                    .map_err(|_| DriverError::Host)?;
                let new = Journal::from_bytes(new.as_bytes(), &self.identity)
                    .map_err(|_| DriverError::Host)?;
                new.validate_successor(&old)
                    .map_err(|_| DriverError::Host)?;
            }
            self.cas_calls += 1;
            if self.fail_cas_at == Some(self.cas_calls) && !self.commit_before_error {
                return Err(DriverError::Host);
            }
            self.current.value = next;
            self.current.resource_version = self.cas_calls.to_string();
            if self.fail_cas_at == Some(self.cas_calls) {
                return Err(DriverError::Host);
            }
            Ok(self.current.clone())
        }
        async fn preflight(&mut self, _: &Versioned<MiddlewareState>) -> Result<(), DriverError> {
            if self.authority {
                Ok(())
            } else {
                Err(DriverError::Host)
            }
        }
        async fn ready(
            &mut self,
            _: &Versioned<MiddlewareState>,
            effect: &MiddlewareEffect,
        ) -> Result<bool, DriverError> {
            if !matches!(effect, MiddlewareEffect::Ready { .. }) {
                return Err(DriverError::Host);
            }
            Ok(self.ready)
        }
        async fn execute(
            &mut self,
            state: &Versioned<MiddlewareState>,
            effect: &MiddlewareEffect,
            ticket: DispatchTicket,
        ) -> Result<EffectResult, DriverError> {
            if state.resource_version != self.current.resource_version
                || !ticket.authorizes(state, effect)
            {
                return Err(DriverError::Host);
            }
            let journal = self.journal().map_err(|_| DriverError::Host)?;
            let args = effect.arguments().map_err(|_| DriverError::Host)?;
            let index = u32::try_from(
                journal
                    .effect_count()
                    .checked_sub(1)
                    .ok_or(DriverError::Host)?,
            )
            .map_err(|_| DriverError::Host)?;
            if journal.call_status(index, effect.operation(), &args)
                != Ok(workflow::CallStatus::Dispatched)
            {
                return Err(DriverError::Host);
            }
            self.executions += 1;
            match self.execution {
                Execution::Failed => Ok(EffectResult::Failure {
                    code: "CHECK_FAILED".into(),
                }),
                Execution::Unknown => Ok(EffectResult::Unknown),
                Execution::WrongReceipt => Ok(EffectResult::Success {
                    value: MiddlewareSuccess::Applied {
                        variant_id: "api-blue".into(),
                        uid: "different-uid".into(),
                        generation: 7,
                        replicas: 1,
                        revision: self.identity.desired_revision.clone(),
                    },
                    delta: EffectDelta::Applied(MiddlewareApplied {
                        variant_id: "api-blue".into(),
                        uid: "uid-1".into(),
                        generation: 7,
                        replicas: 1,
                        revision: self.identity.desired_revision.clone(),
                    }),
                }),
                Execution::Normal => match effect {
                    MiddlewareEffect::Apply {
                        variant_id,
                        replicas,
                    } => Ok(EffectResult::Success {
                        value: MiddlewareSuccess::Applied {
                            variant_id: variant_id.clone(),
                            uid: "uid-1".into(),
                            generation: 7,
                            replicas: replicas.unwrap_or(3),
                            revision: self.identity.desired_revision.clone(),
                        },
                        delta: EffectDelta::Applied(MiddlewareApplied {
                            variant_id: variant_id.clone(),
                            uid: "uid-1".into(),
                            generation: 7,
                            replicas: replicas.unwrap_or(3),
                            revision: self.identity.desired_revision.clone(),
                        }),
                    }),
                    MiddlewareEffect::ServiceRoute {
                        service_id,
                        variant_id,
                    } => Ok(EffectResult::Success {
                        value: MiddlewareSuccess::Unit,
                        delta: EffectDelta::Route(MiddlewareSelector {
                            service_id: service_id.clone(),
                            target_resource_id: Some(variant_id.clone()),
                        }),
                    }),
                    MiddlewareEffect::Fetch { .. } => Ok(EffectResult::Success {
                        value: MiddlewareSuccess::Fetch {
                            status: 200,
                            body: "{}".into(),
                        },
                        delta: EffectDelta::None,
                    }),
                    _ => Err(DriverError::Host),
                },
            }
        }
    }

    fn setup(bundle: &str) -> TestResult<(MiddlewareDriver, MemoryHost, FakeClock)> {
        let revision = format!("sha256:{}", "3".repeat(64));
        let context = MiddlewareContext {
            target_replicas: 3,
            variants: vec![MiddlewareVariant {
                key: "blue".into(),
                id: "api-blue".into(),
                name: "api-blue".into(),
                revision: revision.clone(),
            }],
            service_reads: vec!["frontend".into()],
            services: vec!["frontend".into()],
            config: serde_json::json!({"service":{"$resource":"frontend"},"url":"https://metrics.example.com"}),
            egress: vec![MiddlewareOrigin {
                host: "metrics.example.com".into(),
                port: 443,
            }],
        };
        let identity = RunIdentity {
            cluster_binding: "cluster-a".into(),
            domain_id: "catalog".into(),
            middleware_id: "api-middleware".into(),
            target_id: "api".into(),
            run_id: "run-42".into(),
            generation_id: "generation-3".into(),
            bundle_sha256: format!("{:x}", Sha256::digest(bundle.as_bytes())),
            config_digest: context.digest()?,
            desired_revision: revision,
        };
        let state = MiddlewareState {
            schema_version: "apsides.dev/middleware-state/v1".into(),
            binding: platform::RuntimeBinding {
                cluster_binding: identity.cluster_binding.clone(),
                domain_id: identity.domain_id.clone(),
                generation_id: identity.generation_id.clone(),
                build_digest: "build".into(),
                ir_digest: "ir".into(),
                policy_digest: "policy".into(),
                capability_digest: "capability".into(),
                service_account_name: "controller".into(),
                controller_image: "image".into(),
                max_handler_heap_bytes: 0,
            },
            middleware_id: identity.middleware_id.clone(),
            generation_desired_revision: identity.desired_revision.clone(),
            journal: None,
            selectors: vec![MiddlewareSelector {
                service_id: "frontend".into(),
                target_resource_id: None,
            }],
            applied: vec![],
            last_successful_revision: None,
        };
        let limits = Limits {
            timeout: Duration::from_secs(5),
            max_heap_bytes: 64 * 1024 * 1024,
            max_array_buffer_bytes: 16 * 1024 * 1024,
            max_fetch_bytes_total: 0,
            max_concurrent_fetches: 0,
        };
        let driver = MiddlewareDriver::new(
            identity.clone(),
            bundle.into(),
            "rollout".into(),
            context,
            limits,
        );
        let host = MemoryHost {
            current: Versioned {
                value: state,
                uid: "state-uid".into(),
                resource_version: "initial".into(),
            },
            identity,
            authority: true,
            ready: false,
            execution: Execution::Normal,
            executions: 0,
            cas_calls: 0,
            fail_cas_at: None,
            commit_before_error: false,
        };
        Ok((driver, host, FakeClock::new()))
    }

    #[tokio::test]
    #[allow(
        clippy::too_many_lines,
        reason = "covers the full persisted rollout sequence"
    )]
    async fn apply_ready_timer_route_and_success_are_checkpointed() -> TestResult {
        let bundle = r"export async function rollout(ctx) {
            const [blue] = ctx.target.variants('blue');
            await blue.apply({replicas: 1});
            await blue.ready();
            await ctx.sleep(20);
            await ctx.resource(ctx.config.service).routeTo(blue);
        }";
        let (mut driver, mut host, clock) = setup(bundle)?;
        assert_eq!(
            driver.advance(&mut host, &clock).await?,
            DriverProgress::Advanced
        ); // journal
        assert_eq!(
            driver.advance(&mut host, &clock).await?,
            DriverProgress::Advanced
        ); // prepare apply
        assert_eq!(
            driver.advance(&mut host, &clock).await?,
            DriverProgress::Advanced
        ); // dispatch/complete apply
        assert_eq!(host.current.value.applied[0].replicas, 1);
        assert_eq!(host.executions, 1);
        assert_eq!(
            driver.advance(&mut host, &clock).await?,
            DriverProgress::Advanced
        ); // prepare ready
        assert_eq!(
            driver.advance(&mut host, &clock).await?,
            DriverProgress::Waiting
        );
        host.ready = true;
        assert_eq!(
            driver.advance(&mut host, &clock).await?,
            DriverProgress::Advanced
        );
        assert_eq!(
            driver.advance(&mut host, &clock).await?,
            DriverProgress::Advanced
        ); // start timer
        assert_eq!(
            driver.advance(&mut host, &clock).await?,
            DriverProgress::Waiting
        );
        clock.set(50_000, 19); // forward wall jump is not sufficient
        assert_eq!(
            driver.advance(&mut host, &clock).await?,
            DriverProgress::Waiting
        );
        let mut restarted = MiddlewareDriver::new(
            driver.identity.clone(),
            driver.bundle.clone(),
            driver.export.clone(),
            driver.context.clone(),
            driver.limits,
        );
        assert_eq!(
            restarted.advance(&mut host, &clock).await?,
            DriverProgress::Waiting
        );
        clock.set(50_000, 38);
        assert_eq!(
            restarted.advance(&mut host, &clock).await?,
            DriverProgress::Waiting
        );
        clock.set(50_000, 30); // backward monotonic reading resets the dwell
        assert_eq!(
            restarted.advance(&mut host, &clock).await?,
            DriverProgress::Waiting
        );
        clock.set(50_000, 49);
        assert_eq!(
            restarted.advance(&mut host, &clock).await?,
            DriverProgress::Waiting
        );
        clock.set(1019, 50); // full monotonic dwell but wall deadline has not passed
        assert_eq!(
            restarted.advance(&mut host, &clock).await?,
            DriverProgress::Waiting
        );
        clock.set(1020, 50);
        assert_eq!(
            restarted.advance(&mut host, &clock).await?,
            DriverProgress::Advanced
        );
        assert_eq!(
            restarted.advance(&mut host, &clock).await?,
            DriverProgress::Advanced
        ); // prepare route
        assert_eq!(
            restarted.advance(&mut host, &clock).await?,
            DriverProgress::Advanced
        ); // route and atomic overlay
        assert_eq!(
            host.current.value.selectors[0]
                .target_resource_id
                .as_deref(),
            Some("api-blue")
        );
        assert_eq!(host.current.value.last_successful_revision, None);
        assert_eq!(
            restarted.advance(&mut host, &clock).await?,
            DriverProgress::Succeeded
        );
        assert_eq!(
            host.current.value.last_successful_revision.as_ref(),
            Some(&host.identity.desired_revision)
        );
        assert_eq!(host.journal()?.status(), RunStatus::Succeeded);
        assert_eq!(host.executions, 2);
        Ok(())
    }

    #[tokio::test]
    async fn crash_after_dispatch_never_retries_or_poisons_a_live_dispatch() -> TestResult {
        let bundle = "export async function rollout(ctx) { const [blue] = ctx.target.variants('blue'); await blue.apply({replicas: 1}); }";
        let (mut driver, mut host, clock) = setup(bundle)?;
        assert_eq!(
            driver.advance(&mut host, &clock).await?,
            DriverProgress::Advanced
        );
        assert_eq!(
            driver.advance(&mut host, &clock).await?,
            DriverProgress::Advanced
        );
        host.fail_cas_at = Some(3);
        host.commit_before_error = true;
        assert_eq!(
            driver.advance(&mut host, &clock).await,
            Err(DriverError::Host)
        );
        assert_eq!(host.executions, 0);
        let before = host.current.value.journal.clone();
        let mut restarted = MiddlewareDriver::new(
            driver.identity.clone(),
            driver.bundle.clone(),
            driver.export.clone(),
            driver.context.clone(),
            driver.limits,
        );
        assert_eq!(
            restarted.advance(&mut host, &clock).await?,
            DriverProgress::Blocked
        );
        assert_eq!(host.current.value.journal, before);
        assert_eq!(host.journal()?.status(), RunStatus::Running);
        assert_eq!(host.executions, 0);
        Ok(())
    }

    #[tokio::test]
    async fn completed_external_effect_with_lost_checkpoint_is_not_repeated() -> TestResult {
        let bundle = "export async function rollout(ctx) { const [blue] = ctx.target.variants('blue'); await blue.apply({replicas: 1}); }";
        let (mut driver, mut host, clock) = setup(bundle)?;
        driver.advance(&mut host, &clock).await?;
        driver.advance(&mut host, &clock).await?;
        host.fail_cas_at = Some(4); // the effect succeeded; completion CAS fails
        assert_eq!(
            driver.advance(&mut host, &clock).await,
            Err(DriverError::Host)
        );
        assert_eq!(host.executions, 1);
        assert!(host.current.value.applied.is_empty());
        assert_eq!(
            driver.advance(&mut host, &clock).await?,
            DriverProgress::Blocked
        );
        assert_eq!(host.executions, 1);
        Ok(())
    }

    #[tokio::test]
    async fn applied_outcome_must_equal_the_atomic_receipt() -> TestResult {
        let bundle = "export async function rollout(ctx) { const [blue] = ctx.target.variants('blue'); await blue.apply({replicas: 1}); }";
        let (mut driver, mut host, clock) = setup(bundle)?;
        host.execution = Execution::WrongReceipt;
        driver.advance(&mut host, &clock).await?;
        driver.advance(&mut host, &clock).await?;
        assert_eq!(
            driver.advance(&mut host, &clock).await,
            Err(DriverError::InvalidResult)
        );
        assert!(host.current.value.applied.is_empty());
        assert_eq!(
            driver.advance(&mut host, &clock).await?,
            DriverProgress::Blocked
        );
        Ok(())
    }

    #[tokio::test]
    async fn previously_successful_revision_does_not_start_a_new_run() -> TestResult {
        let bundle = "export async function rollout(ctx) { const [blue] = ctx.target.variants('blue'); await blue.apply({replicas: 1}); }";
        let (mut driver, mut host, clock) = setup(bundle)?;
        host.current.value.last_successful_revision = Some(host.identity.desired_revision.clone());
        assert_eq!(
            driver.advance(&mut host, &clock).await?,
            DriverProgress::Succeeded
        );
        assert!(host.current.value.journal.is_none());
        assert_eq!(host.cas_calls, 0);
        assert_eq!(host.executions, 0);
        Ok(())
    }

    #[test]
    fn successful_effect_deltas_must_match_the_captured_effect() -> TestResult {
        let (driver, host, _) = setup("export async function rollout() {}")?;
        let mut state = host.current.value;
        let apply = MiddlewareEffect::Apply {
            variant_id: "api-blue".into(),
            replicas: Some(1),
        };
        let applied = MiddlewareApplied {
            variant_id: "api-blue".into(),
            uid: "uid".into(),
            generation: 1,
            replicas: 1,
            revision: driver.identity.desired_revision.clone(),
        };
        assert!(apply_delta(&mut state, &apply, EffectDelta::None, &driver.identity, 3).is_err());
        let mut bad = applied.clone();
        bad.replicas = 2;
        assert!(
            apply_delta(
                &mut state,
                &apply,
                EffectDelta::Applied(bad),
                &driver.identity,
                3
            )
            .is_err()
        );
        let mut bad = applied.clone();
        bad.variant_id = "api-green".into();
        assert!(
            apply_delta(
                &mut state,
                &apply,
                EffectDelta::Applied(bad),
                &driver.identity,
                3
            )
            .is_err()
        );
        apply_delta(
            &mut state,
            &apply,
            EffectDelta::Applied(applied),
            &driver.identity,
            3,
        )?;
        let route = MiddlewareEffect::ServiceRoute {
            service_id: "frontend".into(),
            variant_id: "api-blue".into(),
        };
        assert!(apply_delta(&mut state, &route, EffectDelta::None, &driver.identity, 3).is_err());
        let wrong = MiddlewareSelector {
            service_id: "frontend".into(),
            target_resource_id: Some("api-green".into()),
        };
        assert!(
            apply_delta(
                &mut state,
                &route,
                EffectDelta::Route(wrong),
                &driver.identity,
                3
            )
            .is_err()
        );
        assert_eq!(state.selectors[0].target_resource_id, None);
        Ok(())
    }

    #[tokio::test]
    async fn concurrent_observer_does_not_interfere_with_dispatch_winner() -> TestResult {
        use std::sync::Arc;
        use tokio::sync::{Mutex, Notify};

        struct SharedHost {
            inner: Arc<Mutex<MemoryHost>>,
            entered: Arc<Notify>,
            release: Arc<Notify>,
        }
        #[async_trait]
        impl MiddlewareHost for SharedHost {
            async fn load(&mut self) -> Result<Versioned<MiddlewareState>, DriverError> {
                self.inner.lock().await.load().await
            }
            async fn compare_and_set(
                &mut self,
                previous: &Versioned<MiddlewareState>,
                next: MiddlewareState,
            ) -> Result<Versioned<MiddlewareState>, DriverError> {
                self.inner
                    .lock()
                    .await
                    .compare_and_set(previous, next)
                    .await
            }
            async fn preflight(
                &mut self,
                state: &Versioned<MiddlewareState>,
            ) -> Result<(), DriverError> {
                self.inner.lock().await.preflight(state).await
            }
            async fn ready(
                &mut self,
                state: &Versioned<MiddlewareState>,
                effect: &MiddlewareEffect,
            ) -> Result<bool, DriverError> {
                self.inner.lock().await.ready(state, effect).await
            }
            async fn execute(
                &mut self,
                state: &Versioned<MiddlewareState>,
                effect: &MiddlewareEffect,
                ticket: DispatchTicket,
            ) -> Result<EffectResult, DriverError> {
                self.entered.notify_one();
                self.release.notified().await;
                self.inner.lock().await.execute(state, effect, ticket).await
            }
        }

        let bundle = "export async function rollout(ctx) { const [blue] = ctx.target.variants('blue'); await blue.apply({replicas: 1}); }";
        let (mut winner, host, _) = setup(bundle)?;
        let mut observer = MiddlewareDriver::new(
            winner.identity.clone(),
            winner.bundle.clone(),
            winner.export.clone(),
            winner.context.clone(),
            winner.limits,
        );
        let inner = Arc::new(Mutex::new(host));
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let make_host = || SharedHost {
            inner: Arc::clone(&inner),
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
        };
        let mut first_host = make_host();
        let mut second_host = make_host();
        let clock = SystemMiddlewareClock::new();
        assert_eq!(
            winner.advance(&mut first_host, &clock).await?,
            DriverProgress::Advanced
        );
        assert_eq!(
            winner.advance(&mut first_host, &clock).await?,
            DriverProgress::Advanced
        );
        let task = tokio::spawn(async move { winner.advance(&mut first_host, &clock).await });
        entered.notified().await;
        let before = inner.lock().await.current.value.journal.clone();
        let observer_clock = SystemMiddlewareClock::new();
        assert_eq!(
            observer.advance(&mut second_host, &observer_clock).await?,
            DriverProgress::Blocked
        );
        assert_eq!(inner.lock().await.current.value.journal, before);
        release.notify_one();
        assert_eq!(task.await??, DriverProgress::Advanced);
        assert_eq!(inner.lock().await.executions, 1);
        assert_eq!(
            observer.advance(&mut second_host, &observer_clock).await?,
            DriverProgress::Succeeded
        );
        Ok(())
    }

    #[tokio::test]
    async fn uncertain_host_result_blocks_and_known_failure_is_replayed() -> TestResult {
        let bundle = "export async function rollout(ctx) { await ctx.fetch(ctx.config.url); }";
        let (mut driver, mut host, clock) = setup(bundle)?;
        host.execution = Execution::Unknown;
        driver.advance(&mut host, &clock).await?;
        driver.advance(&mut host, &clock).await?;
        assert_eq!(
            driver.advance(&mut host, &clock).await?,
            DriverProgress::Blocked
        );
        assert_eq!(host.journal()?.status(), RunStatus::Blocked);
        assert_eq!(
            driver.advance(&mut host, &clock).await?,
            DriverProgress::Blocked
        );
        assert_eq!(host.executions, 1);

        let (mut driver, mut host, clock) = setup(bundle)?;
        host.execution = Execution::Failed;
        driver.advance(&mut host, &clock).await?;
        driver.advance(&mut host, &clock).await?;
        assert_eq!(
            driver.advance(&mut host, &clock).await?,
            DriverProgress::Advanced
        );
        assert_eq!(
            driver.advance(&mut host, &clock).await?,
            DriverProgress::Failed
        );
        assert_eq!(host.journal()?.status(), RunStatus::Failed);
        assert_eq!(host.current.value.last_successful_revision, None);
        assert_eq!(host.executions, 1);
        Ok(())
    }

    #[tokio::test]
    async fn missing_authority_and_cas_failure_prevent_dispatch() -> TestResult {
        let bundle = "export async function rollout(ctx) { const [blue] = ctx.target.variants('blue'); await blue.apply({replicas: 1}); }";
        let (mut driver, mut host, clock) = setup(bundle)?;
        host.authority = false;
        assert_eq!(
            driver.advance(&mut host, &clock).await,
            Err(DriverError::Host)
        );
        assert!(host.current.value.journal.is_none());
        host.authority = true;
        driver.advance(&mut host, &clock).await?;
        driver.advance(&mut host, &clock).await?;
        host.fail_cas_at = Some(3);
        assert_eq!(
            driver.advance(&mut host, &clock).await,
            Err(DriverError::Host)
        );
        assert_eq!(host.executions, 0);
        assert_eq!(host.journal()?.status(), RunStatus::Running);
        Ok(())
    }

    #[tokio::test]
    async fn mismatched_generation_revision_cannot_start_a_run() -> TestResult {
        let bundle = "export async function rollout() {}";
        let (mut driver, mut host, clock) = setup(bundle)?;
        host.current.value.generation_desired_revision = format!("sha256:{}", "4".repeat(64));
        assert_eq!(
            driver.advance(&mut host, &clock).await,
            Err(DriverError::InvalidState)
        );
        assert!(host.current.value.journal.is_none());
        assert_eq!(host.cas_calls, 0);
        Ok(())
    }
}
