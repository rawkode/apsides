//! Exact source -> aps compile -> embedded controller bundle -> engine replay.
//! Source compilation does not authorize deployment or controller startup.
//! Effects, readiness, metrics and time are simulated: this proves the author's
//! workflow and bundle/IR contracts, not Kubernetes routing or crash recovery.
use compiler_core::{CompiledPlan, derive_surface, parse_and_validate};
use engine::{
    Limits, MiddlewareContext, MiddlewareEffect, MiddlewareInvocation, MiddlewareOutcome,
    MiddlewareProgress, MiddlewareSuccess, invoke_middleware_with_watchdog,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{fs, path::Path, process::Command, time::Duration};
use workflow::{Journal, RunIdentity, RunStatus};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct Example {
    _temporary: tempfile::TempDir,
    plan: CompiledPlan,
    bundle: String,
}

fn prepare_example() -> Result<Example> {
    let repository = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?;
    let temporary = tempfile::tempdir()?;
    let output = temporary.path().join("compiled");
    let result = Command::new(env!("CARGO_BIN_EXE_aps"))
        .args(["compile", "--source"])
        .arg(repository.join("examples/blue-green/program.tsx"))
        .arg("--output")
        .arg(&output)
        .output()?;
    if !result.status.success() {
        return Err(format!(
            "example source compilation failed: {}",
            String::from_utf8_lossy(&result.stderr)
        )
        .into());
    }
    let plan = parse_and_validate(&fs::read_to_string(output.join("ir.json"))?)?;
    let middleware = plan.ir.middlewares.first().ok_or("middleware missing")?;
    let bundle = fs::read_to_string(
        output
            .join("controller/src/middlewares")
            .join(format!("{}.js", middleware.id)),
    )?;
    assert_eq!(
        format!("{:x}", Sha256::digest(bundle.as_bytes())),
        middleware.bundle_sha256
    );
    let main = fs::read_to_string(output.join("controller/src/main.rs"))?;
    assert!(main.contains("runtime::start_with_middleware"));
    assert!(main.contains(&format!(
        "include_str!(\"middlewares/{}.js\")",
        middleware.id
    )));
    let manifest: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(output.join("manifest.json"))?)?;
    assert_eq!(
        manifest["files"][format!("controller/src/middlewares/{}.js", middleware.id)],
        format!("sha256:{}", middleware.bundle_sha256)
    );
    let surface: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(output.join("surface.json"))?)?;
    assert_eq!(surface, serde_json::to_value(derive_surface(&plan))?);
    Ok(Example {
        _temporary: temporary,
        plan,
        bundle,
    })
}

#[derive(Clone, Copy)]
enum Metrics {
    Healthy,
    Missing,
    TooFew,
    TooManyErrors,
    HttpFailure,
}

fn metric_response(metrics: Metrics, url: &str) -> MiddlewareSuccess {
    assert!(url.starts_with("https://prometheus.example.com/api/v1/query?query="));
    let ratio = if matches!(metrics, Metrics::TooManyErrors) {
        "0.05"
    } else {
        "0.005"
    };
    let body = if matches!(metrics, Metrics::Missing | Metrics::TooFew) {
        json!({"status":"success","data":{"resultType":"vector","result":[]}})
    } else {
        json!({"status":"success","data":{"resultType":"vector","result":[{"value":[1,ratio]}]}})
    };
    MiddlewareSuccess::Fetch {
        status: if matches!(metrics, Metrics::HttpFailure) {
            503
        } else {
            200
        },
        body: body.to_string(),
    }
}

fn run(
    example: &Example,
    active: Option<&str>,
    metrics: Metrics,
) -> Result<(RunStatus, Vec<MiddlewareEffect>)> {
    let middleware = example
        .plan
        .ir
        .middlewares
        .first()
        .ok_or("middleware missing")?;
    let context: MiddlewareContext =
        serde_json::from_value(platform::middleware_context_value(middleware)?)?;
    let mut journal = Journal::new(RunIdentity {
        cluster_binding: "example".into(),
        domain_id: example.plan.ir.domain.id.clone(),
        middleware_id: middleware.id.clone(),
        target_id: middleware.target.id.clone(),
        run_id: "simulated-run".into(),
        generation_id: "simulated-generation".into(),
        bundle_sha256: middleware.bundle_sha256.clone(),
        config_digest: context.digest()?,
        desired_revision: platform::middleware_desired_revision(middleware)?,
    })?;
    let mut effects = Vec::new();
    for _ in 0..32 {
        let outcome = invoke_middleware_with_watchdog(MiddlewareInvocation {
            bundle: &example.bundle,
            export: &middleware.export,
            context: context.clone(),
            journal: journal.clone(),
            limits: Limits {
                timeout: Duration::from_secs(5),
                max_heap_bytes: 64 * 1024 * 1024,
                max_array_buffer_bytes: 16 * 1024 * 1024,
                max_fetch_bytes_total: 4096,
                max_concurrent_fetches: 1,
            },
        })?;
        let command = match outcome {
            MiddlewareOutcome::Finished(journal) => return Ok((journal.status(), effects)),
            MiddlewareOutcome::Command(command) => command,
        };
        assert_eq!(
            command.progress,
            MiddlewareProgress::New,
            "each replay consumes recorded effects"
        );
        effects.push(command.effect.clone());
        if let MiddlewareEffect::Sleep { millis } = command.effect {
            assert_eq!(millis, 120_000);
            journal = journal.start_timer(journal.revision(), command.index, millis, 1000)?;
            journal =
                journal.complete_timer(journal.revision(), command.index, millis, 1000 + millis)?;
            continue;
        }
        let success = match &command.effect {
            MiddlewareEffect::Apply {
                variant_id,
                replicas,
            } => MiddlewareSuccess::Applied {
                variant_id: variant_id.clone(),
                uid: format!("uid-{variant_id}"),
                generation: 1,
                replicas: replicas.unwrap_or(context.target_replicas),
                revision: context.variants[0].revision.clone(),
            },
            MiddlewareEffect::Ready { .. } | MiddlewareEffect::ServiceRoute { .. } => {
                MiddlewareSuccess::Unit
            }
            MiddlewareEffect::ServiceTarget { .. } => MiddlewareSuccess::Target {
                variant_id: active.map(str::to_owned),
            },
            MiddlewareEffect::Fetch { url } => metric_response(metrics, url),
            MiddlewareEffect::Sleep { .. } => return Err("timer reached call executor".into()),
        };
        let arguments = command.effect.arguments()?;
        let operation = command.effect.operation();
        journal = journal.prepare_call(journal.revision(), command.index, operation, &arguments)?;
        journal =
            journal.dispatch_call(journal.revision(), command.index, operation, &arguments)?;
        journal = journal.complete_call(
            journal.revision(),
            command.index,
            operation,
            &arguments,
            success.outcome_for(&command.effect)?,
        )?;
    }
    Err("example exceeded its simulated effect budget".into())
}

#[test]
fn exact_custom_blue_green_source_has_reviewed_scope_and_replays_its_workflow() -> Result {
    let example = prepare_example()?;
    let middleware = example
        .plan
        .ir
        .middlewares
        .first()
        .ok_or("middleware missing")?;
    assert_eq!(
        example
            .plan
            .ir
            .resources
            .iter()
            .filter(|resource| resource.kind == "Deployment")
            .count(),
        2
    );
    assert_eq!(middleware.services.len(), 2);
    assert_eq!(middleware.service_reads.len(), 2);
    assert_eq!(middleware.apply_fields, ["spec.replicas"]);
    assert_eq!(middleware.egress[0].host, "prometheus.example.com");
    assert!(
        example
            .plan
            .indirect_risks
            .iter()
            .any(|risk| risk == "middleware-uncontrolled-routing")
    );
    let surface = derive_surface(&example.plan);
    assert_eq!(surface.middlewares.len(), 1);
    assert_eq!(surface.middlewares[0].services.len(), 2);
    assert_eq!(surface.middlewares[0].apply_fields, ["spec.replicas"]);
    let variant = |key: &str| {
        middleware
            .variants
            .iter()
            .find(|variant| variant.key == key)
            .map(|variant| variant.resource.as_str())
            .ok_or("variant missing")
    };
    let green = variant("green")?;
    let blue = variant("blue")?;
    let service = middleware.config["service"]["$resource"]
        .as_str()
        .ok_or("Service missing")?;
    let preview = middleware.config["preview"]["$resource"]
        .as_str()
        .ok_or("preview missing")?;

    let (status, initial) = run(&example, None, Metrics::Healthy)?;
    assert_eq!(status, RunStatus::Succeeded);
    assert_eq!(initial.len(), 4);
    assert!(
        matches!(&initial[1],MiddlewareEffect::Apply {variant_id,replicas:None} if variant_id==green)
    );
    assert!(
        matches!(&initial[3],MiddlewareEffect::ServiceRoute {service_id,variant_id} if service_id==service&&variant_id==green)
    );
    for (active, next) in [(green, blue), (blue, green)] {
        let (status, update) = run(&example, Some(active), Metrics::Healthy)?;
        assert_eq!(status, RunStatus::Succeeded);
        assert!(
            matches!(&update[1],MiddlewareEffect::Apply {variant_id,replicas:Some(1)} if variant_id==next)
        );
        assert!(
            matches!(&update[3],MiddlewareEffect::ServiceRoute {service_id,variant_id} if service_id==preview&&variant_id==next)
        );
        assert!(
            matches!(update.last(),Some(MiddlewareEffect::ServiceRoute {service_id,variant_id}) if service_id==service&&variant_id==next)
        );
        assert_eq!(
            update
                .iter()
                .filter(|effect| matches!(effect, MiddlewareEffect::Fetch { .. }))
                .count(),
            1
        );
        assert!(update.iter().any(|effect|matches!(effect,MiddlewareEffect::Apply {variant_id,replicas:None} if variant_id==next)));
    }
    for metrics in [
        Metrics::Missing,
        Metrics::TooFew,
        Metrics::TooManyErrors,
        Metrics::HttpFailure,
    ] {
        let (status, rejected) = run(&example, Some(green), metrics)?;
        assert_eq!(status, RunStatus::Failed);
        assert!(!rejected.iter().any(|effect|matches!(effect,MiddlewareEffect::ServiceRoute {service_id,..} if service_id==service)));
        assert!(
            !rejected
                .iter()
                .any(|effect| matches!(effect, MiddlewareEffect::Apply { replicas: None, .. }))
        );
    }
    Ok(())
}
