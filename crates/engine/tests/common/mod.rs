//! Shared handler, DNS and Landlock assertions for the engine tests.
#![allow(
    dead_code,
    unused_imports,
    reason = "shared across independent test binaries; not every binary uses every helper"
)]

use std::fs;
use std::sync::Arc;
use std::time::Duration;

use engine::test_support::{HttpsFixtureServer, RESOLVABLE_FIXTURE_HOST, fixture_nameserver};
use engine::{
    EgressPolicy, HandlerInvocation, Limits, OutputSink, OutputSinkError, StderrLogWriter,
};
pub use engine::{LockdownOutcome, count_process_threads};
use hickory_resolver::config::ResolverConfig;

/// Resource limits generous enough that no test in this crate hits them by
/// accident; tests that want to exercise a cap build their own tighter
/// [`Limits`] instead.
pub const GENEROUS_LIMITS: Limits = Limits {
    timeout: Duration::from_secs(10),
    max_heap_bytes: 64 * 1024 * 1024,
    max_array_buffer_bytes: 16 * 1024 * 1024,
    max_fetch_bytes_total: 16 * 1024 * 1024,
    max_concurrent_fetches: 4,
};

/// An [`OutputSink`] that accepts every write. Used by tests that do not
/// themselves exercise `apsides.writeOutput`.
pub struct AcceptingOutputSink;

impl OutputSink for AcceptingOutputSink {
    fn write_output(&self, _id: &str, _key: &str, _data: &[u8]) -> Result<(), OutputSinkError> {
        Ok(())
    }
}

#[must_use]
pub fn accepting_output_sink() -> Arc<dyn OutputSink> {
    Arc::new(AcceptingOutputSink)
}

/// Wraps `body` (an ordinary script body, as the Phase 5a spike tests wrote
/// it) as the exported async handler function [`invoke_handler`]/
/// [`invoke_handler_blocking`]/[`invoke_handler_with_watchdog`] require:
/// `export async function handler(event) { <body> }`. `body` is expected to
/// `throw` on failure (as the original spike scripts did) and otherwise
/// fall through, returning `undefined`.
#[must_use]
pub fn wrap_as_handler(body: &str) -> String {
    format!("export async function handler(event) {{\n{body}\n}}\n")
}

/// A [`HandlerInvocation`] over `wrap_as_handler(body)`, with
/// [`GENEROUS_LIMITS`], an empty (deny-all) [`EgressPolicy`], no declared
/// outputs, and an [`accepting_output_sink`] that is never expected to be
/// called by these tests.
#[must_use]
pub fn handler_invocation(bundle: &str) -> HandlerInvocation<'_> {
    HandlerInvocation {
        bundle,
        export: "handler",
        event: serde_json::Value::Null,
        limits: GENEROUS_LIMITS,
        egress: EgressPolicy::default(),
        outputs: Vec::new(),
        sink: accepting_output_sink(),
        // No real resolver: nothing in this crate's own test suite that
        // uses `handler_invocation` unmodified calls `apsides.fetch`
        // against a real host (tests that do build their own
        // `EgressResolver` or `resolver_override`).
        resolver: None,
        handler_id: "test-handler",
        invocation_id: "test-invocation",
        log_writer: Arc::new(StderrLogWriter),
    }
}

/// An arbitrary, always-present path with no relation to anything this
/// spike needs, used only to prove file access is actually denied.
pub const DENY_ALL_PROBE_PATH: &str = "/etc/hostname";

/// Applies a deny-all Landlock ruleset via [`engine::apply_deny_all_or_fail_closed`]
/// (moved there in Phase 5c, now also the real `runtime::start` startup
/// path -- see that function's doc comment). Mirrors the fail-closed
/// contract planned for the real Phase 5c startup: if the running kernel
/// cannot actually enforce Landlock, this refuses to report success unless
/// `allow_no_landlock` is set (standing in for the plan's fixture-only
/// `allowNoLandlock` startup-config flag).
pub fn apply_deny_all_or_fail_closed(allow_no_landlock: bool) -> Result<LockdownOutcome, String> {
    engine::apply_deny_all_or_fail_closed(allow_no_landlock).map_err(|err| err.to_string())
}

/// Attempts to open [`DENY_ALL_PROBE_PATH`] and returns `Ok(())` only if
/// that fails with a permission-denied-shaped error (what a deny-all
/// Landlock ruleset produces). `context` names the thread/call site for the
/// error message (e.g. `"main thread"`, `"spawned std::thread"`).
pub fn assert_file_open_denied(context: &str) -> Result<(), String> {
    match fs::File::open(DENY_ALL_PROBE_PATH) {
        Ok(_) => Err(format!(
            "{context}: open({DENY_ALL_PROBE_PATH}) unexpectedly succeeded under deny-all Landlock"
        )),
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
            eprintln!(
                "[landlock spike] {context}: open({DENY_ALL_PROBE_PATH}) correctly denied: {err}"
            );
            Ok(())
        }
        Err(err) => Err(format!(
            "{context}: open({DENY_ALL_PROBE_PATH}) failed, but not with permission-denied: {err}"
        )),
    }
}

/// Exercise the handler's real resolver, TLS client, host allowlist and
/// watchdog. The test explicitly opts into a disposable trust anchor
/// and loopback address. No public DNS server or CA is required.
pub fn fetch_under_lockdown() -> Result<(), String> {
    let host = RESOLVABLE_FIXTURE_HOST;
    let server = HttpsFixtureServer::start(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")?;
    let port = server.addr.port();
    let config = ResolverConfig::from_parts(None, vec![], vec![fixture_nameserver(host)?]);
    let bundle = wrap_as_handler(&format!(
        r#"const response = await apsides.fetch("https://{host}:{port}/", {{}});
           return [response.status, ...response.body];"#
    ));
    let mut invocation = handler_invocation(&bundle);
    invocation.resolver = Some(Arc::new(engine::EgressResolver::new(config)));
    invocation.egress.allowed = vec![(host.to_owned(), port)];
    invocation.egress.fixture_trust_anchor = Some(engine::FixtureEgressOverride {
        acknowledgement: engine::FIXTURE_ACKNOWLEDGEMENT.to_owned(),
        trust_anchor_der: server.ca_der.clone(),
    });
    let usage = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let response = engine::invoke_handler_with_watchdog(invocation, &usage)
        .result
        .map_err(|err| format!("handler HTTPS request under lockdown failed: {err}"))?;
    server.join()?;
    assert_eq!(response, serde_json::json!([200, b'o', b'k']));
    eprintln!("[landlock] handler resolved the local fixture and verified its HTTPS response");
    Ok(())
}
