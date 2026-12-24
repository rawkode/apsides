//! A single-invocation V8 sandbox for closed JavaScript handler bundles.
//!
//! The isolate has no module loader, I/O globals or host callback registry.
//! The three declared operations are captured by a private bootstrap closure.
//! Storage for fixed-size buffers goes through the capped allocator. Growing
//! buffers have a separate V8 allocation path, so the bootstrap disables them.
//! A second thread can terminate synchronous code, including module evaluation
//! and microtasks, independently of the network executor.

mod bridge;
mod isolate;
mod lockdown;
mod net;
mod ops;
#[cfg(feature = "test-util")]
pub mod test_support;
mod v8_alloc;

pub use lockdown::{
    LockdownError, LockdownOutcome, apply_deny_all_or_fail_closed, apply_read_only_or_fail_closed,
    count_process_threads,
};
pub use net::{EgressResolver, ResolveError, resolver_config_from_resolv_conf};
/// Mirrored by `compiler_core::HANDLER_FETCH_REQUEST_BODY_BYTES` for the
/// controller-pod memory formula -- see that constant's doc comment. A
/// cross-crate test in `runtime` (which depends on both crates) asserts
/// the two stay equal.
pub use ops::MAX_FETCH_REQUEST_BODY_BYTES;

use serde::Serialize;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use thiserror::Error;

pub use isolate::EngineError;
use isolate::Runtime;

const V8_FLAGS: &str = concat!(
    "--jitless --no-validate-asm ",
    "--enable-sharedarraybuffer-per-context --enable-queue-microtask ",
    "--harmony-temporal --js-float16array --js-explicit-resource-management"
);

static PLATFORM_INIT: Once = Once::new();

/// How many times V8 has actually invoked the entropy source
/// [`ensure_platform_initialized`] installs. Exists only so a test can
/// assert V8 genuinely called it (see `tests/entropy_source.rs`) --
/// production code never reads this.
static ENTROPY_SOURCE_CALLS: AtomicUsize = AtomicUsize::new(0);

/// How many times V8 has invoked the entropy source installed by
/// [`ensure_platform_initialized`].
///
/// `0` before that function has ever run (or if V8 never actually asked
/// for entropy, which would itself be surprising -- every isolate seeds
/// its own RNG at creation).
#[must_use]
pub fn entropy_source_invocation_count() -> usize {
    ENTROPY_SOURCE_CALLS.load(Ordering::Relaxed)
}

/// Initialize V8 once, after the process has applied its filesystem policy.
/// The entropy callback uses getrandom(2) and does not open a device file.
pub fn ensure_platform_initialized() {
    PLATFORM_INIT.call_once(|| {
        v8::V8::set_flags_from_string(V8_FLAGS);
        v8::V8::set_entropy_source(|buffer| {
            ENTROPY_SOURCE_CALLS.fetch_add(1, Ordering::Relaxed);
            getrandom::fill(buffer).is_ok()
        });
        let platform = v8::new_default_platform(2, false).make_shared();
        v8::V8::initialize_platform(platform);
        v8::V8::initialize();
    });
}

/// Isolate creation limits, plus the wall-clock budget, for a single
/// handler invocation.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Wall-clock budget for the whole invocation. [`invoke_handler_with_watchdog`]
    /// enforces this with a watchdog `std::thread` that survives a
    /// synchronous, never-yielding handler body -- not just a
    /// `tokio::time::timeout` around the `.await` chain, which cannot
    /// preempt one (see that function's doc comment). Also the source of
    /// the absolute deadline `op_apsides_fetch` derives its own "total
    /// time <= timeout" budget from.
    pub timeout: Duration,
    /// V8 heap size (young + old generation) at which the near-heap-limit
    /// callback fires and terminates the isolate.
    pub max_heap_bytes: usize,
    /// Hard cap on outstanding fixed-size buffers, including HTTP responses.
    /// bootstrap.js disables resizing, which uses a separate V8 memory path.
    pub max_array_buffer_bytes: usize,
    /// Cumulative request and response body budget. Before the first await,
    /// reserve the body and worst-case response bytes across all pending calls.
    /// A failed request refunds its reservation. A successful request charges
    /// only the actual number of bytes received and sent.
    pub max_fetch_bytes_total: usize,
    /// Hard cap on `apsides.fetch` calls in flight at once for this
    /// invocation. Without this, a handler could open unboundedly many
    /// concurrent requests (e.g. `Promise.all` of hundreds of calls to an
    /// address that never responds), each holding open a TCP connection
    /// and a file descriptor until `Limits::timeout`, independent of
    /// `max_fetch_bytes_total` (which caps bytes, not connection/FD
    /// count) -- review round 6, N1.
    pub max_concurrent_fetches: usize,
}

/// Egress policy for `apsides.fetch`.
#[derive(Debug, Clone, Default)]
pub struct EgressPolicy {
    /// `(host, port)` pairs a request's URL host:port must match exactly
    /// before `op_apsides_fetch` will even resolve it. Normalized (each
    /// host lowercased with `to_ascii_lowercase`) and validated (no empty
    /// host) once, by [`EgressPolicy::normalized`], before any isolate is
    /// built -- never left to `ops::fetch` to discover per request, and
    /// never silently mismatching a request's already-lowercase parsed URL
    /// host because the caller wrote a mixed-case entry here.
    pub allowed: Vec<(String, u16)>,
    /// When set, replaces the real `hickory-resolver` DNS lookup with this
    /// fixed `host -> addrs` map (every candidate address for that host,
    /// tried in the given order) -- used by tests to point a request at a
    /// local fixture server, or to exercise the "private address from DNS"
    /// denial deterministically, without needing real DNS or (that is a
    /// *separate* gate; see [`FixtureEgressOverride`]) an extra trusted TLS
    /// certificate authority.
    pub resolver_override: Option<HashMap<String, Vec<IpAddr>>>,
    pub fixture_trust_anchor: Option<FixtureEgressOverride>,
}

impl EgressPolicy {
    /// Lowercases every `allowed` host (DNS names are case-insensitive,
    /// and a request's parsed URL host from the `url` crate is always
    /// already lowercase, so a mixed-case entry here would otherwise
    /// silently never match) and rejects an empty host entry outright.
    /// Called once, by every `invoke_handler*` entry point, before any
    /// isolate is built.
    fn normalized(mut self) -> Result<Self, InvokeError> {
        for (host, _port) in &mut self.allowed {
            if host.trim().is_empty() {
                return Err(InvokeError::InvalidEgressAllowlistEntry(host.clone()));
            }
            *host = host.to_ascii_lowercase();
        }
        Ok(self)
    }
}

/// The exact string [`FixtureEgressOverride::acknowledgement`] must equal
/// for its extra TLS trust anchor to ever be used.
///
/// Mirrors the `FIXTURE_ACKNOWLEDGEMENT` pattern in `runtime/src/lib.rs`: a
/// single, grep-able constant gating a deliberately dangerous capability,
/// so it can never be reached by a default, empty, or merely-similar
/// value.
pub const FIXTURE_ACKNOWLEDGEMENT: &str = "disposable-cluster-only";

/// An explicit, separately-gated bundle of two test-only relaxations for
/// `op_apsides_fetch`.
///
/// An extra TLS trust anchor, on top of the compiled-in `webpki-roots`
/// set, and skipping the "resolved address must be global unicast" check
/// (see `ops::fetch`) -- a local HTTPS test server binds to a loopback
/// address by construction, which that check would otherwise always
/// reject.
///
/// **Not** enabled merely by setting `EgressPolicy::resolver_override`. A
/// fixture-mode DNS override alone is safe on its own: it only changes
/// which address a request goes to, still subject to every other check,
/// including the global-unicast check and ordinary public-CA TLS
/// verification against that address. This bundle is a materially more
/// dangerous capability -- trusting an *extra, caller-supplied*
/// certificate authority lets a request succeed against a TLS endpoint no
/// public CA vouches for, and skipping the global-unicast check lets a
/// request reach a loopback/private address at all -- so both are gated
/// together behind `acknowledgement` matching [`FIXTURE_ACKNOWLEDGEMENT`]
/// exactly. Every `invoke_handler*` function refuses to build an isolate
/// at all (returning [`InvokeError::FixtureAcknowledgementMissing`]) if
/// `acknowledgement` is set to anything else, including an empty string or
/// a close-but-wrong value.
///
/// `crates/runtime`'s production path never constructs a
/// `FixtureEgressOverride` at all (its `production_egress_policy` has no
/// config surface that could supply one), and nothing may ever build one
/// from anything a request or a handler's own event payload could
/// influence -- the same posture as `runtime`'s own
/// `FIXTURE_ACKNOWLEDGEMENT` constant and `allowNoLandlock` escape hatch.
#[derive(Debug, Clone)]
pub struct FixtureEgressOverride {
    pub acknowledgement: String,
    /// DER-encoded self-signed test CA certificate to trust for this
    /// invocation's `apsides.fetch` calls only.
    pub trust_anchor_der: Vec<u8>,
}

/// One output this invocation may write via `apsides.writeOutput(id, key,
/// data)`.
#[derive(Debug, Clone)]
pub struct OutputDeclaration {
    pub id: String,
    pub max_bytes: usize,
}

/// A human-facing diagnostic from [`OutputSink::write_output`].
///
/// Carries only *why the sink itself* rejected an otherwise-valid write
/// (id declared, key valid, size within cap) -- e.g. a transient store
/// failure -- surfaced to the handler as `Error.message` with
/// `.code === "SINK_REJECTED"`.
#[derive(Debug, Clone, Error)]
#[error("{message}")]
pub struct OutputSinkError {
    pub message: String,
}

/// Implemented by the caller to actually persist an `apsides.writeOutput`
/// call this crate has already validated.
///
/// Validation already done by the time this is called, all before the
/// sink is ever invoked: the output id was declared for this invocation;
/// the key matches `[-._a-zA-Z0-9]+`, is at most 253 characters, and is
/// never exactly `.` or `..`; and the *running total* of `key.len() +
/// data.len()` across every key ever written to this output id in this
/// invocation (this write's own contribution replacing, not adding to,
/// any earlier write of the same key) stays within the output's declared
/// `max_bytes` -- the cap bounds one output's total footprint, not just
/// one call's payload. Kept as a trait, not a concrete type, so this crate
/// never touches Kubernetes (or any other storage) directly -- see the
/// crate doc comment's IR-agnostic goal.
///
/// This crate does **not** implement unchanged-data skipping (skip a write
/// whose `data` is byte-identical to what is already stored for
/// `(id, key)`) or a minimum-write-interval throttle: both are policy
/// decisions about *when a write is worth persisting*, which depends on
/// what the sink is backed by (a `ConfigMap` with its own revision-churn
/// cost, a database row, ...) in a way this crate has no visibility into.
/// A caller that wants either behavior implements it inside its own
/// `write_output`.
///
/// Called synchronously, on the isolate's own thread, for every
/// `apsides.writeOutput` call that passes this crate's own validation --
/// an implementation that needs to do I/O should keep it fast (comparable
/// to a local write) or hand off to its own background task and return
/// quickly, since this blocks the isolate (and thus the whole invocation's
/// wall-clock budget) until it returns.
pub trait OutputSink: Send + Sync {
    /// # Errors
    ///
    /// Returns `Err` if the sink itself rejects an otherwise-valid write.
    /// Never called for a write this crate's own validation already
    /// rejected.
    fn write_output(&self, id: &str, key: &str, data: &[u8]) -> Result<(), OutputSinkError>;
}

/// Where `apsides.log` writes each line.
///
/// Receives each capped, `serde_json`-escaped JSON line from
/// `ops::op_apsides_log`, and the one final "dropped N log lines" record
/// when the per-invocation cap was exceeded (see
/// `EngineOpState::dropped_log_lines`). Defaults to real stderr
/// ([`StderrLogWriter`]); tests inject a recording implementation instead
/// of trying to capture the process's actual stderr.
pub trait LogWriter: Send + Sync {
    fn write_line(&self, line: &str);
}

/// The default [`LogWriter`]: writes each line to the process's real
/// stderr, one line per call.
pub struct StderrLogWriter;

impl LogWriter for StderrLogWriter {
    fn write_line(&self, line: &str) {
        eprintln!("{line}");
    }
}

/// One handler invocation.
///
/// The ESM `bundle` source, the `export`ed async function to call with
/// `event`, resource `limits`, the `egress` policy `apsides.fetch` is
/// checked against (and the `resolver` it dials through), and the
/// `outputs` this invocation may write via `apsides.writeOutput`
/// (persisted through `sink`).
pub struct HandlerInvocation<'a> {
    pub bundle: &'a str,
    pub export: &'a str,
    pub event: serde_json::Value,
    pub limits: Limits,
    pub egress: EgressPolicy,
    pub outputs: Vec<OutputDeclaration>,
    pub sink: Arc<dyn OutputSink>,
    /// The shared, built-once DNS resolver `apsides.fetch` dials through
    /// -- see [`EgressResolver::new`]'s doc comment for why this must be
    /// built once by the caller (before any Landlock lockdown) and reused
    /// across every invocation, never rebuilt per call. `None` is only
    /// valid when every host `egress.allowed` lists is also covered by
    /// `egress.resolver_override` (fixture/test mode); a real deployment
    /// always sets this.
    pub resolver: Option<Arc<EgressResolver>>,
    /// A caller-supplied identifier for the handler this invocation runs,
    /// attached (with `invocation_id`) to every `apsides.log` line this
    /// crate emits via `log_writer` (see [`LogLine`]) so multiple
    /// handlers' and invocations' interleaved log lines can be told apart.
    pub handler_id: &'a str,
    pub invocation_id: &'a str,
    /// Where `apsides.log` lines are written -- see [`LogWriter`]. Pass
    /// `Arc::new(StderrLogWriter)` for real stderr.
    pub log_writer: Arc<dyn LogWriter>,
}

/// One `apsides.log` line: the level the handler passed, and the message
/// (already capped at 4 KiB, at a UTF-8 char boundary; see `ops.rs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    pub level: LogLevel,
    pub message: String,
}

/// The outcome of one [`HandlerInvocation`], from
/// [`invoke_handler_with_watchdog`].
///
/// `result` is `Ok` with the handler's resolved JSON value, or `Err` with
/// why the invocation failed. Either way, `logs` carries every
/// `apsides.log` line the invocation captured before it stopped (already
/// capped -- see `ops.rs`): a handler that logs its own diagnosis right
/// before throwing must not lose that diagnosis just because the
/// invocation itself failed. `logs` is empty only when the invocation
/// failed before any isolate was ever built (an invalid `egress.allowed`
/// entry, or a missing/wrong fixture acknowledgement).
#[derive(Debug)]
pub struct InvocationReport {
    pub result: Result<serde_json::Value, InvokeError>,
    pub logs: Vec<LogLine>,
}

/// Additional heap room per callback while V8 unwinds a termination.
pub const HEAP_LIMIT_TERMINATION_HEADROOM_STEP_BYTES: usize = 8 * 1024 * 1024;

/// Hard limit on additional heap, across all callbacks for one invocation.
pub const HEAP_LIMIT_TERMINATION_HEADROOM_TOTAL_CAP_BYTES: usize =
    4 * HEAP_LIMIT_TERMINATION_HEADROOM_STEP_BYTES;

/// Refuses to proceed if `egress` carries a [`FixtureEgressOverride`] whose
/// `acknowledgement` is not exactly [`FIXTURE_ACKNOWLEDGEMENT`] -- checked
/// before any isolate is built, so a missing/wrong acknowledgement can
/// never even momentarily install the extra trust anchor.
fn validate_fixture_acknowledgement(egress: &EgressPolicy) -> Result<(), InvokeError> {
    match &egress.fixture_trust_anchor {
        Some(fixture) if fixture.acknowledgement == FIXTURE_ACKNOWLEDGEMENT => Ok(()),
        Some(_wrong_acknowledgement) => Err(InvokeError::FixtureAcknowledgementMissing),
        None => Ok(()),
    }
}

fn output_caps(outputs: &[OutputDeclaration]) -> HashMap<String, usize> {
    outputs
        .iter()
        .map(|decl| (decl.id.clone(), decl.max_bytes))
        .collect()
}

struct BegunInvocation<'a> {
    runtime: Runtime,
    terminated: Arc<AtomicBool>,
    timeout: Duration,
    bundle: &'a str,
    export: &'a str,
    event: serde_json::Value,
}

fn begin_invocation<'a>(
    invocation: HandlerInvocation<'a>,
    usage: &Arc<AtomicUsize>,
) -> Result<BegunInvocation<'a>, InvokeError> {
    let egress = invocation.egress.normalized()?;
    validate_fixture_acknowledgement(&egress)?;
    let limits = invocation.limits;
    let terminated = Arc::new(AtomicBool::new(false));
    let state = ops::EngineOpState {
        egress,
        outputs: output_caps(&invocation.outputs),
        outputs_written: HashMap::new(),
        sink: invocation.sink,
        resolver: invocation.resolver,
        built_resolver: None,
        deadline: Instant::now() + limits.timeout,
        max_fetch_bytes_total: limits.max_fetch_bytes_total,
        fetch_bytes_reserved: 0,
        fetches_in_flight: 0,
        max_concurrent_fetches: limits.max_concurrent_fetches,
        handler_id: invocation.handler_id.to_owned(),
        invocation_id: invocation.invocation_id.to_owned(),
        logs: Vec::new(),
        dropped_log_lines: 0,
        log_writer: invocation.log_writer,
        closed: false,
    };
    let runtime = Runtime::new(limits, Arc::clone(usage), Arc::clone(&terminated), state)?;
    Ok(BegunInvocation {
        runtime,
        terminated,
        timeout: limits.timeout,
        bundle: invocation.bundle,
        export: invocation.export,
        event: invocation.event,
    })
}

impl BegunInvocation<'_> {
    #[allow(
        clippy::future_not_send,
        reason = "the isolate stays on the invoking thread"
    )]
    async fn run(&mut self) -> Result<serde_json::Value, InvokeError> {
        self.runtime
            .invoke(self.bundle, self.export, &self.event)
            .await
    }

    fn finish(&self, result: Result<serde_json::Value, InvokeError>) -> InvocationReport {
        // The callback and watchdog both set this before terminating V8.
        // Never infer termination from text that a handler could forge.
        let result = if self.terminated.load(Ordering::SeqCst) {
            let error = result.err().unwrap_or(InvokeError::Timeout);
            Err(InvokeError::Terminated(Box::new(error)))
        } else {
            result
        };
        InvocationReport {
            result,
            logs: self.runtime.logs(),
        }
    }
}

/// Test-only invocation on an existing, single-threaded executor.
#[cfg(feature = "test-util")]
#[allow(
    clippy::future_not_send,
    reason = "V8 isolates are tied to the calling thread"
)]
pub async fn invoke_handler(
    invocation: HandlerInvocation<'_>,
    usage: &Arc<AtomicUsize>,
) -> InvocationReport {
    let mut begun = match begin_invocation(invocation, usage) {
        Ok(begun) => begun,
        Err(err) => {
            return InvocationReport {
                result: Err(err),
                logs: Vec::new(),
            };
        }
    };
    let result = begun.run().await;
    begun.finish(result)
}

/// Run an invocation on a dedicated current-thread network executor.
///
/// A watchdog thread terminates synchronous JavaScript even when no future
/// yields. Joining it before accepting the result closes the timeout race.
pub fn invoke_handler_with_watchdog(
    invocation: HandlerInvocation<'_>,
    usage: &Arc<AtomicUsize>,
) -> InvocationReport {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .enable_io()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            return InvocationReport {
                result: Err(InvokeError::Runtime(err)),
                logs: Vec::new(),
            };
        }
    };

    let mut begun = match begin_invocation(invocation, usage) {
        Ok(begun) => begun,
        Err(err) => {
            return InvocationReport {
                result: Err(err),
                logs: Vec::new(),
            };
        }
    };

    let (cancel_tx, cancel_rx) = std::sync::mpsc::channel::<()>();
    let terminated_for_watchdog = Arc::clone(&begun.terminated);
    let isolate_handle = begun.runtime.handle();
    let timeout = begun.timeout;
    let watchdog = std::thread::spawn(move || {
        // `Timeout`: the deadline passed with the run still going --
        // terminate it. `Disconnected` (the sender was dropped below,
        // meaning the run already finished): exit without touching the
        // isolate. Nothing is ever sent on this channel; it exists only
        // for its `Disconnected` signal.
        if matches!(
            cancel_rx.recv_timeout(timeout),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ) {
            terminated_for_watchdog.store(true, Ordering::SeqCst);
            isolate_handle.terminate_execution();
        }
    });

    let result = rt.block_on(begun.run());
    drop(cancel_tx);
    // A panicking watchdog thread (it cannot: the closure above has no
    // fallible/panicking calls) would be the only way `join` returns
    // `Err`; there is nothing more to do with that here than let it drop.
    let _ignored = watchdog.join();

    begun.finish(result)
}

/// Runs [`invoke_handler`] on a fresh single-threaded current-thread tokio
/// runtime (with the network/IO driver enabled) and blocks on it.
///
/// Test-only, gated the same way as [`invoke_handler`]. The
/// `tokio::time::timeout` this wraps the whole `.await` chain in only
/// helps between await points (op calls, event loop turns) -- it is
/// **not** a substitute for a real wall-clock watchdog against a
/// synchronous, never-yielding script; see
/// [`invoke_handler_with_watchdog`]'s doc comment for why. A timeout here
/// drops the in-flight invocation's future, so `logs` is empty in that one
/// case (the watchdog-based entry point does not have this gap).
#[cfg(feature = "test-util")]
pub fn invoke_handler_blocking(
    invocation: HandlerInvocation<'_>,
    usage: &Arc<AtomicUsize>,
) -> InvocationReport {
    let timeout = invocation.limits.timeout;
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .enable_io()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            return InvocationReport {
                result: Err(InvokeError::Runtime(err)),
                logs: Vec::new(),
            };
        }
    };
    rt.block_on(async move {
        match tokio::time::timeout(timeout, invoke_handler(invocation, usage)).await {
            Ok(report) => report,
            Err(_elapsed) => InvocationReport {
                result: Err(InvokeError::Timeout),
                logs: Vec::new(),
            },
        }
    })
}

#[derive(Debug, Error)]
pub enum InvokeError {
    #[error(transparent)]
    Engine(#[from] EngineError),
    #[error("export {0:?} was not found on the module")]
    ExportNotFound(String),
    #[error("export {0:?} is not a callable function")]
    ExportNotCallable(String),
    #[error("failed to marshal the event value into the isolate: {0}")]
    EventMarshal(String),
    #[error("failed to read the handler's return value: {0}")]
    ResultMarshal(String),
    #[error(
        "egress.fixture_trust_anchor was set without acknowledgement == FIXTURE_ACKNOWLEDGEMENT"
    )]
    FixtureAcknowledgementMissing,
    #[error("egress.allowed entry {0:?} is invalid (empty host)")]
    InvalidEgressAllowlistEntry(String),
    #[error("failed to build tokio runtime: {0}")]
    Runtime(#[source] std::io::Error),
    #[error("handler invocation timed out")]
    Timeout,
    /// The independent watchdog or the heap limit terminated the invocation.
    #[error("isolate was terminated (heap limit or timeout): {0}")]
    Terminated(#[source] Box<Self>),
}

impl InvokeError {
    /// Only an engine signal may mark a handler as terminated.
    #[must_use]
    pub const fn is_isolate_termination(&self) -> bool {
        matches!(self, Self::Terminated(_))
    }
}
