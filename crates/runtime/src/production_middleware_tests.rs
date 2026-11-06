use super::*;
use crate::production::{Diagnostics, ProductionConfig};
use crate::{KubeRuntimeClient, LockdownState};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use compiler_core::{PermissionCeiling, canonical_bytes, digest, parse_and_validate};
use deploy::{ClaimState, ProtectedClaim, RuntimeObservation};
use http::{Method, Request, Response, StatusCode};
use http_body_util::BodyExt;
use kube::{Client, client::Body};
use platform::{
    ActivationState, ActivationStatus, ApprovedClaim, PolicyState, RuntimeAuthority,
    RuntimeBinding, SCHEMA_VERSION,
};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, convert::Infallible, sync::Arc, time::Duration};
use tokio::sync::{Mutex, Notify};
use tower::service_fn;
use workflow::{CallStatus, Journal};

const BUNDLE: &str = r"export default async function rollout(ctx) {
    const [green, blue] = ctx.target.variants('green', 'blue');
    await blue.apply();
    await ctx.resource(ctx.config.service).routeTo(blue);
}";
const WAIT_BUNDLE: &str = r"export default async function rollout(ctx) {
    const [green, blue] = ctx.target.variants('green', 'blue');
    await blue.apply();
    await blue.ready();
    await ctx.resource(ctx.config.service).routeTo(blue);
}";
static WAIT_BUNDLES: [(&str, &str); 1] = [("api-middleware", WAIT_BUNDLE)];
const SECRET_NAME: &str = "apsides-workflow-example-api-middleware";
const SERVICE_UID: &str = "service-uid";
const BLUE_UID: &str = "blue-uid";
type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn plan(bundle: &str) -> TestResult<CompiledPlan> {
    let source = json!({"file":"app.tsx","line":1,"column":1});
    let target = json!({"id":"api","apiVersion":"apps/v1","kind":"Deployment","name":"api","namespace":"workload",
        "desired":{"apiVersion":"apps/v1","kind":"Deployment","metadata":{"name":"api","namespace":"workload"},
        "spec":{"replicas":1,"selector":{"matchLabels":{"app":"api"}},"template":{"metadata":{"labels":{"app":"api"}},"spec":{"containers":[{"name":"api","image":"example:v1"}]}}}},
        "lifecycle":{"deletionPolicy":"orphan"},"source":source});
    let variant = |key: &str| {
        let mut value = target.clone();
        value["id"] = json!(format!("api-{key}"));
        value["name"] = json!(format!("api-{key}"));
        value["desired"]["metadata"]["name"] = json!(format!("api-{key}"));
        for path in ["selector", "template"] {
            let labels = if path == "selector" {
                &mut value["desired"]["spec"]["selector"]["matchLabels"]
            } else {
                &mut value["desired"]["spec"]["template"]["metadata"]["labels"]
            };
            labels["apsides.dev/middleware"] = json!("api-middleware");
            labels["apsides.dev/variant"] = json!(key);
        }
        value["middlewareOwner"] = json!("api-middleware");
        value
    };
    let input = json!({"schemaVersion":"apsides.dev/ir/v2","testOnly":false,
        "domain":{"id":"example","namespace":"workload","controlNamespace":"control","clusterBinding":"cluster-a","policyRef":"platform/example","enforcement":"api-bound","minKubernetesVersion":"1.34",
            "budgets":{"maxResources":16,"maxInputs":8,"maxReactions":8,"maxObjectBytes":262_144,"maxQueueDepth":8,"maxConcurrentRequests":2}},
        "resources":[variant("green"),variant("blue"),{"id":"frontend","apiVersion":"v1","kind":"Service","name":"frontend","namespace":"workload",
            "desired":{"apiVersion":"v1","kind":"Service","metadata":{"name":"frontend","namespace":"workload"},"spec":{"selector":{"app":"api"},"ports":[{"port":80}]}},
            "middlewareSelectorOwner":"api-middleware","lifecycle":{"deletionPolicy":"orphan"},"source":source}],
        "inputs":[],"reactions":[],"handlers":[],"outputs":[],
        "middlewares":[{"id":"api-middleware","target":target,"module":"rollout.ts","export":"default","config":{"service":{"$resource":"frontend"}},
            "variants":[{"key":"green","resource":"api-green"},{"key":"blue","resource":"api-blue"}],"applyFields":["spec.replicas"],"services":["frontend"],"serviceReads":["frontend"],"egress":[],"bundleSha256":format!("{:x}", Sha256::digest(bundle.as_bytes())),"source":source}],
        "provenance":{"compiler":"apsides/0.1","inputs":[{"path":"app.tsx","sha256":"0".repeat(64)},{"path":"rollout.ts","sha256":"1".repeat(64)}]}});
    Ok(parse_and_validate(&input.to_string())?)
}

fn control_object(name: &str, state: &impl Serialize, uid: &str, rv: &str) -> TestResult<Value> {
    Ok(
        json!({"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":name,"namespace":"control","uid":uid,"resourceVersion":rv},"data":{"state.json":serde_json::to_string(state)?}}),
    )
}

fn managed_fields(api_version: &str) -> Value {
    json!([{"manager":"apsides-example","operation":"Apply","apiVersion":api_version,"fieldsType":"FieldsV1","fieldsV1":{"f:spec":{}}}])
}

struct FakeState {
    activation: Value,
    policy: Value,
    secret: MiddlewareState,
    secret_rv: u64,
    service: Value,
    deployment: Value,
    lose_completion: bool,
    lose_completion_response: bool,
    service_writes: Vec<(String, String, bool)>, // variant, requested RV, applied
}
struct FakeApi {
    state: Mutex<FakeState>,
    pause_stale: bool,
    stale_entered: Notify,
    release_stale: Notify,
}

fn response(status: StatusCode, value: &Value) -> Response<Body> {
    let mut response = Response::new(Body::from(value.to_string().into_bytes()));
    *response.status_mut() = status;
    response.headers_mut().insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("application/json"),
    );
    response
}
fn conflict() -> Response<Body> {
    response(
        StatusCode::CONFLICT,
        &json!({"apiVersion":"v1","kind":"Status","status":"Failure","reason":"Conflict","message":"version conflict","code":409}),
    )
}
fn missing() -> Response<Body> {
    response(
        StatusCode::NOT_FOUND,
        &json!({"apiVersion":"v1","kind":"Status","status":"Failure","reason":"NotFound","code":404}),
    )
}
fn secret_object(state: &FakeState) -> TestResult<Value> {
    Ok(
        json!({"apiVersion":"v1","kind":"Secret","type":"Opaque","metadata":{"name":SECRET_NAME,"namespace":"control","uid":"secret-uid","resourceVersion":state.secret_rv.to_string()},"data":{"state.json":STANDARD.encode(canonical_bytes(&state.secret)?)}}),
    )
}
fn projected(current: &Value, request: &Value) -> Value {
    let mut object = current.clone();
    object["spec"] = request["spec"].clone();
    object
}
fn variant_selector(value: &Value) -> &str {
    value
        .pointer("/spec/selector/apsides.dev~1variant")
        .and_then(Value::as_str)
        .unwrap_or("")
}
fn metadata<'a>(value: &'a Value, key: &str) -> &'a str {
    value
        .pointer(&format!("/metadata/{key}"))
        .and_then(Value::as_str)
        .unwrap_or("")
}

impl FakeApi {
    #[allow(
        clippy::too_many_lines,
        reason = "the fixture models one stateful Kubernetes transport"
    )]
    async fn respond(&self, request: Request<Body>) -> TestResult<Response<Body>> {
        let (parts, body) = request.into_parts();
        let bytes = body.collect().await?.to_bytes();
        let input: Value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        let path = parts.uri.path();
        let query = parts.uri.query().unwrap_or("");
        let service_patch = parts.method == Method::PATCH && path.ends_with("/services/frontend");
        let dry = query.contains("dryRun=All");
        if self.pause_stale && service_patch && !dry && variant_selector(&input) == "green" {
            self.stale_entered.notify_one();
            self.release_stale.notified().await;
        }
        let mut state = self.state.lock().await;
        if parts.method == Method::GET && path.ends_with("/configmaps/apsides-activation-example") {
            return Ok(response(StatusCode::OK, &state.activation));
        }
        if parts.method == Method::GET && path.ends_with("/configmaps/apsides-policy-example") {
            return Ok(response(StatusCode::OK, &state.policy));
        }
        if path.ends_with(&format!("/secrets/{SECRET_NAME}")) {
            if parts.method == Method::GET {
                return Ok(response(StatusCode::OK, &secret_object(&state)?));
            }
            if parts.method == Method::PUT {
                if metadata(&input, "uid") != "secret-uid"
                    || metadata(&input, "resourceVersion") != state.secret_rv.to_string()
                {
                    return Ok(conflict());
                }
                let encoded = input
                    .pointer("/data/state.json")
                    .and_then(Value::as_str)
                    .ok_or("secret payload missing")?;
                let next: MiddlewareState = serde_json::from_slice(&STANDARD.decode(encoded)?)?;
                if state.lose_completion
                    && next.selectors[0].target_resource_id.as_deref() == Some("api-blue")
                {
                    state.lose_completion = false;
                    return Ok(conflict());
                }
                state.secret = next;
                state.secret_rv += 1;
                if state.lose_completion_response
                    && state.secret.selectors[0].target_resource_id.as_deref() == Some("api-blue")
                {
                    state.lose_completion_response = false;
                    return Ok(response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        &json!({"apiVersion":"v1","kind":"Status","status":"Failure","reason":"Timeout","code":500}),
                    ));
                }
                return Ok(response(StatusCode::OK, &secret_object(&state)?));
            }
        }
        if parts.method == Method::GET && path.ends_with("/services/frontend") {
            return Ok(response(StatusCode::OK, &state.service));
        }
        if parts.method == Method::GET && path.ends_with("/services") {
            return Ok(response(
                StatusCode::OK,
                &json!({"apiVersion":"v1","kind":"ServiceList","metadata":{"resourceVersion":"200"},"items":[state.service]}),
            ));
        }
        if parts.method == Method::GET && path.ends_with("/deployments/api-blue") {
            return Ok(response(StatusCode::OK, &state.deployment));
        }
        if parts.method == Method::GET && path.ends_with("/deployments") {
            return Ok(response(
                StatusCode::OK,
                &json!({"apiVersion":"apps/v1","kind":"DeploymentList","metadata":{"resourceVersion":"200"},"items":[state.deployment]}),
            ));
        }
        if service_patch {
            let variant = variant_selector(&input).to_owned();
            let requested_rv = metadata(&input, "resourceVersion").to_owned();
            if metadata(&input, "uid") != SERVICE_UID
                || requested_rv != metadata(&state.service, "resourceVersion")
            {
                if !dry {
                    state.service_writes.push((variant, requested_rv, false));
                }
                return Ok(conflict());
            }
            let mut next = projected(&state.service, &input);
            if !dry {
                let rv = metadata(&state.service, "resourceVersion").parse::<u64>()? + 1;
                next["metadata"]["resourceVersion"] = json!(rv.to_string());
                state.service = next.clone();
                state.service_writes.push((variant, requested_rv, true));
            }
            return Ok(response(StatusCode::OK, &next));
        }
        if parts.method == Method::PATCH && path.ends_with("/deployments/api-blue") {
            if metadata(&input, "uid") != BLUE_UID
                || metadata(&input, "resourceVersion")
                    != metadata(&state.deployment, "resourceVersion")
            {
                return Ok(conflict());
            }
            let mut next = projected(&state.deployment, &input);
            if !dry {
                let rv = metadata(&state.deployment, "resourceVersion").parse::<u64>()? + 1;
                next["metadata"]["resourceVersion"] = json!(rv.to_string());
                state.deployment = next.clone();
            }
            return Ok(response(StatusCode::OK, &next));
        }
        Ok(missing())
    }
}

fn client(fake: Arc<FakeApi>) -> Client {
    Client::new(
        service_fn(move |request: Request<Body>| {
            let fake = Arc::clone(&fake);
            async move {
                Ok::<_, Infallible>(match fake.respond(request).await {
                    Ok(response) => response,
                    Err(error) => response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        &json!({"error":error.to_string()}),
                    ),
                })
            }
        }),
        "control",
    )
}

fn controller(
    plan: &CompiledPlan,
    activation: &ActivationState,
    client: Client,
) -> TestResult<ProductionController> {
    use crate::production::ApiAccess;
    use std::sync::atomic::AtomicBool;
    let config = ProductionConfig {
        api_access: ApiAccess::Proxy,
        control_namespace: "control".into(),
        binding: activation.binding.clone(),
        poll_interval_millis: 100,
        base_backoff_millis: 100,
        max_backoff_millis: 1_000,
        min_mutation_interval_millis: 1,
        diagnostics_bind: "127.0.0.1:0".parse()?,
    };
    Ok(ProductionController {
        plan: plan.clone(),
        authority: RuntimeAuthority::new(client.clone(), "control", activation.binding.clone())?,
        kube: KubeRuntimeClient::from_client(client, 2, "example"),
        diagnostics: Arc::new(Diagnostics::new(
            &activation.binding,
            LockdownState::Landlock,
        )),
        terminating: Arc::new(AtomicBool::new(false)),
        last_mutation: Mutex::new(None),
        last_successful_apply: Mutex::new(BTreeMap::new()),
        handler_runtime: None,
        middleware_runtime: None,
        config,
    })
}

struct Fixture {
    plan: CompiledPlan,
    activation: ActivationState,
    inventory: Versioned<RuntimeInventory>,
    fake: Arc<FakeApi>,
    bundle: &'static str,
}
impl Fixture {
    fn controller(&self) -> TestResult<ProductionController> {
        controller(&self.plan, &self.activation, client(Arc::clone(&self.fake)))
    }
    fn driver(&self) -> TestResult<MiddlewareDriver> {
        let middleware = &self.plan.ir.middlewares[0];
        let identity = platform::middleware_run_identity(&self.activation.binding, middleware)?;
        let context = serde_json::from_value(platform::middleware_context_value(middleware)?)?;
        Ok(MiddlewareDriver::new(
            identity,
            self.bundle.into(),
            "default".into(),
            context,
            engine::Limits {
                timeout: Duration::from_secs(5),
                max_heap_bytes: 64 * 1024 * 1024,
                max_array_buffer_bytes: 16 * 1024 * 1024,
                max_fetch_bytes_total: 0,
                max_concurrent_fetches: 0,
            },
        ))
    }
}

#[allow(
    clippy::too_many_lines,
    reason = "the fixture binds the plan, authority and API state"
)]
fn fixture(lose_completion: bool, pause_stale: bool) -> TestResult<Fixture> {
    fixture_for(BUNDLE, lose_completion, pause_stale)
}

#[allow(
    clippy::too_many_lines,
    reason = "the fixture binds the plan, authority and API state"
)]
fn fixture_for(
    bundle: &'static str,
    lose_completion: bool,
    pause_stale: bool,
) -> TestResult<Fixture> {
    let plan = plan(bundle)?;
    let ceiling = PermissionCeiling {
        policy_ref: plan.ir.domain.policy_ref.clone(),
        domain_id: plan.ir.domain.id.clone(),
        cluster_binding: plan.ir.domain.cluster_binding.clone(),
        workload_namespace: plan.ir.domain.namespace.clone(),
        control_namespace: plan.ir.domain.control_namespace.clone(),
        capabilities: plan.capabilities.clone(),
        accepted_enforcement_gaps: plan.enforcement_gaps.clone(),
        accepted_indirect_risks: plan.indirect_risks.clone(),
    };
    let policy = PolicyState {
        image_pull_secrets: vec![],
        schema_version: SCHEMA_VERSION.into(),
        runtime_ceiling: ceiling.clone(),
        cleanup_ceiling: ceiling,
    };
    let binding = RuntimeBinding {
        domain_id: "example".into(),
        cluster_binding: "cluster-a".into(),
        generation_id: "generation-a".into(),
        build_digest: format!("sha256:{}", "a".repeat(64)),
        ir_digest: plan.ir_digest.clone(),
        policy_digest: digest(&policy)?,
        capability_digest: digest(&plan.capabilities)?,
        service_account_name: "apsides-example-generation-a".into(),
        controller_image: format!("example.invalid/controller@sha256:{}", "b".repeat(64)),
        max_handler_heap_bytes: compiler_core::MAX_HANDLER_HEAP_BYTES,
    };
    let claims: Vec<_> = plan
        .ir
        .resources
        .iter()
        .map(|resource| {
            let uid = match resource.id.as_str() {
                "frontend" => SERVICE_UID,
                "api-blue" => BLUE_UID,
                _ => "green-uid",
            };
            Ok(ApprovedClaim {
                claim: ProtectedClaim {
                    identity: super::super::identity(resource)?,
                    domain_id: "example".into(),
                    generation_id: "generation-a".into(),
                    transition_id: "transition-a".into(),
                    state: ClaimState::Active,
                    uid: Some(uid.into()),
                },
                deletion_policy: resource.lifecycle.deletion_policy,
                allow_create: false,
            })
        })
        .collect::<TestResult<_>>()?;
    let activation = ActivationState {
        schema_version: SCHEMA_VERSION.into(),
        binding: binding.clone(),
        status: ActivationStatus::Active,
        approved_claims: claims,
        rollout_key_id: None,
        middleware_state_uids: BTreeMap::from([("api-middleware".into(), "secret-uid".into())]),
    };
    let mut state = MiddlewareState::initial(binding.clone(), &plan.ir.middlewares[0])?;
    state.selectors[0].target_resource_id = Some("api-green".into());
    state.validate(&binding, &plan.ir.middlewares[0])?;
    let blue = plan
        .ir
        .resources
        .iter()
        .find(|resource| resource.id == "api-blue")
        .ok_or("blue missing")?;
    let revision = platform::middleware_desired_revision(&plan.ir.middlewares[0])?;
    let mut deployment = variant_desired(&plan.ir.middlewares[0], blue, None, &revision, 262_144)?;
    deployment["metadata"]["uid"] = json!(BLUE_UID);
    deployment["metadata"]["resourceVersion"] = json!("5");
    deployment["metadata"]["generation"] = json!(7);
    deployment["metadata"]["managedFields"] = managed_fields("apps/v1");
    deployment["status"] = json!({"observedGeneration":7,"replicas":1,"updatedReplicas":1,"readyReplicas":1,"availableReplicas":1});
    let service = json!({"apiVersion":"v1","kind":"Service","metadata":{"name":"frontend","namespace":"workload","uid":SERVICE_UID,"resourceVersion":"7","managedFields":managed_fields("v1")},
        "spec":{"selector":{"app":"api","apsides.dev/middleware":"api-middleware","apsides.dev/variant":"green"},"ports":[{"port":81}]}});
    let inventory = Versioned {
        value: RuntimeInventory {
            schema_version: SCHEMA_VERSION.into(),
            binding,
            activation_uid: "activation-uid".into(),
            activation_resource_version: "11".into(),
            observations: Vec::<RuntimeObservation>::new(),
            conditions: vec![],
            drained: false,
        },
        uid: "inventory-uid".into(),
        resource_version: "12".into(),
    };
    let fake = Arc::new(FakeApi {
        state: Mutex::new(FakeState {
            activation: control_object(
                "apsides-activation-example",
                &activation,
                "activation-uid",
                "11",
            )?,
            policy: control_object("apsides-policy-example", &policy, "policy-uid", "12")?,
            secret: state,
            secret_rv: 10,
            service,
            deployment,
            lose_completion,
            lose_completion_response: false,
            service_writes: vec![],
        }),
        pause_stale,
        stale_entered: Notify::new(),
        release_stale: Notify::new(),
    });
    Ok(Fixture {
        plan,
        activation,
        inventory,
        fake,
        bundle,
    })
}

async fn advance(
    fixture: &Fixture,
    controller: &ProductionController,
    driver: &mut MiddlewareDriver,
    inventory: &mut Versioned<RuntimeInventory>,
    clock: &SystemMiddlewareClock,
) -> Result<DriverProgress, DriverError> {
    let mut host = ProductionHost {
        controller,
        inventory,
        middleware: &fixture.plan.ir.middlewares[0],
        resolver: None,
    };
    driver.advance(&mut host, clock).await
}

#[tokio::test]
async fn lost_route_checkpoint_blocks_without_replaying_or_undoing_the_route() -> TestResult {
    let fixture = fixture(true, false)?;
    let controller = fixture.controller()?;
    let mut inventory = fixture.inventory.clone();
    let mut driver = fixture.driver()?;
    let clock = SystemMiddlewareClock::new();
    for _ in 0..4 {
        assert_eq!(
            advance(&fixture, &controller, &mut driver, &mut inventory, &clock).await?,
            DriverProgress::Advanced
        );
    }
    assert_eq!(
        advance(&fixture, &controller, &mut driver, &mut inventory, &clock).await,
        Err(DriverError::Host)
    );
    let recorded_journal = {
        let state = fixture.fake.state.lock().await;
        assert_eq!(variant_selector(&state.service), "blue");
        assert_eq!(state.service_writes.len(), 1);
        assert_eq!(
            state.secret.selectors[0].target_resource_id.as_deref(),
            Some("api-green")
        );
        let identity = platform::middleware_run_identity(
            &fixture.activation.binding,
            &fixture.plan.ir.middlewares[0],
        )?;
        let journal = Journal::from_bytes(
            state
                .secret
                .journal
                .as_ref()
                .ok_or("missing journal")?
                .as_bytes(),
            &identity,
        )?;
        let effect = MiddlewareEffect::ServiceRoute {
            service_id: "frontend".into(),
            variant_id: "api-blue".into(),
        };
        assert_eq!(
            journal.call_status(1, effect.operation(), &effect.arguments()?)?,
            CallStatus::Dispatched
        );
        state.secret.journal.clone()
    };
    let observer = fixture.controller()?;
    let mut restarted = fixture.driver()?;
    assert_eq!(
        advance(&fixture, &observer, &mut restarted, &mut inventory, &clock).await,
        Err(DriverError::Host)
    );
    let verified = observer.authority.verify(&fixture.plan).await?;
    observer.reconcile(None, &verified, &mut inventory).await?;
    let state = fixture.fake.state.lock().await;
    assert_eq!(variant_selector(&state.service), "blue");
    assert_eq!(state.service_writes.len(), 1);
    assert_eq!(state.secret.journal, recorded_journal);
    Ok(())
}

#[tokio::test]
async fn stale_reconcile_cannot_undo_a_concurrent_route() -> TestResult {
    let fixture = fixture(false, true)?;
    let stale_controller = fixture.controller()?;
    let verified = stale_controller.authority.verify(&fixture.plan).await?;
    let mut stale_inventory = fixture.inventory.clone();
    let stale_task = tokio::spawn(async move {
        stale_controller
            .reconcile(None, &verified, &mut stale_inventory)
            .await
    });
    tokio::time::timeout(
        Duration::from_secs(5),
        fixture.fake.stale_entered.notified(),
    )
    .await?;
    let winner = fixture.controller()?;
    let mut inventory = fixture.inventory.clone();
    let mut driver = fixture.driver()?;
    let clock = SystemMiddlewareClock::new();
    for _ in 0..5 {
        assert_eq!(
            advance(&fixture, &winner, &mut driver, &mut inventory, &clock).await?,
            DriverProgress::Advanced
        );
    }
    {
        let state = fixture.fake.state.lock().await;
        assert_eq!(variant_selector(&state.service), "blue");
        assert_eq!(
            state.secret.selectors[0].target_resource_id.as_deref(),
            Some("api-blue")
        );
    }
    fixture.fake.release_stale.notify_one();
    let stale_result = tokio::time::timeout(Duration::from_secs(5), stale_task).await???;
    assert!(
        stale_result
            .conditions
            .iter()
            .any(|condition| condition.reason_code == "field-or-version-conflict")
    );
    let state = fixture.fake.state.lock().await;
    assert_eq!(variant_selector(&state.service), "blue");
    assert!(
        state
            .service_writes
            .iter()
            .any(|(variant, rv, applied)| variant == "blue" && rv == "7" && *applied)
    );
    assert!(
        state
            .service_writes
            .iter()
            .any(|(variant, rv, applied)| variant == "green" && rv == "7" && !*applied)
    );
    Ok(())
}

#[tokio::test]
async fn lost_completion_response_replays_the_committed_route_without_reapplying() -> TestResult {
    let fixture = fixture(false, false)?;
    fixture.fake.state.lock().await.lose_completion_response = true;
    let controller = fixture.controller()?;
    let mut inventory = fixture.inventory.clone();
    let mut driver = fixture.driver()?;
    let clock = SystemMiddlewareClock::new();
    for _ in 0..4 {
        assert_eq!(
            advance(&fixture, &controller, &mut driver, &mut inventory, &clock).await?,
            DriverProgress::Advanced
        );
    }
    assert_eq!(
        advance(&fixture, &controller, &mut driver, &mut inventory, &clock).await,
        Err(DriverError::Host)
    );
    {
        let state = fixture.fake.state.lock().await;
        assert_eq!(variant_selector(&state.service), "blue");
        assert_eq!(
            state.secret.selectors[0].target_resource_id.as_deref(),
            Some("api-blue")
        );
        assert_eq!(state.service_writes.len(), 1);
    }
    let observer = fixture.controller()?;
    let mut restarted = fixture.driver()?;
    assert_eq!(
        advance(&fixture, &observer, &mut restarted, &mut inventory, &clock).await?,
        DriverProgress::Succeeded
    );
    let state = fixture.fake.state.lock().await;
    assert_eq!(variant_selector(&state.service), "blue");
    assert_eq!(state.service_writes.len(), 1);
    Ok(())
}

#[tokio::test]
async fn route_rejects_an_otherwise_ready_zero_replica_variant() -> TestResult {
    let fixture = fixture(false, false)?;
    let controller = fixture.controller()?;
    let mut inventory = fixture.inventory.clone();
    let middleware = &fixture.plan.ir.middlewares[0];
    let identity = platform::middleware_run_identity(&fixture.activation.binding, middleware)?;
    let effect = MiddlewareEffect::Apply {
        variant_id: "api-blue".into(),
        replicas: Some(0),
    };
    let args = effect.arguments()?;
    let journal = Journal::new(identity.clone())?.prepare_call(0, 0, effect.operation(), &args)?;
    let journal = journal.dispatch_call(1, 0, effect.operation(), &args)?;
    let result = MiddlewareSuccess::Applied {
        variant_id: "api-blue".into(),
        uid: BLUE_UID.into(),
        generation: 7,
        replicas: 0,
        revision: identity.desired_revision.clone(),
    };
    let journal = journal.complete_call(
        2,
        0,
        effect.operation(),
        &args,
        result.outcome_for(&effect)?,
    )?;
    let mut state = fixture.fake.state.lock().await;
    state.deployment["spec"]["replicas"] = json!(0);
    state.deployment["status"] = json!({"observedGeneration":7,"replicas":0,"updatedReplicas":0,"readyReplicas":0,"availableReplicas":0});
    state.secret.journal = Some(String::from_utf8(journal.to_bytes()?)?);
    state.secret.applied.push(MiddlewareApplied {
        variant_id: "api-blue".into(),
        uid: BLUE_UID.into(),
        generation: 7,
        replicas: 0,
        revision: identity.desired_revision,
    });
    let zero = state.secret.clone();
    drop(state);
    zero.validate(&fixture.activation.binding, middleware)?;
    let mut host = ProductionHost {
        controller: &controller,
        inventory: &mut inventory,
        middleware,
        resolver: None,
    };
    assert!(host.is_ready(&zero, "api-blue").await?);
    assert!(
        matches!(host.route_service(&zero, "frontend", "api-blue").await?, EffectResult::Failure { code } if code == "TARGET_NOT_READY")
    );
    let state = fixture.fake.state.lock().await;
    assert_eq!(variant_selector(&state.service), "green");
    assert!(state.service_writes.is_empty());
    Ok(())
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "covers advancing, waiting, degraded and ready diagnostics"
)]
async fn pending_workflow_reports_progress_and_controller_remains_ready() -> TestResult {
    let fixture = fixture_for(WAIT_BUNDLE, false, false)?;
    let mut controller = fixture.controller()?;
    controller.middleware_runtime = Some(Mutex::new(MiddlewareRuntime::new(
        &fixture.plan,
        &fixture.activation.binding,
        &WAIT_BUNDLES,
        "",
    )?));
    {
        let mut state = fixture.fake.state.lock().await;
        state.deployment["status"]["readyReplicas"] = json!(0);
        state.deployment["status"]["availableReplicas"] = json!(0);
    }
    let verified = controller.authority.verify(&fixture.plan).await?;
    let mut inventory = fixture.inventory.clone();
    let mut last_reason = None;
    for _ in 0..4 {
        let cycle = controller
            .reconcile(None, &verified, &mut inventory)
            .await?;
        assert_eq!(cycle.conditions.len(), 1);
        assert_eq!(cycle.conditions[0].reason_code, "middleware-pending");
        assert!(!super::super::conditions_require_backoff(&cycle.conditions));
        controller
            .record_cycle(&cycle.conditions, &mut last_reason)
            .await;
        let ready = super::super::diagnostics_response(
            Request::builder().uri("/readyz").body(())?,
            Arc::clone(&controller.diagnostics),
        )
        .await?;
        assert_eq!(ready.status(), StatusCode::OK);
        let status = super::super::diagnostics_response(
            Request::builder().uri("/status").body(())?,
            Arc::clone(&controller.diagnostics),
        )
        .await?;
        let body: Value = serde_json::from_slice(&status.into_body().collect().await?.to_bytes())?;
        assert_eq!(body["phase"], "progressing");
        assert_eq!(body["conditions"][0]["reasonCode"], "middleware-pending");
    }
    let before = fixture.fake.state.lock().await.secret_rv;
    let waiting = controller
        .reconcile(None, &verified, &mut inventory)
        .await?;
    assert_eq!(waiting.conditions[0].reason_code, "middleware-pending");
    assert_eq!(fixture.fake.state.lock().await.secret_rv, before);
    let mut mixed = waiting.conditions.clone();
    mixed.push(platform::RuntimeCondition {
        reason_code: "kubernetes-write-unavailable".into(),
        resource_name: Some("frontend".into()),
    });
    assert!(super::super::conditions_require_backoff(&mixed));
    controller.record_cycle(&mixed, &mut last_reason).await;
    let ready = super::super::diagnostics_response(
        Request::builder().uri("/readyz").body(())?,
        Arc::clone(&controller.diagnostics),
    )
    .await?;
    assert_eq!(ready.status(), StatusCode::SERVICE_UNAVAILABLE);
    let status = super::super::diagnostics_response(
        Request::builder().uri("/status").body(())?,
        Arc::clone(&controller.diagnostics),
    )
    .await?;
    let body: Value = serde_json::from_slice(&status.into_body().collect().await?.to_bytes())?;
    assert_eq!(body["phase"], "degraded");
    {
        let mut state = fixture.fake.state.lock().await;
        state.deployment["status"]["readyReplicas"] = json!(1);
        state.deployment["status"]["availableReplicas"] = json!(1);
    }
    for _ in 0..3 {
        let cycle = controller
            .reconcile(None, &verified, &mut inventory)
            .await?;
        assert_eq!(cycle.conditions[0].reason_code, "middleware-pending");
        controller
            .record_cycle(&cycle.conditions, &mut last_reason)
            .await;
    }
    let succeeded = controller
        .reconcile(None, &verified, &mut inventory)
        .await?;
    assert!(succeeded.conditions.is_empty());
    controller
        .record_cycle(&succeeded.conditions, &mut last_reason)
        .await;
    let ready = super::super::diagnostics_response(
        Request::builder().uri("/readyz").body(())?,
        Arc::clone(&controller.diagnostics),
    )
    .await?;
    assert_eq!(ready.status(), StatusCode::OK);
    let status = super::super::diagnostics_response(
        Request::builder().uri("/status").body(())?,
        Arc::clone(&controller.diagnostics),
    )
    .await?;
    let body: Value = serde_json::from_slice(&status.into_body().collect().await?.to_bytes())?;
    assert_eq!(body["phase"], "ready");
    assert_eq!(body["conditions"], json!([]));
    Ok(())
}
