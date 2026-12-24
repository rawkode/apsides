//! D5 exercises `ProductionController::run` including real activation, IR,
//! signature, inventory, named watcher, backoff and diagnostics code. Only
//! the Kubernetes transport is simulated. A watch never delivers an event.
use super::*;
use compiler_core::{BINDING_NAME, PROFILE_NAME, ProfileBinding};
use fleet::{
    profile::{Observation as Capacity, Profile, Snapshot},
    projection::{PROJECTION_KEY, PROJECTION_PURPOSE, Projection, TTL_SECONDS},
    signature::Signer,
};
use futures_util::StreamExt as _;
use http::Uri;
use http_body_util::{StreamBody, combinators::UnsyncBoxBody};
use k8s_openapi::{api::core::v1::ConfigMap, jiff::Timestamp};
use kube::api::WatchParams;

const WORKLOAD: &str = "/api/v1/namespaces/workload/configmaps";
const INVENTORY: &str = "apsides-inventory-example";
const PROJECTION_UID: &str = "original-uid";

pub(super) struct Publisher {
    key: Signer,
    binding: ProfileBinding,
    profile: Profile,
}

impl Publisher {
    pub(super) fn new() -> TestResult<Self> {
        // Deterministic PKCS#8 v1 test seed, confined to this mock cluster.
        let mut der = vec![48, 46, 2, 1, 0, 48, 5, 6, 3, 43, 101, 112, 4, 34, 4, 32];
        der.extend([0x55; 32]);
        let key = Signer::from_pkcs8(&der)?;
        let profile: Profile = serde_json::from_value(json!({
            "schemaVersion": 1, "profileRevision": 7, "clusterBinding":"cluster-a", "region":"eu",
            "routing":{"dnsZone":"lab.example.test","ingressClasses":["internal"],
                       "defaultClass":"internal","tlsProfile":"default"},
            "scaling":{"mode":"fixed","min":1,"default":2,"max":4}
        }))?;
        let binding = ProfileBinding {
            target: "stg-eu".into(),
            cluster_binding: profile.cluster_binding.clone(),
            domain: "example".into(),
            namespace: "workload".into(),
            namespace_uid: "ns-uid".into(),
            source_uid: "source-uid".into(),
            projection_uid: PROJECTION_UID.into(),
            epoch: 3,
            profile_digest: digest(&profile)?,
            publisher_key: key.public_key(),
            valid_until: None,
        };
        Ok(Self {
            key,
            binding,
            profile,
        })
    }

    pub(super) fn projection(&self, version: &str, expires: i64) -> TestResult<Value> {
        self.projection_observed_at(version, expires, expires - TTL_SECONDS)
    }

    fn projection_observed_at(
        &self,
        version: &str,
        expires: i64,
        observed: i64,
    ) -> TestResult<Value> {
        let captured = expires - TTL_SECONDS;
        let snapshot = Snapshot {
            source_uid: self.binding.source_uid.clone(),
            resource_version: version.into(),
            kube_system_uid: "system-uid".into(),
            captured_at: captured,
            epoch: self.binding.epoch,
            profile: self.profile.clone(),
            observation: Capacity {
                profile_revision: self.profile.profile_revision,
                observed_at: Timestamp::from_second(observed)?.to_string(),
                nodes_total: 4,
                nodes_ready_schedulable: 3,
            },
        };
        let signed = self.key.sign(
            PROJECTION_PURPOSE,
            Projection {
                binding: self.binding.clone(),
                snapshot,
                expires_at: expires,
            },
        )?;
        Ok(json!({"apiVersion":"v1","kind":"ConfigMap",
            "metadata":{"name":PROFILE_NAME, "namespace":"workload","uid":PROJECTION_UID,"resourceVersion":version},
            "data":{(PROJECTION_KEY):serde_json::to_string(&signed)?}}))
    }

    pub(super) fn guarded_plan(&self, plan: &CompiledPlan) -> TestResult<CompiledPlan> {
        let mut ir = serde_json::to_value(&plan.ir)?;
        let source = ir["resources"][0]["source"].clone();
        let binding = json!({"id":"binding","apiVersion":"v1","kind":"ConfigMap",
            "namespace":"workload","name":BINDING_NAME,"lifecycle":{"deletionPolicy":"orphan"},
            "desired":{"apiVersion":"v1","kind":"ConfigMap",
                       "metadata":{"name":BINDING_NAME,"namespace":"workload"},
                       "data":{"binding.json":serde_json::to_string(&self.binding)?}},
            "source":source});
        ir["resources"]
            .as_array_mut()
            .ok_or("missing resources")?
            .push(binding);
        ir["inputs"].as_array_mut().ok_or("missing inputs")?.push(
            json!({"id":"profile","apiVersion":"v1","kind":"ConfigMap",
            "name":PROFILE_NAME,"namespace":"workload","mode":"observed","projection":["data"],
            "sensitive":false,"missing":"block-dependent-mutations","source":source}),
        );
        Ok(parse_and_validate(&ir.to_string())?)
    }
}

type Reply = Response<UnsyncBoxBody<Bytes, Infallible>>;

struct Cluster {
    objects: BTreeMap<String, Value>,
    writes: Vec<String>,
    previews: Vec<String>,
    watches: usize,
    denials: usize,
    replace_on_preview: bool,
    replace_on_observation: bool,
    replace_during_publication: bool,
    pause_publication: Option<Arc<tokio::sync::Notify>>,
}

fn reply(code: u16, data: &Value) -> TestResult<Reply> {
    Ok(Response::builder()
        .status(code)
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(serde_json::to_vec(data)?)).boxed_unsync())?)
}

impl Cluster {
    fn replace_projection(&mut self) -> TestResult {
        let projection = self
            .objects
            .get_mut(PROFILE_NAME)
            .ok_or("missing projection")?;
        projection["metadata"]["uid"] = json!("replacement-uid");
        projection["metadata"]["resourceVersion"] = json!("90");
        Ok(())
    }

    fn list(&mut self, uri: &Uri) -> TestResult<Reply> {
        let query = uri.query().unwrap_or_default().replace("%3D", "=");
        let mut names = query
            .split('&')
            .filter_map(|p| p.strip_prefix("fieldSelector=metadata.name="));
        let name = names.next();
        let watch = query.split('&').any(|p| p == "watch=true");
        if let Some(name @ ("config" | PROFILE_NAME | BINDING_NAME)) = name
            && names.next().is_none()
        {
            if watch && name == PROFILE_NAME {
                self.watches += 1;
                let pending = futures_util::stream::pending::<
                    Result<hyper::body::Frame<Bytes>, Infallible>,
                >();
                return Ok(Response::new(StreamBody::new(pending).boxed_unsync()));
            }
            if !watch {
                if name == PROFILE_NAME && self.replace_on_observation {
                    self.replace_projection()?;
                }
                let items = self
                    .objects
                    .get(name)
                    .cloned()
                    .into_iter()
                    .collect::<Vec<_>>();
                return reply(200, &target_list(&items, "100"));
            }
        }
        self.denied()
    }

    fn denied(&mut self) -> TestResult<Reply> {
        self.denials += 1;
        reply(
            403,
            &json!({"apiVersion":"v1","kind":"Status","status":"Failure",
                          "reason":"Forbidden","code":403,"message":"out of scope"}),
        )
    }

    fn request(&mut self, method: &Method, uri: &Uri, body: &[u8]) -> TestResult<Reply> {
        if method == Method::GET && uri.path() == WORKLOAD {
            return self.list(uri);
        }
        let name = uri
            .path()
            .rsplit('/')
            .next()
            .ok_or("missing resource name")?;
        let dry_run = uri
            .query()
            .unwrap_or_default()
            .split('&')
            .any(|x| x == "dryRun=All");
        if method != Method::GET {
            if dry_run {
                self.previews.push(name.into());
            } else {
                self.writes.push(name.into());
            }
        }
        let ns = match name {
            "apsides-activation-example" | "apsides-policy-example" | INVENTORY => "control",
            "config" | BINDING_NAME | PROFILE_NAME => "workload",
            _ => return self.denied(),
        };
        if uri.path() != format!("/api/v1/namespaces/{ns}/configmaps/{name}") {
            return self.denied();
        }
        let mut object = match *method {
            Method::GET => return reply(200, self.objects.get(name).ok_or("object absent")?),
            Method::PUT if name == INVENTORY => {
                if self.replace_during_publication {
                    self.replace_projection()?;
                }
                serde_json::from_slice(body)?
            }
            Method::PATCH if matches!(name, "config" | BINDING_NAME) => {
                let mut obj = self
                    .objects
                    .get(name)
                    .cloned()
                    .unwrap_or_else(|| target_object("", "target-uid", "30"));
                obj["data"] = serde_json::from_slice::<Value>(body)?["data"].clone();
                if dry_run && self.replace_on_preview && name == "config" {
                    self.replace_projection()?;
                }
                obj
            }
            _ => return self.denied(),
        };
        if !dry_run {
            object["metadata"]["resourceVersion"] = json!((100 + self.writes.len()).to_string());
            self.objects.insert(name.into(), object.clone());
        }
        reply(200, &object)
    }
}

struct Fixture {
    publisher: Publisher,
    plan: CompiledPlan,
    activation: ActivationState,
    cluster: Arc<StdMutex<Cluster>>,
}

impl Fixture {
    fn new(expires: i64, absent: bool) -> TestResult<Self> {
        let publisher = Publisher::new()?;
        let plan = publisher.guarded_plan(&plan()?)?;
        let policy = policy(&plan);
        let mut activation = activation(&plan, &policy, (!absent).then_some("target-uid"))?;
        let mut claim = activation.approved_claims[0].clone();
        claim.claim.identity.name = BINDING_NAME.into();
        claim.claim.uid = Some("binding-uid".into());
        activation.approved_claims.push(claim);
        let mut inventory = inventory("activation-uid", "20", vec![])?;
        inventory.binding = activation.binding.clone();
        let mut binding = target_object("", "binding-uid", "31");
        binding["metadata"]["name"] = json!(BINDING_NAME);
        binding["data"] = plan
            .ir
            .resources
            .iter()
            .find(|r| r.name == BINDING_NAME)
            .ok_or("missing binding")?
            .desired["data"]
            .clone();
        let mut objects = BTreeMap::new();
        for obj in [
            control_object(
                "apsides-activation-example",
                &activation,
                "activation-uid",
                "20",
            )?,
            control_object("apsides-policy-example", &policy, "policy-uid", "19")?,
            control_object(INVENTORY, &inventory, "inventory-uid", "21")?,
            publisher.projection("33", expires)?,
            binding,
        ] {
            objects.insert(
                obj["metadata"]["name"].as_str().ok_or("unnamed")?.into(),
                obj,
            );
        }
        if !absent {
            objects.insert("config".into(), target_object("drift", "target-uid", "32"));
        }
        Ok(Self {
            publisher,
            plan,
            activation,
            cluster: Arc::new(StdMutex::new(Cluster {
                objects,
                writes: vec![],
                previews: vec![],
                watches: 0,
                denials: 0,
                replace_on_preview: false,
                replace_on_observation: false,
                replace_during_publication: false,
                pause_publication: None,
            })),
        })
    }

    fn state(&self) -> TestResult<std::sync::MutexGuard<'_, Cluster>> {
        self.cluster.lock().map_err(|_| "fixture poisoned".into())
    }

    fn runtime(&self) -> TestResult<ProductionController> {
        let cluster = self.cluster.clone();
        let client = Client::new(
            service_fn(move |req: Request<Body>| {
                let cluster = cluster.clone();
                async move {
                    let (parts, body) = req.into_parts();
                    let bytes = body.collect().await?.to_bytes();
                    let (response, pause) = {
                        let mut state = cluster.lock().map_err(|_| "fixture poisoned")?;
                        let response = state.request(&parts.method, &parts.uri, &bytes);
                        let pause = if parts.method == Method::PUT {
                            state.pause_publication.take()
                        } else {
                            None
                        };
                        (response, pause)
                    };
                    if let Some(release) = pause {
                        release.notified().await;
                    }
                    response
                }
            }),
            "control",
        );
        controller(&self.plan, &self.activation, client)
    }
}

async fn drive(
    runtime: &ProductionController,
    checks: impl Future<Output = TestResult>,
) -> TestResult {
    let (tx, rx) = watch::channel(false);
    let running = runtime.run(rx);
    tokio::pin!(running);
    tokio::select! {
        result = &mut running => { result?; return Err("unexpected controller exit".into()); }
        result = checks => result?,
    }
    tx.send(true)?;
    running.await?;
    Ok(())
}

async fn wait_for(
    runtime: &ProductionController,
    predicate: impl Fn(&Value) -> bool,
) -> TestResult<Value> {
    let start = Instant::now();
    loop {
        let (_, status) = diagnostic_json(&runtime.diagnostics, "/status").await?;
        if predicate(&status) {
            return Ok(status);
        }
        if start.elapsed() > Duration::from_secs(8) {
            return Err(format!("controller transition timed out: {status}").into());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn hold(runtime: &ProductionController, after: u64) -> TestResult {
    let status = wait_for(runtime, |s| s["errors"].as_u64().is_some_and(|n| n > after)).await?;
    assert_eq!(status["lastReasonCode"], "environment-projection-invalid");
    assert_eq!(status["phase"], "degraded");
    assert_eq!(status["cache"], "pending");
    assert_eq!(status["watchRecoveries"], 0);
    assert!(!status.to_string().contains(PROJECTION_KEY));
    assert_eq!(
        diagnostic_json(&runtime.diagnostics, "/readyz").await?.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        diagnostic_json(&runtime.diagnostics, "/livez").await?.0,
        StatusCode::OK
    );
    Ok(())
}

const START: i64 = 1_767_355_200;

fn set_time(runtime: &ProductionController, instant: Instant, wall: SystemTime) -> TestResult {
    runtime
        .projection_clock
        .state
        .lock()
        .map_err(|_| "projection clock poisoned")?
        .sample = Some((instant, wall));
    Ok(())
}

#[tokio::test]
async fn backward_clock_cannot_renew_an_identical_projection_across_rechecks_or_retry() -> TestResult
{
    let f = Fixture::new(START + TTL_SECONDS, false)?;
    let runtime = f.runtime()?;
    let start = Instant::now();
    let wall = UNIX_EPOCH + Duration::from_secs(START.try_into()?);
    let sample = |seconds, elapsed| {
        set_time(
            &runtime,
            start + Duration::from_secs(elapsed),
            wall + Duration::from_secs(seconds),
        )
    };
    sample(0, 0)?;
    drive(&runtime, async {
        wait_for(&runtime, |s| {
            s["phase"] == "ready" && f.state().is_ok_and(|state| state.watches >= 1)
        })
        .await?;
        let original = f.state()?.objects[PROFILE_NAME].clone();
        let watches = f.state()?.watches;
        // The next completed cycle sees a wall clock 30 seconds behind.
        sample(30, 60)?;
        wait_for(&runtime, |s| {
            s["phase"] == "ready" && f.state().is_ok_and(|state| state.watches > watches)
        })
        .await?;
        let before = f.state()?.writes.clone();
        sample(60, 90)?;
        assert_eq!(
            diagnostic_json(&runtime.diagnostics, "/readyz").await?.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        f.state()?
            .objects
            .insert("config".into(), target_object("drift", "target-uid", "99"));
        hold(&runtime, 0).await?;
        sample(65, 95)?;
        hold(&runtime, 1).await?;
        assert_eq!(f.state()?.objects[PROFILE_NAME], original);
        assert_eq!(f.state()?.writes, before);

        // This new signed capture is current at the effective time and
        // would be too far in the future under the rolled-back wall clock.
        let refreshed = f.publisher.projection("104", START + 95 + TTL_SECONDS)?;
        f.state()?.objects.insert(PROFILE_NAME.into(), refreshed);
        wait_for(&runtime, |s| s["phase"] == "ready" && s["mutations"] == 2).await?;
        assert_eq!(f.state()?.objects["config"]["data"]["value"], "approved");
        assert_eq!(
            diagnostic_json(&runtime.diagnostics, "/readyz").await?.0,
            StatusCode::OK
        );
        sample(155, 185)?;
        assert_eq!(
            diagnostic_json(&runtime.diagnostics, "/readyz").await?.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn subsecond_clock_checks_preserve_elapsed_time_through_an_invalid_reading() -> TestResult {
    let f = Fixture::new(START + 1, false)?;
    let runtime = f.runtime()?;
    let wall = UNIX_EPOCH + Duration::from_secs(START.try_into()?);
    let start = Instant::now();
    // A stationary wall clock cannot freeze a floor sampled more than once
    // per second. The faulty sample occurs while the envelope is still valid.
    for millis in [0, 250, 500, 750, 999, 1_000] {
        let reading = if millis == 500 {
            UNIX_EPOCH - Duration::from_secs(1)
        } else {
            wall
        };
        set_time(&runtime, start + Duration::from_millis(millis), reading)?;
        let outcome = runtime.check_environment().await;
        if matches!(millis, 500 | 1_000) {
            assert!(matches!(
                outcome,
                Err(RuntimeError::EnvironmentProjectionInvalid)
            ));
        } else {
            assert!(outcome?.is_some());
        }
    }
    assert!(f.state()?.writes.is_empty());
    Ok(())
}

#[tokio::test]
async fn forward_clock_jump_seen_by_readiness_survives_clock_faults_and_correction() -> TestResult {
    let f = Fixture::new(START + TTL_SECONDS, false)?;
    let mut runtime = f.runtime()?;
    runtime.pace.poll_interval = Duration::from_millis(MAX_POLL_MILLIS);
    let wall = UNIX_EPOCH + Duration::from_secs(START.try_into()?);
    let start = Instant::now();
    set_time(&runtime, start, wall)?;
    drive(&runtime, async {
        wait_for(&runtime, |s| s["phase"] == "ready").await?;
        let before = f.state()?.writes.clone();
        set_time(
            &runtime,
            start + Duration::from_secs(1),
            wall + Duration::from_secs(91),
        )?;
        assert_eq!(
            diagnostic_json(&runtime.diagnostics, "/readyz").await?.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        // Neither an invalid wall clock nor reversed monotonic input may
        // discard the last good floor or grant a successful check.
        for (instant, reading) in [
            (
                start + Duration::from_secs(2),
                UNIX_EPOCH - Duration::from_secs(1),
            ),
            (start, wall),
            (
                start + Duration::from_secs(3),
                wall + Duration::from_secs(3),
            ),
        ] {
            set_time(&runtime, instant, reading)?;
            assert_eq!(
                diagnostic_json(&runtime.diagnostics, "/readyz").await?.0,
                StatusCode::SERVICE_UNAVAILABLE
            );
            assert!(matches!(
                runtime.check_environment().await,
                Err(RuntimeError::EnvironmentProjectionInvalid)
            ));
        }
        assert_eq!(f.state()?.writes, before);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn expiry_without_events_then_refresh_replacement_and_restart() -> TestResult {
    let expires = Timestamp::now().as_second() + 3;
    let f = Fixture::new(expires, false)?;
    let runtime = f.runtime()?;
    drive(&runtime, async {
        wait_for(&runtime, |s| s["phase"] == "ready" && s["mutations"] == 1).await?;
        assert_eq!(
            diagnostic_json(&runtime.diagnostics, "/readyz").await?.0,
            StatusCode::OK
        );
        let original = f.state()?.objects[PROFILE_NAME].clone();
        hold(&runtime, 0).await?;
        assert!(Timestamp::now().as_second() >= expires);
        let writes = {
            let mut state = f.state()?;
            assert_eq!(state.objects[PROFILE_NAME], original);
            assert!(state.watches > 0);
            state
                .objects
                .insert("config".into(), target_object("drift", "target-uid", "77"));
            state.writes.clone()
        };
        hold(&runtime, 1).await?;
        assert_eq!(f.state()?.writes, writes);
        let fresh = f
            .publisher
            .projection("78", Timestamp::now().as_second() + TTL_SECONDS)?;
        f.state()?
            .objects
            .insert(PROFILE_NAME.into(), fresh.clone());
        let ready = wait_for(&runtime, |s| s["phase"] == "ready" && s["mutations"] == 2).await?;
        assert!(ready["lastReasonCode"].is_null());
        assert_eq!(f.state()?.objects["config"]["data"]["value"], "approved");
        f.state()?.replace_projection()?;
        assert_eq!(f.state()?.objects[PROFILE_NAME]["data"], fresh["data"]);
        let before = f.state()?.writes.clone();
        hold(&runtime, ready["errors"].as_u64().ok_or("missing errors")?).await?;
        assert_eq!(f.state()?.writes, before);
        Ok(())
    })
    .await?;
    let before = f.state()?.writes.clone();
    f.state()?
        .objects
        .insert("config".into(), target_object("drift", "target-uid", "99"));
    let restarted = f.runtime()?;
    drive(&restarted, async {
        hold(&restarted, 0).await?;
        assert_eq!(f.state()?.writes, before);
        assert_eq!(f.state()?.denials, 0);
        assert_eq!(f.state()?.objects["config"]["data"]["value"], "drift");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn replacement_after_dry_run_holds_the_entire_cycle() -> TestResult {
    for absent in [false, true] {
        let f = Fixture::new(Timestamp::now().as_second() + TTL_SECONDS, absent)?;
        f.state()?.replace_on_preview = true;
        let runtime = f.runtime()?;
        drive(&runtime, async {
            wait_for(&runtime, |s| s["phase"] == "degraded").await?;
            let writes = f.state()?.writes.clone();
            assert!(writes.is_empty(), "unexpected writes: {writes:?}");
            hold(&runtime, 0).await?;
            let state = f.state()?;
            assert_eq!(state.previews, ["config"]);
            assert_eq!(state.denials, 0);
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn replacement_during_an_unchanged_cycle_blocks_inventory_and_readiness() -> TestResult {
    let f = Fixture::new(Timestamp::now().as_second() + TTL_SECONDS, false)?;
    {
        let mut state = f.state()?;
        state.replace_on_observation = true;
        state.objects.insert(
            "config".into(),
            target_object("approved", "target-uid", "32"),
        );
    }
    let runtime = f.runtime()?;
    drive(&runtime, async {
        wait_for(&runtime, |s| {
            s["phase"] == "ready" || s["phase"] == "degraded"
        })
        .await?;
        let writes = f.state()?.writes.clone();
        assert!(writes.is_empty(), "unexpected writes: {writes:?}");
        hold(&runtime, 0).await
    })
    .await
}

#[tokio::test]
async fn replacement_during_inventory_put_cannot_report_ready() -> TestResult {
    let f = Fixture::new(Timestamp::now().as_second() + TTL_SECONDS, false)?;
    f.state()?.replace_during_publication = true;
    let runtime = f.runtime()?;
    drive(&runtime, async {
        let status = wait_for(&runtime, |s| {
            s["phase"] == "ready" || s["phase"] == "degraded"
        })
        .await?;
        assert_eq!(status["phase"], "degraded");
        hold(&runtime, 0).await?;
        let state = f.state()?;
        // The PUT and earlier repair ran with a valid projection. The
        // replacement cannot retroactively cancel those in-flight requests.
        assert_eq!(state.writes, ["config", INVENTORY]);
        assert_eq!(state.watches, 0);
        Ok(())
    })
    .await
}

async fn assert_expired_while_idle(runtime: &ProductionController, expires: i64) -> TestResult {
    assert_eq!(
        diagnostic_json(&runtime.diagnostics, "/readyz").await?.0,
        StatusCode::OK
    );
    while Timestamp::now().as_second() < expires {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        diagnostic_json(&runtime.diagnostics, "/readyz").await?.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        diagnostic_json(&runtime.diagnostics, "/livez").await?.0,
        StatusCode::OK
    );
    let (_, status) = diagnostic_json(&runtime.diagnostics, "/status").await?;
    assert_eq!(status["errors"], 0, "the controller must still be waiting");
    assert_eq!(status["phase"], "degraded");
    assert_eq!(status["cache"], "pending");
    assert_eq!(status["lastReasonCode"], "environment-projection-invalid");
    Ok(())
}

#[tokio::test]
async fn readiness_expires_without_waiting_for_the_next_watch_poll() -> TestResult {
    let expires = Timestamp::now().as_second() + 3;
    let f = Fixture::new(expires, false)?;
    let mut runtime = f.runtime()?;
    runtime.pace.poll_interval = Duration::from_millis(MAX_POLL_MILLIS);
    drive(&runtime, async {
        wait_for(&runtime, |s| {
            s["phase"] == "ready" && f.state().is_ok_and(|state| state.watches == 1)
        })
        .await?;
        assert_expired_while_idle(&runtime, expires).await?;
        assert_eq!(f.state()?.watches, 1);
        assert_eq!(f.state()?.writes, ["config", INVENTORY]);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn capacity_age_ends_readiness_before_the_signed_projection_expires() -> TestResult {
    let now = Timestamp::now().as_second();
    let signed_expiry = now + TTL_SECONDS;
    let f = Fixture::new(signed_expiry, false)?;
    // A 298s old measurement is valid for two further whole seconds, then
    // exceeds the 300s ceiling while the signed envelope remains valid.
    let projection = f
        .publisher
        .projection_observed_at("33", signed_expiry, now - 298)?;
    f.state()?.objects.insert(PROFILE_NAME.into(), projection);
    let mut runtime = f.runtime()?;
    runtime.pace.poll_interval = Duration::from_millis(MAX_POLL_MILLIS);
    drive(&runtime, async {
        wait_for(&runtime, |s| {
            s["phase"] == "ready" && f.state().is_ok_and(|state| state.watches == 1)
        })
        .await?;
        assert_expired_while_idle(&runtime, now + 3).await?;
        assert!(Timestamp::now().as_second() < signed_expiry);
        assert_eq!(f.state()?.watches, 1);
        assert_eq!(f.state()?.writes, ["config", INVENTORY]);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn readiness_expires_while_a_second_inventory_put_is_blocked() -> TestResult {
    let f = Fixture::new(Timestamp::now().as_second() + TTL_SECONDS, false)?;
    let runtime = f.runtime()?;
    drive(&runtime, async {
        wait_for(&runtime, |s| s["phase"] == "ready").await?;
        let expires = Timestamp::now().as_second() + 3;
        let release = Arc::new(tokio::sync::Notify::new());
        {
            let mut state = f.state()?;
            state
                .objects
                .insert(PROFILE_NAME.into(), f.publisher.projection("82", expires)?);
            state.pause_publication = Some(release.clone());
        }
        wait_for(&runtime, |_| {
            f.state()
                .is_ok_and(|state| state.pause_publication.is_none())
        })
        .await?;
        assert_expired_while_idle(&runtime, expires).await?;
        release.notify_one();
        hold(&runtime, 0).await?;
        assert_eq!(
            f.state()?.watches,
            1,
            "a stale cycle entered the normal watch"
        );
        assert_eq!(f.state()?.writes, ["config", INVENTORY, INVENTORY]);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn broad_list_and_watch_are_denied_by_the_transport() -> TestResult {
    let f = Fixture::new(Timestamp::now().as_second() + TTL_SECONDS, false)?;
    let mut verbs = BTreeSet::new();
    for request in &f.plan.request_plan {
        let cap = &request.capability;
        if matches!(cap.verb.as_str(), "list" | "watch") {
            let [name] = cap.names.as_slice() else {
                return Err("unscoped list/watch capability".into());
            };
            assert_eq!(
                request.field_selector,
                Some(format!("metadata.name={name}"))
            );
        }
        if cap.names == [PROFILE_NAME] {
            assert_eq!(cap.namespace, "workload");
            assert_eq!(cap.resource, "configmaps");
            verbs.insert(cap.verb.as_str());
        }
    }
    assert_eq!(verbs, BTreeSet::from(["get", "list", "watch"]));
    let runtime = f.runtime()?;
    let api = kube::Api::<ConfigMap>::namespaced(runtime.kube.client.clone(), "workload");
    assert!(
        matches!(api.list(&ListParams::default()).await,Err(kube::Error::Api(e)) if e.code==403)
    );
    let events = api.watch(&WatchParams::default(), "0").await?;
    let mut events = std::pin::pin!(events);
    assert!(matches!(events.next().await,Some(Err(kube::Error::Api(e))) if e.code==403));
    assert_eq!(f.state()?.denials, 2);
    Ok(())
}
