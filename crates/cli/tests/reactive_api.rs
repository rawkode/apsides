//! Exercise the locked production bundles with a disposable Kubernetes API.
//! The API owner supplies only observed input maps over a private pipe.
//! The handler sink buffers writes until the isolate returns successfully.
use compiler_core::{CompiledPlan, Handler, InputSnapshot, RolloutOutcome, evaluate_rollout};
use engine::{
    EgressPolicy, HandlerInvocation, Limits, OutputDeclaration, OutputSink, OutputSinkError,
    StderrLogWriter,
};
use platform::{ApplyPrecondition, conditional_apply_request};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, atomic::AtomicUsize},
    time::Duration,
};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
type Data = BTreeMap<String, String>;

#[derive(Default)]
struct Buffer(Mutex<Data>);

impl OutputSink for Buffer {
    fn write_output(
        &self,
        _: &str,
        key: &str,
        data: &[u8],
    ) -> std::result::Result<(), OutputSinkError> {
        let invalid = || OutputSinkError {
            message: "invalid buffered write".into(),
        };
        let value = str::from_utf8(data).map_err(|_| invalid())?;
        if self
            .0
            .lock()
            .map_err(|_| invalid())?
            .insert(key.to_owned(), value.to_owned())
            .is_some()
        {
            return Err(invalid());
        }
        Ok(())
    }
}

fn invoke(handler: &Handler, bundle: &str, input: &Data, max_bytes: usize) -> Result<Value> {
    let id = &handler.id;
    let output = format!("{id}-result");
    assert_eq!(handler.trigger.input, format!("{id}-input"));
    assert_eq!(handler.inputs, std::slice::from_ref(&handler.trigger.input));
    assert_eq!(handler.outputs, std::slice::from_ref(&output));
    assert!(handler.egress.is_empty());
    assert_eq!(
        handler.bundle_sha256,
        format!("{:x}", Sha256::digest(bundle))
    );
    let sink = Arc::new(Buffer::default());
    let invocation = compiler_core::digest(&(id, input))?;
    let report = engine::invoke_handler_with_watchdog(
        HandlerInvocation {
            bundle,
            export: &handler.export,
            event: json!({"id": invocation, "trigger": handler.trigger,
                "inputs": {(handler.trigger.input.clone()): {"data": input}}}),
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
            outputs: vec![OutputDeclaration {
                id: output,
                max_bytes,
            }],
            sink: sink.clone(),
            resolver: None,
            handler_id: id,
            invocation_id: &invocation,
            log_writer: Arc::new(StderrLogWriter),
        },
        &Arc::new(AtomicUsize::new(0)),
    );
    report.result.map_err(|_| "reactive handler failed")?;
    assert!(report.logs.is_empty());
    let writes = sink.0.lock().map_err(|_| "buffer poisoned")?.clone();
    assert!(!writes.is_empty());
    Ok(serde_json::to_value(writes)?)
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Request {
    Invoke {
        id: String,
        data: Data,
    },
    Checkpoint {
        id: String,
        data: Data,
    },
    Revision {
        data: Data,
    },
    Apply {
        name: String,
        manager: String,
        desired: Value,
        uid: String,
        version: String,
    },
    Done {
        report: Value,
    },
}

fn serve(plan: &CompiledPlan, output: &Path, owner: &mut Child) -> Result<Value> {
    let mut input = BufReader::new(owner.stdout.take().ok_or("no request pipe")?);
    let mut reply = owner.stdin.take().ok_or("no reply pipe")?;
    let mut seen = BTreeSet::new();
    for _ in 0..512 {
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 || line.len() > 65536 {
            return Err("invalid Kubernetes lab request".into());
        }
        let answer = match serde_json::from_str(&line)? {
            Request::Invoke { id, data } => {
                let handler = plan
                    .ir
                    .handlers
                    .iter()
                    .find(|h| h.id == id)
                    .ok_or("unknown handler")?;
                let bundle = fs::read_to_string(
                    output
                        .join("controller/src/handlers")
                        .join(format!("{id}.js")),
                )?;
                seen.insert(id);
                invoke(
                    handler,
                    &bundle,
                    &data,
                    plan.ir.domain.budgets.max_object_bytes,
                )?
            }
            Request::Checkpoint { id, data } => {
                let handler = plan
                    .ir
                    .handlers
                    .iter()
                    .find(|h| h.id == id)
                    .ok_or("unknown handler")?;
                let inputs =
                    BTreeMap::from([(handler.trigger.input.clone(), serde_json::to_value(data)?)]);
                json!({(compiler_core::HANDLER_INPUT_REVISION_ANNOTATION):
                    compiler_core::handler_input_revision(handler, &inputs)?})
            }
            Request::Revision { data } => {
                let snapshot = InputSnapshot::Available {
                    data: serde_json::to_value(data)?,
                    authoritative_applied: true,
                };
                let [reaction] = plan.ir.reactions.as_slice() else {
                    return Err("expected one rollout".into());
                };
                let [id] = reaction.inputs.as_slice() else {
                    return Err("expected one rollout input".into());
                };
                let values = BTreeMap::from([(id.clone(), snapshot)]);
                let RolloutOutcome::Ready { revision } =
                    evaluate_rollout(plan, &reaction.target, &values, None)?
                else {
                    return Err("blocked rollout".into());
                };
                json!({(compiler_core::REVISION_ANNOTATION): revision})
            }
            Request::Apply {
                name,
                manager,
                desired,
                uid,
                version,
            } => {
                let request = conditional_apply_request(
                    &desired,
                    &name,
                    "shop-staging",
                    &manager,
                    false,
                    ApplyPrecondition::Existing {
                        uid: &uid,
                        resource_version: &version,
                    },
                )?;
                request.payload().clone()
            }
            Request::Done { report } => {
                assert_eq!(seen.len(), plan.ir.handlers.len());
                return Ok(report);
            }
        };
        serde_json::to_writer(&mut reply, &answer)?;
        writeln!(reply)?;
    }
    Err("Kubernetes lab request limit exceeded".into())
}

fn lab(mode: &str) -> Result<Value> {
    let example = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/reactive")
        .canonicalize()?;
    let temp = tempfile::tempdir()?;
    let output = temp.path().join("compiled");
    let status = Command::new(env!("CARGO_BIN_EXE_aps"))
        .args(["compile", "--source"])
        .arg(example.join("program.tsx"))
        .arg("--output")
        .arg(&output)
        .stdout(Stdio::null())
        .status()?;
    assert!(status.success());
    let plan = compiler_core::parse_and_validate(&fs::read_to_string(output.join("ir.json"))?)?;
    assert!(!plan.ir.test_only);
    assert_eq!(plan.ir.handlers.len(), 12);
    let cache = Path::new(&std::env::var("APSIDES_COMPAT_CACHE")?).canonicalize()?;
    let mut command = Command::new("python3");
    command.arg("-IB");
    if mode == "argo" {
        let images = Path::new(&std::env::var("APSIDES_ARGO_CACHE")?).canonicalize()?;
        command
            .arg(example.join("../../compatibility/argo_local/run.py"))
            .arg("--images")
            .arg(images)
            .arg("--cache")
            .arg(cache)
            .arg("--plan")
            .arg(output.join("ir.json"));
    } else {
        command
            .arg(example.join("kubernetes/reactive_lab.py"))
            .arg(output.join("ir.json"))
            .arg(cache.join("envoy.yaml"))
            .arg(env!("CARGO_BIN_EXE_aps"))
            .arg(mode);
    }
    let mut owner = command
        .env_clear()
        .env("PATH", std::env::var("PATH")?)
        .env("HOME", temp.path())
        .current_dir(temp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let served = serve(&plan, &output, &mut owner);
    let status = owner.wait()?;
    let report = served?;
    assert!(status.success());
    Ok(report)
}

#[test]
#[ignore = "requires loopback API, etcd and kubectl"]
fn fleet_handler_crosses_admission() -> Result {
    let example = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/fleet/signals/lab.py")
        .canonicalize()?;
    let temp = tempfile::tempdir()?;
    let output = temp.path().join("drill/original/qa/artifact");
    // Compilation needs the prepared toolchains. Keep the disposable API
    // environment free of ambient kubeconfig and cloud credentials.
    let home = std::env::home_dir().ok_or("missing toolchain home")?;
    let cache = |name: &str, fallback: &str| {
        std::env::var_os(name).unwrap_or_else(|| home.join(fallback).into_os_string())
    };
    let mut owner = Command::new("python3")
        .arg("-IB")
        .arg(example)
        .arg(env!("CARGO_BIN_EXE_aps"))
        .env_clear()
        .env("CARGO_HOME", cache("CARGO_HOME", ".cargo"))
        .env("RUSTUP_HOME", cache("RUSTUP_HOME", ".rustup"))
        .env("DENO_DIR", cache("DENO_DIR", ".cache/deno"))
        .env("PATH", std::env::var("PATH")?)
        .env("HOME", temp.path())
        .current_dir(temp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let served = (|| -> Result<Value> {
        // The Python owner first enrolls the real API server identities,
        // resolves the fleet, compiles the target and starts admission.
        let mut ready = [0; 9];
        owner
            .stdout
            .as_mut()
            .ok_or("missing API owner")?
            .read_exact(&mut ready)?;
        if &ready != b"prepared\n" {
            return Err("unexpected API startup".into());
        }
        let plan = compiler_core::parse_and_validate(&fs::read_to_string(output.join("ir.json"))?)?;
        if plan.ir.test_only || plan.ir.handlers.len() != 1 {
            return Err("expected one production handler".into());
        }
        serve(&plan, &output, &mut owner)
    })();
    drop(owner.stdin.take());
    let status = owner.wait()?;
    let report = served?;
    assert!(status.success());
    assert_eq!(report["generations"], json!([1, 1, 1, 2, 2]));
    assert_eq!(report["rejected"], 20);
    save(&report)
}

fn save(report: &Value) -> Result {
    if let Some(path) = std::env::var_os("APSIDES_REACTIVE_REPORT") {
        let file = fs::File::create_new(path)?;
        serde_json::to_writer_pretty(file, report)?;
    }
    Ok(())
}

#[test]
#[ignore = "starts loopback kube-apiserver and etcd, requires the pinned compatibility cache"]
fn locked_bundles_reach_the_kubernetes_api() -> Result {
    let report = lab("api")?;
    let promotion = &report["gitPromotion"];
    assert_eq!(promotion["wave"], "pre-production");
    assert_eq!(promotion["effectCount"], 1);
    assert_eq!(promotion["readBack"], "verified");
    assert_eq!(promotion["remote"], false);
    for field in ["staleApproval", "conflict", "replay"] {
        assert_eq!(promotion[field], "held");
    }
    save(&report)
}

#[test]
#[ignore = "requires unprivileged network namespaces, API tools and the Argo and Redis caches"]
fn capacity_reaches_argo_cd() -> Result {
    let report = lab("argo")?;
    assert_eq!(report["fixtures"], 12);
    assert_eq!(report["invocations"], 26);
    assert_eq!(report["decision"]["replicas"], 3);
    assert_eq!(report["decision"]["hpa"], "held");
    assert_eq!(report["decision"]["stale"], "held");
    assert_eq!(report["replicas"], json!([2, 3, 1, 3]));
    assert_eq!(report["readiness"], "simulated");
    save(&report)
}

#[test]
#[ignore = "requires the verified Flux executables, Kubernetes API tools and chart archive"]
fn promotion_reaches_flux_controllers() -> Result {
    let report = lab("flux")?;
    let promotion = &report["gitPromotion"];
    let flux = &promotion["flux"];
    assert_eq!(promotion["effectCount"], 1);
    assert_eq!(promotion["readBack"], "verified");
    assert_eq!(flux["sourceCommit"], promotion["gitCommit"]);
    assert_eq!(flux["render"], promotion["render"]);
    assert_eq!(flux["staleRevision"], "held");
    assert_eq!(flux["conflict"], 409);
    assert_eq!(flux["applicationReadiness"], "untested");
    save(&report)
}

#[test]
#[ignore = "requires Docker with pinned images, local Kubernetes API tools and cached Gateway API"]
fn routing_with_local_application_traffic() -> Result {
    let report = lab("traffic")?;
    assert_eq!(
        report["blueGreen"]["switches"],
        json!(["blue", "green", "blue"])
    );
    assert_eq!(report["canary"]["weights"], json!([5, 25, 50, 100, 0]));
    assert_eq!(report["canary"]["abort"], "regression");
    assert_eq!(report["canary"]["dwell"], "simulated");
    assert_eq!(report["productionTouched"], false);
    save(&report)
}
