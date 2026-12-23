//! The JavaScript surface a handler sees, pinned against the type
//! declarations the SDK ships for it (`packages/kubernetes/src/handler.ts`)
//! and the ECMAScript-only `lib` the compiler type-checks handler modules
//! with. A change to either side must update the other: this test fails
//! when the engine grows or loses a global the declarations describe, and
//! the compiler's own tests fail when the declarations drift from what a
//! handler module may call.

mod common;

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use common::{handler_invocation, wrap_as_handler};
use engine::invoke_handler_with_watchdog;
use serde_json::json;

/// Host (non-ECMAScript) globals a TypeScript author might reach for.
/// Every one is absent except `queueMicrotask`, which the SDK declares;
/// the rest being absent is what lets the compiler check handlers against
/// `lib: ["esnext"]` plus those declarations.
const HOST_GLOBALS: &[&str] = &[
    "console",
    "Bun",
    "Deno",
    "URL",
    "URLSearchParams",
    "TextEncoder",
    "TextDecoder",
    "fetch",
    "setTimeout",
    "setInterval",
    "queueMicrotask",
    "structuredClone",
    "atob",
    "btoa",
    "crypto",
    "performance",
    "process",
    "require",
    "WebAssembly",
    "SharedArrayBuffer",
];

#[test]
fn handler_globals_match_the_sdk_declarations() -> Result<(), String> {
    let probes = HOST_GLOBALS
        .iter()
        .map(|name| format!("{name:?}: typeof globalThis[{name:?}]"))
        .collect::<Vec<_>>()
        .join(", ");
    let bundle = wrap_as_handler(&format!(
        r"
        return {{
            apsides: Object.getOwnPropertyNames(apsides).sort(),
            frozen: Object.isFrozen(apsides),
            members: Object.getOwnPropertyNames(apsides).sort().map(name => typeof apsides[name]),
            host: {{ {probes} }},
        }};
    "
    ));
    let report =
        invoke_handler_with_watchdog(handler_invocation(&bundle), &Arc::new(AtomicUsize::new(0)));
    let value = report
        .result
        .map_err(|err| format!("probe handler failed: {err}"))?;
    let host = HOST_GLOBALS
        .iter()
        .map(|name| {
            let kind = if *name == "queueMicrotask" {
                "function"
            } else {
                "undefined"
            };
            ((*name).to_owned(), json!(kind))
        })
        .collect::<serde_json::Map<_, _>>();
    let expected = json!({
        "apsides": ["fetch", "log", "writeOutput"],
        "frozen": true,
        "members": ["function", "function", "function"],
        "host": host,
    });
    if value != expected {
        return Err(format!(
            "the handler global surface changed; update packages/kubernetes/src/handler.ts \
             and this test together.\nexpected {expected}\ngot      {value}"
        ));
    }
    Ok(())
}

/// `apsides.log` accepts any value: one `JSON.stringify` cannot encode
/// (`undefined`, a function, a `BigInt`, a cyclic object) is still logged
/// rather than throwing out of the handler.
#[test]
fn log_accepts_values_json_cannot_encode() -> Result<(), String> {
    let bundle = wrap_as_handler(
        r#"
        const cyclic = {};
        cyclic.self = cyclic;
        for (const value of [undefined, () => 1, 1n, cyclic, Symbol("s")]) {
            apsides.log("info", value);
        }
        return "logged";
    "#,
    );
    let report =
        invoke_handler_with_watchdog(handler_invocation(&bundle), &Arc::new(AtomicUsize::new(0)));
    match report.result {
        Ok(value) if value == json!("logged") => Ok(()),
        other => Err(format!(
            "apsides.log threw on an unencodable value: {other:?}"
        )),
    }
}

fn execute(bundle: &str) -> Result<serde_json::Value, engine::InvokeError> {
    let mut invocation = handler_invocation(bundle);
    invocation.event = json!({"count": 3, "__proto__": {"isInjected": true}, "unicode": "☃"});
    invoke_handler_with_watchdog(invocation, &Arc::new(AtomicUsize::new(0))).result
}

#[test]
fn module_evaluation_and_microtasks_finish_in_order() -> Result<(), engine::InvokeError> {
    let value = execute(
        r"
        const steps = [];
        const first = Promise.reject('caught this turn');
        queueMicrotask(() => steps.push('queued'));
        await first.catch(() => steps.push('caught'));
        export async function handler(event) {
            await Promise.resolve();
            return [steps, event.count, event.unicode, event.isInjected ?? null, event.__proto__.isInjected];
        }
    ",
    )?;
    assert_eq!(value, json!([["queued", "caught"], 3, "☃", null, true]));
    assert_eq!(execute("export function handler() {}")?, json!(null));
    Ok(())
}

#[test]
fn only_the_named_callable_export_of_a_closed_module_can_run() {
    use engine::{EngineError, InvokeError};
    assert!(matches!(
        execute("export const other = 1"),
        Err(InvokeError::ExportNotFound(_))
    ));
    assert!(matches!(
        execute("export const handler = undefined"),
        Err(InvokeError::ExportNotCallable(_))
    ));
    assert!(matches!(
        execute("import './other.js'; export function handler() {}"),
        Err(InvokeError::Engine(EngineError::Imports))
    ));
    assert!(execute("export async function handler() { await import('node:fs'); }").is_err());
    assert!(execute("export async function handler() { await import('data:text/javascript,export default 1'); }").is_err());
}

#[test]
fn stalled_promises_and_uncaught_errors_fail_closed_without_impersonating_termination()
-> Result<(), String> {
    for source in [
        "await new Promise(() => {}); export function handler() {}",
        "export function handler() { return new Promise(() => {}); }",
        "export function handler() { Promise.reject('unhandled'); }",
        "export function handler() { queueMicrotask(() => { throw Error('uncaught'); }); }",
        "export function handler() { throw Error('execution terminated'); }",
        "export function handler() { const v = {}; v.self = v; return v; }",
        "export function handler() { return { get field() { throw Error('no'); } }; }",
    ] {
        let Err(error) = execute(source) else {
            return Err(format!("unexpected success for {source}"));
        };
        assert!(!error.is_isolate_termination(), "{source}: {error}");
    }
    Ok(())
}
