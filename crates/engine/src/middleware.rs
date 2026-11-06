//! A replay-only middleware isolate. It captures effects; it never performs them.
use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap},
    fmt,
    rc::Rc,
    sync::Arc,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

use deno_core::{OpState, op2, v8};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use workflow::{CallStatus, EffectOutcome, Journal, Replay, ReplayState, TimerStatus};

use crate::{
    EgressPolicy, EgressResolver, HandlerInvocation, Limits, LogWriter, OutputSink, OutputSinkError,
};

pub(crate) const BOOTSTRAP_SCRIPT: &str = include_str!("middleware_bootstrap.js");
const MAX_BINDINGS: usize = 64;
const MAX_ORIGINS: usize = 16;
const MAX_CODE_BYTES: usize = 64;
const MAX_REPLICAS: u32 = 10_000;

/// A physical variant identity supplied by the validated native plan.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MiddlewareVariant {
    pub key: String,
    pub id: String,
    pub name: String,
    pub revision: String,
}

/// An allowed HTTPS origin. The later network adapter must enforce DNS and TLS.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MiddlewareOrigin {
    pub host: String,
    pub port: u16,
}

/// Trusted, finite context materialized into the sandbox. Its canonical digest
/// must be the journal's `config_digest`, binding every handle across replay.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MiddlewareContext {
    pub target_replicas: u32,
    pub variants: Vec<MiddlewareVariant>,
    /// Services whose current target the middleware may inspect.
    pub service_reads: Vec<String>,
    /// Writable routing subset of `service_reads`.
    pub services: Vec<String>,
    pub config: Value,
    pub egress: Vec<MiddlewareOrigin>,
}

impl MiddlewareContext {
    /// Compute the identity bound into a new workflow journal.
    ///
    /// # Errors
    /// Rejects an oversized or unserializable context.
    pub fn digest(&self) -> Result<String, MiddlewareError> {
        let bytes =
            compiler_core::canonical_bytes(self).map_err(|_| MiddlewareError::InvalidContext)?;
        if bytes.len() > compiler_core::MAX_MIDDLEWARE_CONTEXT_BYTES {
            return Err(MiddlewareError::InvalidContext);
        }
        Ok(format!("sha256:{:x}", Sha256::digest(bytes)))
    }

    fn validate(&self, journal: &Journal) -> Result<(), MiddlewareError> {
        if self.digest()? != journal.identity().config_digest
            || self.target_replicas > MAX_REPLICAS
            || self.variants.is_empty()
            || self.variants.len() > MAX_BINDINGS
            || self.service_reads.len() > MAX_BINDINGS
            || self.services.len() > MAX_BINDINGS
            || self.egress.len() > MAX_ORIGINS
        {
            return Err(MiddlewareError::InvalidContext);
        }
        let mut keys = BTreeSet::new();
        let mut ids = BTreeSet::new();
        let mut names = BTreeSet::new();
        for variant in &self.variants {
            if !valid_id(&variant.key)
                || !valid_id(&variant.id)
                || !valid_id(&variant.name)
                || variant.revision != journal.identity().desired_revision
                || !keys.insert(&variant.key)
                || !ids.insert(&variant.id)
                || !names.insert(&variant.name)
            {
                return Err(MiddlewareError::InvalidContext);
            }
        }
        let mut reads = BTreeSet::new();
        for service in &self.service_reads {
            if !valid_id(service) || !reads.insert(service) || !contains_ref(&self.config, service)
            {
                return Err(MiddlewareError::InvalidContext);
            }
        }
        let mut services = BTreeSet::new();
        for service in &self.services {
            if !reads.contains(service) || !services.insert(service) {
                return Err(MiddlewareError::InvalidContext);
            }
        }
        let mut origins = BTreeSet::new();
        for origin in &self.egress {
            if !valid_origin(origin) || !origins.insert((&origin.host, origin.port)) {
                return Err(MiddlewareError::InvalidContext);
            }
        }
        Ok(())
    }

    fn accepts(&self, effect: &MiddlewareEffect) -> bool {
        let variant = |id: &str| self.variants.iter().any(|variant| variant.id == id);
        let read_service = |id: &str| self.service_reads.iter().any(|allowed| allowed == id);
        let write_service = |id: &str| self.services.iter().any(|allowed| allowed == id);
        match effect {
            MiddlewareEffect::Apply {
                variant_id,
                replicas,
            } => variant(variant_id) && replicas.is_none_or(|value| value <= MAX_REPLICAS),
            MiddlewareEffect::Ready { variant_id } => variant(variant_id),
            MiddlewareEffect::ServiceTarget {
                service_id,
                candidates,
            } => {
                let unique: BTreeSet<_> = candidates.iter().collect();
                read_service(service_id)
                    && !candidates.is_empty()
                    && candidates.len() <= MAX_BINDINGS
                    && unique.len() == candidates.len()
                    && candidates.iter().all(|id| variant(id))
            }
            MiddlewareEffect::ServiceRoute {
                service_id,
                variant_id,
            } => write_service(service_id) && variant(variant_id),
            MiddlewareEffect::Sleep { millis } => *millis <= workflow::MAX_TIMESTAMP_MILLIS,
            MiddlewareEffect::Fetch { url } => allowed_url(url, &self.egress),
        }
    }
}

/// Bounded commands captured at the first not-yet-completed workflow step.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "op",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum MiddlewareEffect {
    Apply {
        variant_id: String,
        replicas: Option<u32>,
    },
    Ready {
        variant_id: String,
    },
    ServiceTarget {
        service_id: String,
        candidates: Vec<String>,
    },
    ServiceRoute {
        service_id: String,
        variant_id: String,
    },
    Sleep {
        millis: u64,
    },
    Fetch {
        url: String,
    },
}

impl MiddlewareEffect {
    const fn name(&self) -> &'static str {
        match self {
            Self::Apply { .. } => "variant.apply",
            Self::Ready { .. } => "variant.ready",
            Self::ServiceTarget { .. } => "service.target",
            Self::ServiceRoute { .. } => "service.route",
            Self::Sleep { .. } => "sleep",
            Self::Fetch { .. } => "fetch",
        }
    }

    /// Reconstruct the exact canonical argument bytes for workflow journal calls.
    ///
    /// # Errors
    /// Rejects an oversized or unserializable command.
    pub fn arguments(&self) -> Result<Vec<u8>, MiddlewareError> {
        let bytes =
            compiler_core::canonical_bytes(self).map_err(|_| MiddlewareError::InvalidEffect)?;
        if bytes.len() > workflow::MAX_ARGUMENT_BYTES {
            return Err(MiddlewareError::InvalidEffect);
        }
        Ok(bytes)
    }

    /// Stable journal operation name. Sleep uses the journal's timer API.
    #[must_use]
    pub const fn operation(&self) -> &'static str {
        self.name()
    }
}

impl fmt::Debug for MiddlewareEffect {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("MiddlewareEffect")
            .field(&self.name())
            .field(&"<redacted>")
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MiddlewareProgress {
    New,
    Prepared,
    Dispatched,
    Unknown,
    Waiting { deadline_millis: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MiddlewareCommand {
    pub index: u32,
    pub effect: MiddlewareEffect,
    pub progress: MiddlewareProgress,
}

/// Successful results recorded in the workflow journal.
///
/// A failed effect is recorded as `EffectOutcome::Failure` containing only a
/// bounded uppercase error code. No error text is emitted by the engine.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum MiddlewareSuccess {
    Unit,
    Applied {
        variant_id: String,
        uid: String,
        generation: i64,
        replicas: u32,
        revision: String,
    },
    Target {
        variant_id: Option<String>,
    },
    Fetch {
        status: u16,
        body: String,
    },
}

impl MiddlewareSuccess {
    /// Encode a result only if it is valid for the captured effect. The host
    /// must use this before persisting a successful call outcome.
    ///
    /// # Errors
    /// Rejects a mismatched result type, foreign target, invalid status, or an
    /// oversized result. The host must separately prove its observation is true.
    pub fn outcome_for(&self, effect: &MiddlewareEffect) -> Result<EffectOutcome, MiddlewareError> {
        let matches_effect = match (effect, self) {
            (
                MiddlewareEffect::Ready { .. } | MiddlewareEffect::ServiceRoute { .. },
                Self::Unit,
            )
            | (MiddlewareEffect::Fetch { .. }, Self::Fetch { .. }) => true,
            (
                MiddlewareEffect::Apply {
                    variant_id,
                    replicas,
                },
                Self::Applied {
                    variant_id: actual,
                    replicas: actual_replicas,
                    ..
                },
            ) => actual == variant_id && replicas.is_none_or(|count| count == *actual_replicas),
            (MiddlewareEffect::ServiceTarget { candidates, .. }, Self::Target { variant_id }) => {
                variant_id.as_ref().is_none_or(|id| candidates.contains(id))
            }
            _ => false,
        };
        if !matches_effect {
            return Err(MiddlewareError::InvalidResult);
        }
        self.outcome()
    }

    /// Encode the result for `Journal::complete_call`.
    ///
    /// # Errors
    /// Rejects an oversized result.
    pub fn outcome(&self) -> Result<EffectOutcome, MiddlewareError> {
        match self {
            Self::Applied {
                variant_id,
                uid,
                generation,
                replicas,
                revision,
            } if !valid_id(variant_id)
                || uid.is_empty()
                || uid.len() > 128
                || *generation < 1
                || *replicas > MAX_REPLICAS
                || !valid_revision(revision) =>
            {
                return Err(MiddlewareError::InvalidResult);
            }
            Self::Fetch { status, .. } if !(100..=599).contains(status) => {
                return Err(MiddlewareError::InvalidResult);
            }
            Self::Target {
                variant_id: Some(id),
            } if !valid_id(id) => {
                return Err(MiddlewareError::InvalidResult);
            }
            _ => {}
        }
        let bytes =
            compiler_core::canonical_bytes(self).map_err(|_| MiddlewareError::InvalidResult)?;
        if bytes.len() > workflow::MAX_RESULT_BYTES {
            return Err(MiddlewareError::InvalidResult);
        }
        Ok(EffectOutcome::Success(bytes))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MiddlewareError {
    #[error("middleware context is invalid or differs from its run identity")]
    InvalidContext,
    #[error("middleware bundle differs from its run identity")]
    InvalidBundle,
    #[error("middleware effect is invalid or outside its declared scope")]
    InvalidEffect,
    #[error("middleware recorded result is invalid")]
    InvalidResult,
    #[error("middleware replay was rejected")]
    ReplayRejected,
    #[error("middleware isolate failed or exceeded its limits")]
    IsolateFailed,
    #[error("middleware HTTPS fetch failed")]
    FetchFailed,
}

/// No variant in this outcome performs or persists external effects.
pub enum MiddlewareOutcome {
    Command(MiddlewareCommand),
    Finished(Journal),
}

impl fmt::Debug for MiddlewareOutcome {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Command(command) => formatter.debug_tuple("Command").field(command).finish(),
            Self::Finished(_) => formatter.write_str("Finished(<redacted journal>)"),
        }
    }
}

pub struct MiddlewareInvocation<'a> {
    pub bundle: &'a str,
    pub export: &'a str,
    pub context: MiddlewareContext,
    pub journal: Journal,
    pub limits: Limits,
}

pub(crate) struct MiddlewareOpState {
    replay: Replay,
    context: MiddlewareContext,
    pending: Option<MiddlewareCommand>,
    rejected: bool,
    closed: bool,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum StepReply {
    Value { value: Value },
    Failure { code: String },
    Suspended,
    Rejected,
}

impl MiddlewareOpState {
    fn step(&mut self, input: &str) -> StepReply {
        if self.closed || self.rejected || self.replay.state() != ReplayState::Active {
            return StepReply::Rejected;
        }
        if input.len() > workflow::MAX_ARGUMENT_BYTES {
            self.rejected = true;
            return StepReply::Rejected;
        }
        let Ok(value) =
            compiler_core::parse_bounded(input, workflow::MAX_ARGUMENT_BYTES, "middleware effect")
        else {
            self.rejected = true;
            return StepReply::Rejected;
        };
        let Ok(effect) = serde_json::from_value::<MiddlewareEffect>(value) else {
            self.rejected = true;
            return StepReply::Rejected;
        };
        if !self.context.accepts(&effect) {
            self.rejected = true;
            return StepReply::Rejected;
        }
        let index = self.replay.next_index();
        let progress = if let MiddlewareEffect::Sleep { millis } = &effect {
            match self.replay.timer(*millis) {
                Ok(TimerStatus::New) => MiddlewareProgress::New,
                Ok(TimerStatus::Pending { deadline_millis }) => {
                    MiddlewareProgress::Waiting { deadline_millis }
                }
                Ok(TimerStatus::Completed { .. }) => {
                    return StepReply::Value { value: Value::Null };
                }
                Err(_) => {
                    self.rejected = true;
                    return StepReply::Rejected;
                }
            }
        } else {
            let Ok(arguments) = effect.arguments() else {
                self.rejected = true;
                return StepReply::Rejected;
            };
            match self.replay.call(effect.name(), &arguments) {
                Ok(CallStatus::New) => MiddlewareProgress::New,
                Ok(CallStatus::Prepared) => MiddlewareProgress::Prepared,
                Ok(CallStatus::Dispatched) => MiddlewareProgress::Dispatched,
                Ok(CallStatus::Unknown) => MiddlewareProgress::Unknown,
                Ok(CallStatus::Completed(outcome)) => return self.replayed(&effect, outcome),
                Err(_) => {
                    self.rejected = true;
                    return StepReply::Rejected;
                }
            }
        };
        self.pending = Some(MiddlewareCommand {
            index,
            effect,
            progress,
        });
        StepReply::Suspended
    }

    fn replayed(&mut self, effect: &MiddlewareEffect, outcome: EffectOutcome) -> StepReply {
        match outcome {
            EffectOutcome::Failure(bytes) => match String::from_utf8(bytes) {
                Ok(code) if valid_code(&code) => StepReply::Failure { code },
                _ => {
                    self.rejected = true;
                    StepReply::Rejected
                }
            },
            EffectOutcome::Success(bytes) => {
                let Ok(value) = serde_json::from_slice::<MiddlewareSuccess>(&bytes) else {
                    self.rejected = true;
                    return StepReply::Rejected;
                };
                if value.outcome_for(effect).is_err() {
                    self.rejected = true;
                    return StepReply::Rejected;
                }
                if let (
                    MiddlewareEffect::Apply {
                        variant_id,
                        replicas,
                    },
                    MiddlewareSuccess::Applied {
                        revision,
                        replicas: actual_replicas,
                        ..
                    },
                ) = (effect, &value)
                    && (*actual_replicas != replicas.unwrap_or(self.context.target_replicas)
                        || self
                            .context
                            .variants
                            .iter()
                            .find(|variant| &variant.id == variant_id)
                            .is_none_or(|variant| &variant.revision != revision))
                {
                    self.rejected = true;
                    return StepReply::Rejected;
                }
                let value = match (effect, value) {
                    (
                        MiddlewareEffect::Ready { .. } | MiddlewareEffect::ServiceRoute { .. },
                        MiddlewareSuccess::Unit,
                    ) => Value::Null,
                    (MiddlewareEffect::Apply { .. }, MiddlewareSuccess::Applied { .. }) => {
                        Value::Null
                    }
                    (
                        MiddlewareEffect::ServiceTarget { candidates, .. },
                        MiddlewareSuccess::Target { variant_id },
                    ) if variant_id.as_ref().is_none_or(|id| candidates.contains(id)) => {
                        json!(variant_id)
                    }
                    (MiddlewareEffect::Fetch { .. }, MiddlewareSuccess::Fetch { status, body })
                        if (100..=599).contains(&status) =>
                    {
                        json!({"status": status, "body": body})
                    }
                    _ => {
                        self.rejected = true;
                        return StepReply::Rejected;
                    }
                };
                StepReply::Value { value }
            }
        }
    }
}

#[op2]
#[serde]
fn op_middleware_step(state: &mut OpState, #[string] input: &str) -> StepReply {
    state.borrow_mut::<MiddlewareOpState>().step(input)
}

deno_core::extension!(
    middleware_ops,
    ops = [op_middleware_step],
    options = { state: MiddlewareOpState },
    state = |state, options| { state.put(options.state); },
);

struct DenyOutput;
impl OutputSink for DenyOutput {
    fn write_output(&self, _id: &str, _key: &str, _data: &[u8]) -> Result<(), OutputSinkError> {
        Err(OutputSinkError {
            message: "middleware output is unavailable".into(),
        })
    }
}
struct DenyLog;
impl LogWriter for DenyLog {
    fn write_line(&self, _line: &str) {}
}

/// Execute a checked GET outside the isolate.
///
/// Uses the event-handler fetch pipeline, including host authorization, address vetting, TLS and
/// non-followed redirects. The response is capped to the workflow result
/// budget. Run this blocking function on a dedicated blocking thread.
///
/// # Errors
/// Rejects malformed/unauthorized URLs, invalid policy, timeouts, oversized or
/// non-UTF-8 results, and all network failures without exposing response data.
pub fn fetch_middleware_checked(
    url: &str,
    egress: EgressPolicy,
    resolver: Option<Arc<EgressResolver>>,
    timeout: Duration,
) -> Result<MiddlewareSuccess, MiddlewareError> {
    if timeout.is_zero() || timeout > Duration::from_secs(30) {
        return Err(MiddlewareError::InvalidContext);
    }
    let egress = egress
        .normalized()
        .map_err(|_| MiddlewareError::InvalidContext)?;
    crate::validate_fixture_acknowledgement(&egress)
        .map_err(|_| MiddlewareError::InvalidContext)?;
    let allowed = egress
        .allowed
        .iter()
        .map(|(host, port)| MiddlewareOrigin {
            host: host.clone(),
            port: *port,
        })
        .collect::<Vec<_>>();
    if !allowed_url(url, &allowed) {
        return Err(MiddlewareError::InvalidEffect);
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .enable_io()
        .build()
        .map_err(|_| MiddlewareError::FetchFailed)?;
    let state = Rc::new(RefCell::new(OpState::new(None)));
    state.borrow_mut().put(crate::ops::EngineOpState {
        egress,
        outputs: HashMap::new(),
        outputs_written: HashMap::new(),
        sink: Arc::new(DenyOutput),
        resolver,
        built_resolver: None,
        deadline: Instant::now() + timeout,
        max_fetch_bytes_total: workflow::MAX_RESULT_BYTES,
        fetch_bytes_reserved: 0,
        fetches_in_flight: 0,
        max_concurrent_fetches: 1,
        handler_id: "middleware-fetch".into(),
        invocation_id: "middleware-fetch".into(),
        logs: Vec::new(),
        dropped_log_lines: 0,
        log_writer: Arc::new(DenyLog),
        closed: false,
    });
    let request = crate::ops::FetchRequestArgs {
        url: url.into(),
        method: "GET".into(),
        headers: Vec::new(),
    };
    let (status, _, body) = runtime
        .block_on(crate::ops::fetch(&state, request, Vec::new()))
        .map_err(|_| MiddlewareError::FetchFailed)?;
    let body = String::from_utf8(body).map_err(|_| MiddlewareError::InvalidResult)?;
    let result = MiddlewareSuccess::Fetch { status, body };
    result.outcome()?;
    Ok(result)
}

/// Invoke a middleware bundle until it returns or asks for one durable effect.
/// The caller must persist and execute captured commands outside this isolate.
///
/// # Errors
/// Rejects invalid scope, replay mismatch, malformed recorded results or an
/// isolate failure. Errors never contain handler input or response values.
pub fn invoke_middleware_with_watchdog(
    invocation: MiddlewareInvocation<'_>,
) -> Result<MiddlewareOutcome, MiddlewareError> {
    invocation.context.validate(&invocation.journal)?;
    if format!("{:x}", Sha256::digest(invocation.bundle.as_bytes()))
        != invocation.journal.identity().bundle_sha256
    {
        return Err(MiddlewareError::InvalidBundle);
    }
    if invocation.limits.timeout.is_zero()
        || invocation.limits.timeout > Duration::from_secs(30)
        || invocation.limits.max_heap_bytes == 0
        || invocation.limits.max_heap_bytes > 64 * 1024 * 1024
        || invocation.limits.max_array_buffer_bytes > 16 * 1024 * 1024
    {
        return Err(MiddlewareError::InvalidContext);
    }
    let context =
        serde_json::to_value(&invocation.context).map_err(|_| MiddlewareError::InvalidContext)?;
    let revision = invocation.journal.revision();
    let state = MiddlewareOpState {
        replay: invocation
            .journal
            .replay()
            .map_err(|_| MiddlewareError::InvalidContext)?,
        context: invocation.context,
        pending: None,
        rejected: false,
        closed: false,
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .enable_io()
        .build()
        .map_err(|_| MiddlewareError::IsolateFailed)?;
    let handler = HandlerInvocation {
        bundle: invocation.bundle,
        export: invocation.export,
        event: context,
        limits: invocation.limits,
        egress: EgressPolicy::default(),
        outputs: Vec::new(),
        sink: Arc::new(DenyOutput),
        resolver: None,
        handler_id: "middleware",
        invocation_id: "middleware",
        log_writer: Arc::new(DenyLog),
    };
    let usage = Arc::new(AtomicUsize::new(0));
    let mut begun = crate::begin_invocation(runtime.handle(), handler, &usage, Some(state))
        .map_err(|_| MiddlewareError::IsolateFailed)?;
    let context = make_context(&mut begun.isolate.runtime, &begun.event)?;
    let (cancel, receiver) = std::sync::mpsc::channel::<()>();
    let terminated = Arc::clone(&begun.terminated);
    let handle = begun.isolate.isolate_handle.clone();
    let timeout = begun.timeout;
    let watchdog = std::thread::spawn(move || {
        if matches!(
            receiver.recv_timeout(timeout),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ) {
            terminated.store(true, Ordering::SeqCst);
            handle.terminate_execution();
        }
    });
    let result = runtime.block_on(async {
        let module = crate::load_and_evaluate(&mut begun.isolate.runtime, &begun.isolate.specifier)
            .await
            .map_err(|_| ())?;
        call_export(&mut begun.isolate.runtime, module, begun.export, context).await
    });
    drop(cancel);
    let _ = watchdog.join();
    if begun.terminated.load(Ordering::SeqCst) {
        return Err(MiddlewareError::IsolateFailed);
    }
    let op_state = begun.isolate.runtime.op_state();
    let mut state = op_state.borrow_mut();
    let middleware = state.borrow_mut::<MiddlewareOpState>();
    middleware.closed = true;
    if middleware.rejected || middleware.replay.state() == ReplayState::Rejected {
        return Err(MiddlewareError::ReplayRejected);
    }
    if let Some(command) = middleware.pending.take() {
        return Ok(MiddlewareOutcome::Command(command));
    }
    let journal = middleware
        .replay
        .finish(revision, result.is_ok())
        .map_err(|_| MiddlewareError::ReplayRejected)?;
    Ok(MiddlewareOutcome::Finished(journal))
}

fn make_context(
    runtime: &mut deno_core::JsRuntime,
    input: &Value,
) -> Result<v8::Global<v8::Value>, MiddlewareError> {
    {
        deno_core::scope!(scope, runtime);
        let global = scope.get_current_context().global(scope);
        let name = v8::String::new(scope, "__apsides_middleware_input")
            .ok_or(MiddlewareError::IsolateFailed)?;
        let value =
            deno_core::serde_v8::to_v8(scope, input).map_err(|_| MiddlewareError::IsolateFailed)?;
        if global.set(scope, name.into(), value) != Some(true) {
            return Err(MiddlewareError::IsolateFailed);
        }
    }
    runtime.execute_script("ext:apsides-engine/middleware_context.js", "(() => { const c = globalThis.__apsides_middleware_factory(globalThis.__apsides_middleware_input); delete globalThis.__apsides_middleware_factory; delete globalThis.__apsides_middleware_input; return c; })()")
        .map_err(|_| MiddlewareError::IsolateFailed)
}

#[allow(
    clippy::future_not_send,
    reason = "V8 isolates run on their dedicated current-thread runtime"
)]
async fn call_export(
    runtime: &mut deno_core::JsRuntime,
    module: deno_core::ModuleId,
    export: &str,
    context: v8::Global<v8::Value>,
) -> Result<(), ()> {
    let namespace = runtime.get_module_namespace(module).map_err(|_| ())?;
    let function = {
        deno_core::scope!(scope, runtime);
        let namespace = v8::Local::new(scope, namespace);
        let key = v8::String::new(scope, export).ok_or(())?;
        let value = namespace.get(scope, key.into()).ok_or(())?;
        let function = v8::Local::<v8::Function>::try_from(value).map_err(|_| ())?;
        v8::Global::new(scope, function)
    };
    let call = runtime.call_with_args(&function, &[context]);
    runtime
        .with_event_loop_promise(call, deno_core::PollEventLoopOptions::default())
        .await
        .map_err(|_| ())?;
    Ok(())
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
}

fn valid_code(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_CODE_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

fn valid_revision(value: &str) -> bool {
    value
        .strip_prefix("sha256:")
        .or_else(|| value.strip_prefix("hmac-sha256:"))
        .is_some_and(|hex| {
            hex.len() == 64
                && hex
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
}

fn contains_ref(value: &Value, id: &str) -> bool {
    match value {
        Value::Object(map)
            if map.len() == 1 && map.get("$resource").and_then(Value::as_str) == Some(id) =>
        {
            true
        }
        Value::Object(map) => map.values().any(|value| contains_ref(value, id)),
        Value::Array(values) => values.iter().any(|value| contains_ref(value, id)),
        _ => false,
    }
}

fn valid_origin(origin: &MiddlewareOrigin) -> bool {
    if origin.host.is_empty() || origin.host != origin.host.to_ascii_lowercase() || origin.port == 0
    {
        return false;
    }
    let Ok(url) = deno_core::url::Url::parse(&format!("https://{}:{}/", origin.host, origin.port))
    else {
        return false;
    };
    matches!(url.host(), Some(deno_core::url::Host::Domain(host)) if host == origin.host)
}

fn allowed_url(value: &str, allowed: &[MiddlewareOrigin]) -> bool {
    let Ok(url) = deno_core::url::Url::parse(value) else {
        return false;
    };
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return false;
    }
    let Some(deno_core::url::Host::Domain(host)) = url.host() else {
        return false;
    };
    let Some(port) = url.port_or_known_default() else {
        return false;
    };
    allowed
        .iter()
        .any(|origin| origin.host == host && origin.port == port)
}
