//! Test-only bridge to the disposable API in examples/fleet/signals. Use the
//! actual production loop, watchers, authority checks, V8 and inventory store.
//! The harness supplies the initial protected objects and a loopback client.
use super::*;
use std::{fs, path::Path};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Lab {
    artifact: std::path::PathBuf,
    ir_digest: String,
    generation: String,
    transition: String,
    release_digest: String,
    service_account: String,
    output_uid: String,
    api_port: u16,
    status_port: u16,
}

fn build_activation(
    plan: &CompiledPlan,
    policy: &PolicyState,
    lab: &Lab,
) -> TestResult<ActivationState> {
    let domain = &plan.ir.domain;
    let mut claims = Vec::new();
    for resource in &plan.ir.resources {
        let uid = (resource.id == "refresh-result").then(|| lab.output_uid.clone());
        claims.push(ApprovedClaim {
            allow_create: uid.is_none(),
            claim: ProtectedClaim {
                identity: deploy::resource_identity(resource)?,
                domain_id: domain.id.clone(),
                generation_id: lab.generation.clone(),
                transition_id: lab.transition.clone(),
                state: ClaimState::Active,
                uid,
            },
            deletion_policy: resource.lifecycle.protected_policy(),
        });
    }
    Ok(ActivationState {
        schema_version: SCHEMA_VERSION.into(),
        binding: RuntimeBinding {
            domain_id: domain.id.clone(),
            cluster_binding: domain.cluster_binding.clone(),
            generation_id: lab.generation.clone(),
            build_digest: lab.release_digest.clone(),
            ir_digest: plan.ir_digest.clone(),
            policy_digest: digest(policy)?,
            capability_digest: digest(&plan.capabilities)?,
            service_account_name: lab.service_account.clone(),
            controller_image: format!("example.invalid/runtime@{}", lab.release_digest),
            max_handler_heap_bytes: plan.ir.handlers[0].max_heap_bytes,
        },
        status: ActivationStatus::Active,
        approved_claims: claims,
        approved_removals: vec![],
        rollout_key_id: None,
    })
}

fn documents(
    root: &Path,
    plan: &CompiledPlan,
    policy: &PolicyState,
    active: &ActivationState,
) -> TestResult {
    // The harness fills the UID and resourceVersion after creating activation.
    let inventory = RuntimeInventory {
        schema_version: SCHEMA_VERSION.into(),
        binding: active.binding.clone(),
        activation_uid: String::new(),
        activation_resource_version: String::new(),
        observations: vec![],
        conditions: vec![],
        drained: false,
    };
    let data = json!({"policy":policy, "activation":active, "inventory":inventory,
                      "permissions":plan.capabilities});
    fs::write(root.join("bootstrap.json"), serde_json::to_vec(&data)?)?;
    Ok(())
}

// All sockets and the explicit test credential belong to a disposable local
// control plane. There is no kubeconfig lookup or production startup switch.
fn client(root: &Path, port: u16, token: &str) -> TestResult<Client> {
    crate::install_rustls_provider()?;
    let mut config = Config::new(format!("https://127.0.0.1:{port}").parse()?);
    config.root_cert = Some(parse_ca_der(&fs::read(root.join("api.crt"))?)?);
    config.auth_info.token = Some(fs::read_to_string(root.join(token))?.into());
    config.default_retry = false;
    Ok(Client::try_from(config)?)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "started by the disposable Kubernetes signal lab"]
async fn reconcile_signals() -> TestResult {
    let root = std::path::PathBuf::from(std::env::var("APSIDES_SIGNAL_LAB")?);
    let lab: Lab = serde_json::from_slice(&fs::read(root.join("lab.json"))?)?;
    if std::env::var("APSIDES_SIGNAL_MODE")? == "release-field" {
        let example = plan()?;
        let api = client(&root, lab.api_port, "shared.token")?;
        let kube = KubeRuntimeClient::from_client(api, 2, &example.ir.domain.id);
        let resource = &example.ir.resources[0];
        kube.apply_ssa(resource, &resource.desired).await?;
        return Ok(());
    }
    let plan = parse_and_validate(&fs::read_to_string(lab.artifact.join("ir.json"))?)?;
    assert_eq!(plan.ir_digest, lab.ir_digest);
    assert_eq!(plan.ir.handlers.len(), 1);
    let handler = &plan.ir.handlers[0];
    assert_eq!(handler.id, "refresh");
    assert!(handler.egress.is_empty());
    let bundle = fs::read_to_string(lab.artifact.join("controller/src/handlers/refresh.js"))?;
    // Match the static lifetime of one embedded bundle per test process.
    let source: &'static str = bundle.leak();
    let handlers = Box::leak(Box::new([("refresh", source)]));
    crate::verify_embedded_handlers(&plan, handlers)?;
    let policy = policy(&plan);
    let active = build_activation(&plan, &policy, &lab)?;
    let config = ProductionConfig {
        api_access: ApiAccess::Proxy,
        control_namespace: plan.ir.domain.control_namespace.clone(),
        binding: active.binding.clone(),
        poll_interval_millis: 450,
        base_backoff_millis: 200,
        max_backoff_millis: 1_000,
        min_mutation_interval_millis: 10,
        diagnostics_bind: ([127, 0, 0, 1], lab.status_port).into(),
    };
    validate_production_config(&plan, &config)?;
    if std::env::var("APSIDES_SIGNAL_MODE")? == "bootstrap" {
        return documents(&root, &plan, &policy, &active);
    }
    assert_eq!(std::env::var("APSIDES_SIGNAL_MODE")?, "run");
    let api = client(&root, lab.api_port, "writer.token")?;
    engine::ensure_platform_initialized();
    run_production_with_client(&plan, config, api, "", handlers, LockdownState::NoneFixture)
        .await?;
    Ok(())
}
