//! Compile the locked reactive example once, then execute the unchanged
//! embedded bundles in fresh watchdog-protected V8 isolates. The sink is
//! in memory. Kubernetes convergence requires a separate cluster test.
use compiler_core::Handler;
use engine::{
    EgressPolicy, HandlerInvocation, InvocationReport, Limits, OutputDeclaration, OutputSink,
    OutputSinkError, StderrLogWriter,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    process::Command,
    sync::{Arc, Mutex, atomic::AtomicUsize},
    time::Duration,
};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
type Data = BTreeMap<String, String>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    input: Data,
    result: Data,
}

#[derive(Default)]
struct Capture(Mutex<Data>);

impl OutputSink for Capture {
    fn write_output(
        &self,
        _: &str,
        key: &str,
        data: &[u8],
    ) -> std::result::Result<(), OutputSinkError> {
        // The engine enforces the single output ID. Reject repeated keys
        // too, so an unexpected write cannot hide behind a later overwrite.
        let mut writes = self.0.lock().map_err(|_| OutputSinkError {
            message: "capture poisoned".into(),
        })?;
        let value = str::from_utf8(data).map_err(|e| OutputSinkError {
            message: e.to_string(),
        })?;
        if writes.insert(key.to_owned(), value.to_owned()).is_some() {
            return Err(OutputSinkError {
                message: "duplicate write".into(),
            });
        }
        Ok(())
    }
}

fn invoke(
    handler: &Handler,
    bundle: &str,
    input: &Data,
    output: Option<OutputDeclaration>,
) -> Result<(InvocationReport, Data)> {
    let sink = Arc::new(Capture::default());
    let event = json!({
        "id": "reactive-test",
        "trigger": handler.trigger,
        "inputs": { (handler.trigger.input.clone()): { "data": input } }
    });
    let report = engine::invoke_handler_with_watchdog(
        HandlerInvocation {
            bundle,
            export: &handler.export,
            event,
            limits: Limits {
                timeout: Duration::from_millis(u64::from(handler.timeout_millis)),
                max_heap_bytes: usize::try_from(handler.max_heap_bytes)?,
                max_array_buffer_bytes: usize::try_from(compiler_core::array_buffer_cap_bytes(
                    handler.max_heap_bytes,
                ))?,
                max_fetch_bytes_total: usize::try_from(
                    compiler_core::HANDLER_FETCH_BUDGET_TOTAL_BYTES,
                )?,
                max_concurrent_fetches: usize::try_from(
                    compiler_core::HANDLER_MAX_CONCURRENT_FETCHES,
                )?,
            },
            egress: EgressPolicy::default(),
            outputs: output.into_iter().collect(),
            sink: sink.clone(),
            resolver: None,
            handler_id: &handler.id,
            invocation_id: "reactive-test",
            log_writer: Arc::new(StderrLogWriter),
        },
        &Arc::new(AtomicUsize::new(0)),
    );
    let writes = sink.0.lock().map_err(|_| "capture poisoned")?.clone();
    Ok((report, writes))
}

fn exercise(handler: &Handler, bundle: &str, fixture: &Fixture, max_bytes: usize) -> Result {
    let id = &handler.id;
    let input_id = format!("{id}-input");
    let output_id = format!("{id}-result");
    assert_eq!(handler.trigger.input, input_id);
    assert_eq!(handler.inputs, [input_id]);
    assert_eq!(handler.outputs, std::slice::from_ref(&output_id));
    assert!(handler.egress.is_empty());
    assert_eq!(
        handler.bundle_sha256,
        format!("{:x}", Sha256::digest(bundle))
    );
    let grant = Some(OutputDeclaration {
        id: output_id,
        max_bytes,
    });
    for _ in 0..2 {
        let (report, writes) = invoke(handler, bundle, &fixture.input, grant.clone())?;
        report.result.map_err(|e| format!("{id} failed: {e}"))?;
        assert_eq!(
            writes, fixture.result,
            "{id} output differs from the expected record"
        );
    }

    let mut malformed = fixture.input.clone();
    malformed.insert("source".into(), "private-marker".into());
    // The TypeScript tests check the precise validation message. V8
    // deliberately keeps guest exception text inside the isolate.
    for (input, output, case) in [
        (&malformed, grant, "malformed observation"),
        (&fixture.input, None, "undeclared output"),
    ] {
        let (report, writes) = invoke(handler, bundle, input, output)?;
        let error = report
            .result
            .err()
            .ok_or("unexpectedly accepted input or authority")?;
        assert!(
            matches!(
                error,
                engine::InvokeError::Engine(engine::EngineError::Call)
            ),
            "unexpected failure for {id} ({case}): {error}"
        );
        assert!(!error.to_string().contains("private-marker"));
        assert!(
            report.logs.is_empty() && writes.is_empty(),
            "{id} leaked a failed input"
        );
    }
    Ok(())
}

#[test]
fn reactive_bundles_match_their_fixtures_and_respect_authority() -> Result {
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/reactive");
    let fixtures: BTreeMap<String, Fixture> =
        serde_json::from_slice(&fs::read(example.join("fixtures.json"))?)?;
    let temp = tempfile::tempdir()?;
    let output = temp.path().join("compiled");
    let result = Command::new(env!("CARGO_BIN_EXE_aps"))
        .args(["compile", "--source"])
        .arg(example.join("program.tsx"))
        .arg("--output")
        .arg(&output)
        .output()?;
    if !result.status.success() {
        return Err(format!(
            "aps compile failed: {}",
            String::from_utf8_lossy(&result.stderr)
        )
        .into());
    }
    let surface: Value = serde_json::from_slice(&fs::read(output.join("surface.json"))?)?;
    assert_eq!(surface["secretsRead"], json!([]));
    assert_eq!(surface["egress"], json!([]));
    assert_eq!(
        surface["reactions"],
        json!([{
            "input": "config-result", "target": "deployment-shop-reactive",
        }])
    );
    let plan = compiler_core::parse_and_validate(&fs::read_to_string(output.join("ir.json"))?)?;
    assert_eq!(plan.ir.handlers.len(), 12);
    assert_eq!(plan.ir.handlers.len(), fixtures.len());
    for handler in &plan.ir.handlers {
        let fixture = fixtures
            .get(&handler.id)
            .ok_or("missing reactive fixture")?;
        let bundle = fs::read_to_string(
            output
                .join("controller/src/handlers")
                .join(format!("{}.js", handler.id)),
        )?;
        exercise(
            handler,
            &bundle,
            fixture,
            plan.ir.domain.budgets.max_object_bytes,
        )?;
    }
    Ok(())
}
