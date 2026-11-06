//! API-wire handoff tests. The synthetic Quiesced receipt does not prove a real
//! proxy freeze, request drain, Pod termination, or credential retirement.
use super::*;
use deploy::{
    Event, Phase, Quiescence, RegistrySnapshot, TerminationEvidence, advance, begin,
    plan_transition,
};
use http::StatusCode;
use k8s_openapi::api::core::v1::Secret;
use std::sync::atomic::{AtomicBool, Ordering};
use workflow::Journal;

const MIDDLEWARE_ID: &str = "api-middleware";
const SECRET_UID: &str = "middleware-secret-uid";
const SECRET_KEY: &str = "v1/Secret/control/apsides-workflow-example-api-middleware";

fn middleware_plan() -> TestResult<CompiledPlan> {
    let source = json!({"file":"program.ts","line":1,"column":1});
    let target = json!({"id":"api","apiVersion":"apps/v1","kind":"Deployment","name":"api","namespace":"workload",
        "desired":{"apiVersion":"apps/v1","kind":"Deployment","metadata":{"name":"api","namespace":"workload"},
        "spec":{"replicas":2,"selector":{"matchLabels":{"app":"api"}},"template":{"metadata":{"labels":{"app":"api"}},"spec":{"containers":[{"name":"api","image":"example:v1"}]}}}},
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
            labels["apsides.dev/middleware"] = json!(MIDDLEWARE_ID);
            labels["apsides.dev/variant"] = json!(key);
        }
        value["middlewareOwner"] = json!(MIDDLEWARE_ID);
        value
    };
    Ok(parse_and_validate(&json!({"schemaVersion":"apsides.dev/ir/v2","testOnly":false,
        "domain":{"id":"example","namespace":"workload","controlNamespace":"control","clusterBinding":"cluster-a","policyRef":"platform/example","enforcement":"api-bound","minKubernetesVersion":"1.34",
            "budgets":{"maxResources":64,"maxInputs":64,"maxReactions":64,"maxObjectBytes":262_144,"maxQueueDepth":128,"maxConcurrentRequests":4}},
        "resources":[variant("green"),variant("blue"),{"id":"frontend","apiVersion":"v1","kind":"Service","name":"frontend","namespace":"workload",
            "desired":{"apiVersion":"v1","kind":"Service","metadata":{"name":"frontend","namespace":"workload"},"spec":{"selector":{"app":"api"},"ports":[{"port":80}]}},
            "middlewareSelectorOwner":MIDDLEWARE_ID,"lifecycle":{"deletionPolicy":"orphan"},"source":source}],
        "inputs":[],"reactions":[],"handlers":[],"outputs":[],
        "middlewares":[{"id":MIDDLEWARE_ID,"target":target,"module":"rollout.ts","export":"default","config":{"service":{"$resource":"frontend"}},
            "variants":[{"key":"green","resource":"api-green"},{"key":"blue","resource":"api-blue"}],"applyFields":[],"services":["frontend"],"serviceReads":["frontend"],"egress":[],"bundleSha256":"1".repeat(64),"source":source}],
        "provenance":{"compiler":"apsides/0.1","inputs":[{"path":"program.ts","sha256":"0".repeat(64)},{"path":"rollout.ts","sha256":"1".repeat(64)}]}}).to_string())?)
}

/// Build the same protected plan, record, review and prior-writer checkpoints
/// used by the lifecycle, with a synthetic (not live) staged predecessor.
#[allow(
    clippy::too_many_lines,
    reason = "the fixture constructs two authenticated lifecycle generations"
)]
fn lifecycle() -> TestResult<(LifecycleRegistry, PolicyState)> {
    let compiled = middleware_plan()?;
    let policy = policy(&compiled);
    let trust = json!({"platform":"approved"});
    let mut activation = activation(&compiled, &policy)?;
    activation.status = ActivationStatus::Inactive;
    activation.binding.max_handler_heap_bytes = compiler_core::MAX_HANDLER_HEAP_BYTES;
    let history = deploy::GenerationHistory {
        domain_id: "example".into(),
        cluster_binding: "cluster-a".into(),
        revision: "42".into(),
        active_allocation: None,
    };
    let request = deploy::DeploymentRequest {
        transition_id: TRANSITION_A.into(),
        previous: None,
        next: deploy::GenerationPlan {
            generation_id: GENERATION_A.into(),
            artifact_digest: activation.binding.build_digest.clone(),
            compiled,
        },
        runtime_ceiling: policy.runtime_ceiling.clone(),
        cleanup_ceiling: policy.cleanup_ceiling.clone(),
        registry: RegistrySnapshot {
            registry_uid: REGISTRY_UID.into(),
            next_sequence: 1,
            revision: "42".into(),
            claims: vec![],
            generation_history: history.clone(),
        },
        observations: vec![],
        ownership_intents: vec![],
    };
    let first_plan = plan_transition(&request)?;
    activation
        .binding
        .service_account_name
        .clone_from(&first_plan.generation_reservation.service_account_name);
    let mut record = begin(&first_plan, "executor-a")?;
    for event in [
        Event::Staged {
            event_id: "stage-a".into(),
            generation_id: GENERATION_A.into(),
            service_account_name: first_plan
                .generation_reservation
                .service_account_name
                .clone(),
            registry_cas_receipt_digest: digest(&"stage")?,
            verification_epoch: 0,
        },
        Event::Quiesced {
            event_id: "quiesce-a".into(),
            evidence: Quiescence::InitialInstallation {
                verification_epoch: 0,
            },
        },
        Event::Activated {
            event_id: "activate-a".into(),
            generation_id: GENERATION_A.into(),
            activation_receipt_digest: digest(&"activate")?,
            verification_epoch: 0,
        },
        Event::Cleaning {
            event_id: "clean-a".into(),
        },
        Event::Committed {
            event_id: "commit-a".into(),
            cleanup_receipts: vec![],
            obsolete_identity_retirement_digest: digest(&"none")?,
        },
    ] {
        record = advance(&first_plan, &record, record.revision, "executor-a", event)?;
    }
    let mut claims = Vec::new();
    for resource in &first_plan.request.next.compiled.ir.resources {
        claims.push(ProtectedClaim {
            identity: deploy::resource_identity(resource)?,
            domain_id: "example".into(),
            generation_id: GENERATION_A.into(),
            transition_id: TRANSITION_A.into(),
            state: ClaimState::Active,
            uid: Some(format!("{}-uid", resource.id)),
        });
    }
    claims.sort_by(|left, right| left.identity.cmp(&right.identity));
    let inputs = transition_inputs(&first_plan, &policy)?;
    let mut entry = staged_initial_transition(inputs, record, &activation, &trust, &first_plan)?;
    entry
        .staged_identity_uids
        .insert(SECRET_KEY.into(), SECRET_UID.into());
    let mut history = history;
    history.active_allocation = Some(first_plan.generation_reservation.clone());
    let registry = hydrated_registry(
        2,
        claims,
        [("example".into(), history)].into(),
        BTreeMap::new(),
        [(TRANSITION_A.into(), entry)].into(),
    )?;
    let mut registry = LifecycleRegistry {
        registry,
        plans: [(TRANSITION_A.into(), first_plan.clone())].into(),
    };
    registry.admit(TRANSITION_A)?;
    initial_support_fixture(&mut registry)?;
    qualified_writer::qualify(&mut registry, TRANSITION_A)?;
    let checkpoint = fixture_writer_checkpoint(&registry)?;
    assert_eq!(
        checkpoint
            .middleware_state_uids
            .get(MIDDLEWARE_ID)
            .map(String::as_str),
        Some(SECRET_UID)
    );
    registry
        .active_writer_checkpoints
        .insert("example".into(), checkpoint.clone());
    let previous = registry
        .transitions
        .get(TRANSITION_A)
        .ok_or("previous missing")?
        .clone();
    let mut request = first_plan.request.clone();
    request.transition_id = TRANSITION_B.into();
    request.previous = Some(Box::new(deploy::predecessor_metadata(
        &first_plan.request.next,
        &first_plan.generation_reservation,
        &registry.claims,
    )?));
    request.next.generation_id = GENERATION_B.into();
    request.registry = RegistrySnapshot {
        registry_uid: REGISTRY_UID.into(),
        next_sequence: 2,
        revision: "42".into(),
        claims: registry.claims.clone(),
        generation_history: registry.histories["example"].clone(),
    };
    let second_plan = plan_transition(&request)?;
    let mut current = previous;
    current.record = begin(&second_plan, "executor-b")?;
    current.record = advance(
        &second_plan,
        &current.record,
        0,
        "executor-b",
        Event::Staged {
            event_id: "stage-b".into(),
            generation_id: GENERATION_B.into(),
            service_account_name: second_plan
                .generation_reservation
                .service_account_name
                .clone(),
            registry_cas_receipt_digest: digest(&"stage-b")?,
            verification_epoch: 0,
        },
    )?;
    current.previous_review_metadata = Some(current.next_review_metadata.clone());
    current.next_review_metadata =
        fixture_review_store().seed(crate::project_review_metadata(&second_plan)?)?;
    current.inputs = transition_inputs(&second_plan, &policy)?;
    current.executor_binding =
        fixture_executor_binding(&second_plan.generation_reservation, "executor-b")?;
    current.previous_writer_checkpoint = Some(checkpoint);
    let mut current = retarget_staged_identity(current, &first_plan, &second_plan)?;
    current.proxy_identity = None;
    let allowed = crate::capacity_checks::staged_keys(&current);
    current
        .staged_identity_uids
        .retain(|key, _| allowed.contains(key));
    current
        .staged_content_digests
        .retain(|key, _| allowed.contains(key));
    current.staged_identity_uids.remove(SECRET_KEY);
    registry.transitions.insert(TRANSITION_B.into(), current);
    registry.plans.insert(TRANSITION_B.into(), second_plan);
    registry.next_sequence = 3;
    registry.admit(TRANSITION_B)?;
    Ok((registry, policy))
}

struct Wire {
    objects: Mutex<BTreeMap<String, Value>>,
    calls: Calls,
    stale_secret_put: AtomicBool,
}
impl Wire {
    fn new(
        registry: &LifecycleRegistry,
        policy: &PolicyState,
        old: &MiddlewareState,
    ) -> TestResult<Arc<Self>> {
        let mut secret = crate::middleware_store::secret_object(
            "apsides-workflow-example-api-middleware",
            "control",
            old,
        )?;
        secret.metadata.uid = Some(SECRET_UID.into());
        secret.metadata.resource_version = Some("50".into());
        let objects = [
            registry_object(registry, REGISTRY_UID, "42")?,
            object("apsides-policy-example", policy, "policy-uid", "44")?,
            registry_authority()?,
            deployment_identity_object()?,
            serde_json::to_value(secret)?,
        ];
        let mut map = BTreeMap::new();
        for object in objects {
            let resource = if object["kind"] == "Secret" {
                "secrets"
            } else {
                "configmaps"
            };
            let namespace = object["metadata"]["namespace"]
                .as_str()
                .ok_or("namespace missing")?;
            let name = object["metadata"]["name"].as_str().ok_or("name missing")?;
            map.insert(format!("{namespace}/{resource}/{name}"), object);
        }
        Ok(Arc::new(Self {
            objects: Mutex::new(map),
            calls: Arc::default(),
            stale_secret_put: AtomicBool::new(false),
        }))
    }
    fn client(self: &Arc<Self>) -> Client {
        let wire = Arc::clone(self);
        Client::new(
            service_fn(move |request: Request<Body>| {
                let wire = Arc::clone(&wire);
                async move {
                    Ok::<_, Infallible>(match wire.respond(request).await {
                        Ok(response) => response,
                        Err(error) => fixture_failure(&error),
                    })
                }
            }),
            "control",
        )
    }
    async fn respond(&self, request: Request<Body>) -> TestResult<Response<Body>> {
        let (parts, body) = request.into_parts();
        let bytes = body.collect().await?.to_bytes();
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        let segments: Vec<_> = parts.uri.path().split('/').collect();
        let key = segments[segments.len() - 3..].join("/");
        self.calls.lock().map_err(|_| "calls lock")?.push((
            parts.method.to_string(),
            parts.uri.to_string(),
            value.clone(),
        ));
        let mut objects = self.objects.lock().map_err(|_| "objects lock")?;
        let current = objects.get_mut(&key).ok_or("missing fixture object")?;
        if parts.method == http::Method::PUT {
            if key.ends_with("/secrets/apsides-workflow-example-api-middleware")
                && self.stale_secret_put.swap(false, Ordering::SeqCst)
            {
                current["metadata"]["resourceVersion"] = json!("51");
            }
            if value["metadata"]["uid"] != current["metadata"]["uid"]
                || value["metadata"]["resourceVersion"] != current["metadata"]["resourceVersion"]
            {
                return Ok(Response::builder().status(StatusCode::CONFLICT).header("content-type","application/json")
                    .body(Body::from(json!({"apiVersion":"v1","kind":"Status","status":"Failure","reason":"Conflict","code":409}).to_string().into_bytes()))?);
            }
            let mut next = value;
            let rv = current["metadata"]["resourceVersion"]
                .as_str()
                .ok_or("version missing")?
                .parse::<u64>()?
                + 1;
            next["metadata"]["resourceVersion"] = json!(rv.to_string());
            *current = next;
        } else if parts.method != http::Method::GET {
            return Err("unexpected method".into());
        }
        Ok(Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(current)?))?)
    }
    fn mutate_secret(&self, state: &MiddlewareState) -> TestResult {
        let mut objects = self.objects.lock().map_err(|_| "objects lock")?;
        let key = "control/secrets/apsides-workflow-example-api-middleware";
        let current = objects.get_mut(key).ok_or("secret missing")?;
        let mut replacement = crate::middleware_store::secret_object(
            "apsides-workflow-example-api-middleware",
            "control",
            state,
        )?;
        replacement.metadata = serde_json::from_value(current["metadata"].clone())?;
        let next_version = replacement
            .metadata
            .resource_version
            .as_deref()
            .ok_or("version missing")?
            .parse::<u64>()?
            + 1;
        replacement.metadata.resource_version = Some(next_version.to_string());
        *current = serde_json::to_value(replacement)?;
        Ok(())
    }
    fn secret(&self) -> TestResult<Secret> {
        let objects = self.objects.lock().map_err(|_| "objects lock")?;
        Ok(serde_json::from_value(
            objects
                .get("control/secrets/apsides-workflow-example-api-middleware")
                .ok_or("secret missing")?
                .clone(),
        )?)
    }
}

fn predecessor(registry: &LifecycleRegistry, status: &str) -> TestResult<MiddlewareState> {
    let plan = registry.plan(TRANSITION_A)?;
    let middleware = &plan.request.next.compiled.ir.middlewares[0];
    let binding = registry
        .transition(TRANSITION_A)?
        .runtime_binding
        .clone()
        .ok_or("binding missing")?;
    let identity = middleware_run_identity(&binding, middleware)?;
    let mut state = MiddlewareState::initial(binding, middleware)?;
    state.selectors[0].target_resource_id = Some("api-green".into());
    let journal = Journal::new(identity.clone())?;
    match status {
        "never" => (),
        "prepared" => {
            state.journal = Some(String::from_utf8(
                journal
                    .prepare_call(0, 0, "variant.apply", b"args")?
                    .to_bytes()?,
            )?);
        }
        "succeeded" => {
            state.journal = Some(String::from_utf8(
                journal.replay()?.finish(0, true)?.to_bytes()?,
            )?);
            state.last_successful_revision = Some(identity.desired_revision);
        }
        _ => return Err("unknown predecessor status".into()),
    }
    Ok(state)
}

fn quiescence_event() -> TestResult<Event> {
    Ok(Event::Quiesced {
        event_id: "synthetic-quiescence".into(),
        evidence: Quiescence::OldGeneration(TerminationEvidence {
            generation_id: GENERATION_A.into(),
            executor_id: "executor-b".into(),
            verification_epoch: 0,
            environment_qualification_digest: digest(&"qualified")?,
            process_termination_receipt_digest: digest(&"synthetic-termination")?,
            access_revocation_receipt_digest: digest(&"synthetic-revocation")?,
        }),
    })
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "covers the protected handoff and each interrupted state"
)]
async fn protected_registry_staging_and_handoff_are_uid_and_version_fenced() -> TestResult {
    for status in ["never", "prepared"] {
        let (registry, policy) = lifecycle()?;
        let old = predecessor(&registry, status)?;
        let wire = Wire::new(&registry, &policy, &old)?;
        let platform = registry.bind(
            wire.client(),
            "control",
            "workload",
            "cluster-a",
            TRANSITION_B,
        )?;
        let binding = registry
            .transition(TRANSITION_B)?
            .runtime_binding
            .clone()
            .ok_or("binding missing")?;
        let mut protected = Versioned {
            value: registry.registry.clone(),
            uid: REGISTRY_UID.into(),
            resource_version: "42".into(),
        };
        let error = platform
            .stage_middleware_states(&mut protected, TRANSITION_B, &binding)
            .await
            .err()
            .ok_or("unsettled stage accepted")?;
        let expected = if status == "never" {
            "predecessor has not settled"
        } else {
            "unresolved middleware workflow"
        };
        assert!(error.to_string().contains(expected), "{status}: {error}");
        assert!(
            wire.calls
                .lock()
                .map_err(|_| "calls lock")?
                .iter()
                .all(|(method, _, _)| method == "GET")
        );
        assert!(
            wire.calls
                .lock()
                .map_err(|_| "calls lock")?
                .iter()
                .any(|(_, path, _)| path
                    .contains("/secrets/apsides-workflow-example-api-middleware"))
        );
    }

    for scenario in [
        "ok",
        "replaced-uid",
        "stale-version",
        "unresolved-after-stage",
    ] {
        let (registry, policy) = lifecycle()?;
        let old = predecessor(&registry, "succeeded")?;
        let wire = Wire::new(&registry, &policy, &old)?;
        let platform = registry.bind(
            wire.client(),
            "control",
            "workload",
            "cluster-a",
            TRANSITION_B,
        )?;
        let binding = registry
            .transition(TRANSITION_B)?
            .runtime_binding
            .clone()
            .ok_or("binding missing")?;
        let mut protected = Versioned {
            value: registry.registry.clone(),
            uid: REGISTRY_UID.into(),
            resource_version: "42".into(),
        };
        let pins = platform
            .stage_middleware_states(&mut protected, TRANSITION_B, &binding)
            .await?;
        assert_eq!(
            pins.get(MIDDLEWARE_ID).map(String::as_str),
            Some(SECRET_UID)
        );
        assert_eq!(
            protected
                .value
                .transition(TRANSITION_B)?
                .staged_identity_uids
                .get(SECRET_KEY)
                .map(String::as_str),
            Some(SECRET_UID)
        );
        assert_eq!(
            protected.value.transition(TRANSITION_B)?.record.phase,
            Phase::Staged
        );
        assert!(
            wire.calls
                .lock()
                .map_err(|_| "calls lock")?
                .iter()
                .any(|(method, path, body)| method == "PUT"
                    && path.contains("/configmaps/apsides-registry-workload")
                    && body["metadata"]["uid"] == REGISTRY_UID
                    && body["metadata"]["resourceVersion"] == "42")
        );
        assert!(
            platform
                .handoff_middleware_states(&protected, TRANSITION_B, &binding)
                .await
                .is_err()
        );
        protected = platform
            .transition_event(&protected, TRANSITION_B, "executor-b", quiescence_event()?)
            .await?;
        assert_eq!(
            protected.value.transition(TRANSITION_B)?.record.phase,
            Phase::Quiesced
        );
        match scenario {
            "replaced-uid" => {
                let mut objects = wire.objects.lock().map_err(|_| "objects lock")?;
                let secret = objects
                    .get_mut("control/secrets/apsides-workflow-example-api-middleware")
                    .ok_or("secret missing")?;
                secret["metadata"]["uid"] = json!("replacement-uid");
                secret["metadata"]["resourceVersion"] = json!("51");
            }
            "stale-version" => wire.stale_secret_put.store(true, Ordering::SeqCst),
            "unresolved-after-stage" => wire.mutate_secret(&predecessor(&registry, "prepared")?)?,
            _ => (),
        }
        let result = platform
            .handoff_middleware_states(&protected, TRANSITION_B, &binding)
            .await;
        let secret_puts: Vec<_> = wire
            .calls
            .lock()
            .map_err(|_| "calls lock")?
            .iter()
            .filter(|(method, path, _)| {
                method == "PUT" && path.contains("/secrets/apsides-workflow-example-api-middleware")
            })
            .map(|(_, _, body)| body.clone())
            .collect();
        if matches!(scenario, "ok" | "stale-version") {
            assert_eq!(secret_puts.len(), 1, "{scenario}");
            assert_eq!(secret_puts[0]["metadata"]["uid"], SECRET_UID);
            assert_eq!(secret_puts[0]["metadata"]["resourceVersion"], "50");
        } else {
            assert!(secret_puts.is_empty(), "{scenario}");
        }
        let secret = wire.secret()?;
        if scenario == "ok" {
            assert_eq!(
                result?.get(MIDDLEWARE_ID).map(String::as_str),
                Some(SECRET_UID)
            );
            assert_eq!(secret.metadata.uid.as_deref(), Some(SECRET_UID));
            assert_eq!(secret.metadata.resource_version.as_deref(), Some("51"));
            let next = crate::middleware_store::decode(
                &secret,
                "apsides-workflow-example-api-middleware",
                "control",
                SECRET_UID,
            )?
            .value;
            assert_eq!(next.binding, binding);
            assert_eq!(next.selectors, old.selectors);
            assert_eq!(next.last_successful_revision, old.last_successful_revision);
            assert!(next.journal.is_none() && next.applied.is_empty());
        } else {
            assert!(result.is_err(), "{scenario}");
            let uid = secret.metadata.uid.as_deref().ok_or("uid missing")?;
            let retained = crate::middleware_store::decode(
                &secret,
                "apsides-workflow-example-api-middleware",
                "control",
                uid,
            )?
            .value;
            assert_eq!(retained.binding, old.binding);
        }
    }
    Ok(())
}
