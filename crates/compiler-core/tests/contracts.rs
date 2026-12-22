use compiler_core::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn source() -> Value {
    json!({"file":"controller.ts","line":1,"column":1})
}

fn fixture() -> Value {
    json!({
        "schemaVersion":IR_SCHEMA,
        "domain":{"id":"example","namespace":"workload","controlNamespace":"apsides-system","clusterBinding":"test-cluster","policyRef":"platform/example","enforcement":"api-bound","minKubernetesVersion":"1.34","budgets":{"maxResources":64,"maxInputs":64,"maxReactions":64,"maxObjectBytes":262_144,"maxQueueDepth":128,"maxConcurrentRequests":4}},
        "resources":[{"id":"api","apiVersion":"apps/v1","kind":"Deployment","name":"api","namespace":"workload","desired":{"apiVersion":"apps/v1","kind":"Deployment","metadata":{"name":"api","namespace":"workload"},"spec":{"replicas":1,"selector":{"matchLabels":{"app":"api"}},"template":{"metadata":{"labels":{"app":"api"}},"spec":{"serviceAccountName":"api-workload","containers":[{"name":"api","image":"example.invalid/api@sha256:0000000000000000000000000000000000000000000000000000000000000000"}]}}}},"lifecycle":{"deletionPolicy":"orphan"},"source":source()}],
        "inputs":[{"id":"config","apiVersion":"v1","kind":"ConfigMap","name":"external","namespace":"workload","mode":"observed","projection":["data"],"sensitive":false,"missing":"block-dependent-mutations","source":source()}],
        "reactions":[{"id":"restart","op":"rollout","inputs":["config"],"target":"api","source":source()}],
        "handlers":[],
        "outputs":[],
        "provenance":{"compiler":"apsides/0.1","inputs":[{"path":"controller.ts","sha256":"0000000000000000000000000000000000000000000000000000000000000000"}]}
    })
}

fn plan(value: &Value) -> TestResult<CompiledPlan> {
    Ok(parse_and_validate(&value.to_string())?)
}

fn snapshots(id: &str, data: Value) -> BTreeMap<String, InputSnapshot> {
    BTreeMap::from([(
        id.into(),
        InputSnapshot::Available {
            data,
            authoritative_applied: true,
        },
    )])
}

fn ceiling(plan: &CompiledPlan) -> PermissionCeiling {
    PermissionCeiling {
        policy_ref: plan.ir.domain.policy_ref.clone(),
        domain_id: plan.ir.domain.id.clone(),
        cluster_binding: plan.ir.domain.cluster_binding.clone(),
        workload_namespace: plan.ir.domain.namespace.clone(),
        control_namespace: plan.ir.domain.control_namespace.clone(),
        capabilities: plan.capabilities.clone(),
        accepted_enforcement_gaps: plan.enforcement_gaps.clone(),
        accepted_indirect_risks: plan.indirect_risks.clone(),
    }
}

#[test]
fn canonical_digest_is_independently_known_and_key_order_independent() -> TestResult {
    assert_eq!(
        digest(&json!({"b":2,"a":1}))?,
        "sha256:43258cff783fe7036d8a43033f830adfc60ec037382473548ac742b888292777"
    );
    let original = fixture();
    let pretty = serde_json::to_string_pretty(&original)?;
    assert_eq!(plan(&original)?, parse_and_validate(&pretty)?);
    Ok(())
}

#[test]
fn strict_json_rejects_duplicate_keys_unknown_fields_and_ambiguous_numbers() {
    for value in [
        "{\"a\":1,\"a\":2}",
        "{\"nested\":{\"x\":1,\"x\":2}}",
        "{\"n\":1.0}",
        "{\"n\":1e2}",
        "{\"n\":9007199254740992}",
    ] {
        assert!(parse_strict(value).is_err(), "accepted {value}");
    }
    let mut value = fixture();
    value["runtimePlan"] = json!({"allow":"*"});
    assert!(parse_and_validate(&value.to_string()).is_err());
    let mut value = fixture();
    value["domain"]["enforcement"] = json!("effect-bound");
    assert!(parse_and_validate(&value.to_string()).is_err());
}

#[test]
fn unsupported_effects_and_scope_cannot_cross_ir_boundary() -> TestResult {
    let mut cases = Vec::new();
    let mut value = fixture();
    value["resources"][0]["desired"]["spec"]["template"]["spec"]["hostNetwork"] = json!(true);
    cases.push(value);
    let mut value = fixture();
    value["resources"][0]["namespace"] = json!("other");
    cases.push(value);
    let mut value = fixture();
    value["resources"][0]["desired"]["metadata"]["name"] = json!("other");
    cases.push(value);
    let mut value = fixture();
    value["resources"][0]["desired"]["status"] = json!({});
    cases.push(value);
    let mut value = fixture();
    value["resources"][0]["desired"]["spec"]["template"]["metadata"]["annotations"] =
        json!({REVISION_ANNOTATION:"caller-controlled"});
    cases.push(value);
    let mut value = fixture();
    value["reactions"][0]["op"] = json!("raw-patch");
    cases.push(value);
    let mut value = fixture();
    value["reactions"][0]["inputs"] = json!(["unknown"]);
    cases.push(value);
    let mut value = fixture();
    value["inputs"][0]["projection"] = json!(["metadata"]);
    cases.push(value);
    let mut value = fixture();
    value["inputs"][0]["missing"] = json!("delete-target");
    cases.push(value);
    let mut value = fixture();
    value["domain"]["controlNamespace"] = json!("workload");
    cases.push(value);
    let mut value = fixture();
    value["resources"][0]["source"]["file"] = json!("undeclared.ts");
    cases.push(value);
    let mut value = fixture();
    let duplicate = value["resources"][0].clone();
    value["resources"]
        .as_array_mut()
        .ok_or("fixture resources is not an array")?
        .push(duplicate);
    cases.push(value);
    for value in cases {
        assert!(parse_and_validate(&value.to_string()).is_err());
    }
    Ok(())
}

#[test]
fn domain_min_kubernetes_version_requires_the_qualified_floor() -> TestResult {
    for invalid in [
        "1.33",
        "1.34.3",
        "v1.34",
        "2.0",
        "34.1",
        "",
        "garbage",
        "1.034",
        "01.34",
        "1.1234567890",
    ] {
        let mut value = fixture();
        value["domain"]["minKubernetesVersion"] = json!(invalid);
        assert!(
            parse_and_validate(&value.to_string()).is_err(),
            "expected {invalid} to be rejected"
        );
    }
    for raised in ["1.34", "1.35", "1.40"] {
        let mut value = fixture();
        value["domain"]["minKubernetesVersion"] = json!(raised);
        let plan = parse_and_validate(&value.to_string())?;
        assert_eq!(plan.ir.domain.min_kubernetes_version, raised);
    }
    Ok(())
}

#[test]
fn capabilities_follow_requests_and_do_not_sneak_in_cleanup() -> TestResult {
    let plan = plan(&fixture())?;
    assert!(
        plan.capabilities.iter().all(|c| c.verb != "delete"
            && c.resource != "roles"
            && c.resource != "serviceaccounts")
    );
    assert!(
        plan.capabilities
            .iter()
            .any(|c| c.verb == "create" && c.names.is_empty() && c.resource == "deployments")
    );
    assert!(
        plan.capabilities
            .iter()
            .filter(|c| c.verb != "create")
            .all(|c| !c.names.is_empty())
    );
    for request in &plan.request_plan {
        assert!(plan.capabilities.contains(&request.capability));
        if matches!(request.capability.verb.as_str(), "list" | "watch") {
            assert_eq!(
                request.field_selector,
                Some(format!("metadata.name={}", request.capability.names[0]))
            );
        }
    }
    let dry_run: Vec<_> = plan
        .request_plan
        .iter()
        .filter(|request| request.dry_run)
        .collect();
    assert_eq!(dry_run.len(), plan.ir.resources.len());
    assert!(dry_run.iter().all(|request| {
        request.purpose == "managed-target-dry-run-apply"
            && request.capability.verb == "patch"
            && request.field_selector.is_none()
    }));
    assert!(
        plan.enforcement_gaps
            .contains(&"rbac-create-not-name-restricted".into())
    );
    assert!(
        plan.indirect_risks
            .contains(&"workload-service-account-authority".into())
    );
    Ok(())
}

#[test]
fn deployment_secret_key_reference_is_validated_and_reported_as_risk() -> Result<()> {
    let mut value = fixture();
    value["resources"][0]["desired"]["spec"]["template"]["spec"]["containers"][0]["env"] = json!([{"name":"PGRST_DB_URI","valueFrom":{"secretKeyRef":{
        "name":"database-app","key":"uri"
    }}}]);
    let plan = parse_and_validate(&value.to_string())?;
    assert!(
        plan.indirect_risks
            .contains(&"workload-secret-reference".into())
    );

    let mut ambiguous = value.clone();
    ambiguous["resources"][0]["desired"]["spec"]["template"]["spec"]["containers"][0]["env"][0]["value"] =
        json!("private");
    assert!(parse_and_validate(&ambiguous.to_string()).is_err());

    value["resources"][0]["desired"]["spec"]["template"]["spec"]["containers"][0]["env"][0]["valueFrom"]
        ["secretKeyRef"]["optional"] = json!(true);
    assert!(parse_and_validate(&value.to_string()).is_err());
    Ok(())
}

#[test]
fn public_workload_keys_and_pod_identity_are_narrow_kubelet_inputs() -> Result<()> {
    let base = fixture();
    let expected = parse_and_validate(&base.to_string())?;
    let mut ir = base;
    let container = &mut ir["resources"][0]["desired"]["spec"]["template"]["spec"]["containers"][0];
    container["env"] = json!([
        {"name":"POD_UID","valueFrom":{"fieldRef":{"fieldPath":"metadata.uid","apiVersion":"v1"}}},
        {"name":"FEATURE","valueFrom":{"configMapKeyRef":{"name":"catalogue.v1","key":"flags-1.2"}}}
    ]);
    let valid = parse_and_validate(&ir.to_string())?;
    // The Pod consumes the ConfigMap. No additional read is granted to the controller.
    assert_eq!(expected.capabilities, valid.capabilities);
    assert_eq!(expected.indirect_risks, valid.indirect_risks);
    assert_ne!(expected.ir_digest, valid.ir_digest);
    for bad in [
        json!({"fieldRef":{"fieldPath":"status.hostIP"}}),
        json!({"fieldRef":{"fieldPath":"metadata.uid","apiVersion":"v2"}}),
        json!({"fieldRef":{"fieldPath":"metadata.uid"},"configMapKeyRef":{"name":"a","key":"b"}}),
        json!({"secretKeyRef":{"name":"s","key":"k"},"configMapKeyRef":{"name":"a","key":"b"}}),
        json!({"configMapKeyRef":{"name":"apsides-environment","key":"data"}}),
        json!({"configMapKeyRef":{"name":"apsides-environment-binding","key":"binding.json"}}),
        json!({"configMapKeyRef":{"name":"catalogue","key":"x","optional":true}}),
        json!({"configMapKeyRef":{"name":"invalid/name","key":"foo"}}),
        json!({"configMapKeyRef":{"name":"valid","key":"..bad"}}),
        json!({"configMapKeyRef":{"name":"valid","key":""}}),
        json!({}),
    ] {
        let mut invalid = ir.clone();
        invalid["resources"][0]["desired"]["spec"]["template"]["spec"]["containers"][0]["env"][1]
            ["valueFrom"] = bad.clone();
        assert!(parse_and_validate(&invalid.to_string()).is_err(), "{bad}");
    }
    for bad in ["POD_UID", "A=B", "LINE\nBREAK", ""] {
        ir["resources"][0]["desired"]["spec"]["template"]["spec"]["containers"][0]["env"][1]["name"] =
            json!(bad);
        assert!(parse_and_validate(&ir.to_string()).is_err());
    }
    Ok(())
}

#[test]
fn revision_history_preserves_zero_and_omission() -> TestResult {
    let mut ir = fixture();
    let initial = parse_and_validate(&ir.to_string())?;
    assert!(
        initial.ir.resources[0].desired["spec"]
            .get("revisionHistoryLimit")
            .is_none()
    );
    for limit in [0, 3, i32::MAX] {
        ir["resources"][0]["desired"]["spec"]["revisionHistoryLimit"] = json!(limit);
        let current = parse_and_validate(&ir.to_string())?;
        assert_eq!(
            current.ir.resources[0].desired["spec"]["revisionHistoryLimit"],
            limit
        );
        assert_ne!(current.ir_digest, initial.ir_digest);
    }
    for limit in [
        json!(-1),
        json!(2_147_483_648_u64),
        json!(0.5),
        json!("3"),
        Value::Null,
    ] {
        ir["resources"][0]["desired"]["spec"]["revisionHistoryLimit"] = limit;
        assert!(parse_and_validate(&ir.to_string()).is_err());
    }
    Ok(())
}

#[test]
fn http_probes_resolve_one_local_tcp_port_without_changing_its_type() -> TestResult {
    let mut ir = fixture();
    let container = &mut ir["resources"][0]["desired"]["spec"]["template"]["spec"]["containers"][0];
    container["ports"] = json!([{"name":"http","containerPort":80, "protocol":"TCP"}]);
    container["readinessProbe"] = json!({"httpGet":{"path":"/","port":"http"}});
    container["livenessProbe"] = json!({"httpGet":{"path":"/live","port":80}});
    let current = parse_and_validate(&ir.to_string())?;
    assert_eq!(
        current.ir.resources[0].desired,
        ir["resources"][0]["desired"]
    );
    for field in ["readinessProbe", "livenessProbe"] {
        let check = |probe: Value, ports: Value| {
            // Each refusal must be attributable to this probe alone.
            let mut mutated = fixture();
            let app = &mut mutated["resources"][0]["desired"]["spec"]["template"]["spec"]["containers"]
                [0];
            app["ports"] = ports;
            app[field] = probe;
            let result = parse_and_validate(&mutated.to_string());
            assert!(result.is_err(), "{field}: {mutated}");
        };
        let named = json!({"httpGet":{"path":"/","port":"http"}});
        for name in [
            "123",
            "HTTP",
            "-bad",
            "bad-",
            "bad--port",
            "bad_port",
            "abcdefghijklmnop",
        ] {
            check(
                json!({"httpGet":{"path":"/","port":name}}),
                json!([{"name":name,"containerPort":80}]),
            );
        }
        for ports in [
            json!([{"name":"other","containerPort":80}]),
            json!([{"name":"http","containerPort":80,"protocol":"UDP"}]),
            json!([{"name":"http","containerPort":80},{"name":"http","containerPort":8080}]),
            json!([{"name":"http","containerPort":65536}]),
        ] {
            check(named.clone(), ports);
        }
        check(
            json!({"httpGet":{"path":"/","port":80}}),
            json!([{"containerPort":80},{"containerPort":80}]),
        );
        for probe in [
            json!({"httpGet":{"path":"//external","port":"http"}}),
            json!({"httpGet":{"path":"/","port":"http","host":"external"}}),
            json!({"httpGet":{"path":"/","port":"http","httpHeaders":[]}}),
            json!({"httpGet":{"path":"/","port":"http"},"periodSeconds":0}),
            json!({"exec":{"command":["probe"]}}),
        ] {
            check(probe, json!([{"name":"http","containerPort":80}]));
        }
    }
    Ok(())
}

#[test]
fn scratch_space_and_readiness_are_private_workload_effects() -> Result<()> {
    let mut ir = fixture();
    let pod = &mut ir["resources"][0]["desired"]["spec"]["template"]["spec"];
    pod["volumes"] = json!([{"name":"cache","emptyDir":{"medium":"Memory","sizeLimit":"4Mi"}}]);
    let app = &mut pod["containers"][0];
    app["command"] = json!(["/bin/serve"]);
    app["args"] = json!(["--port=8080"]);
    app["volumeMounts"] = json!([{"name":"cache","mountPath":"/tmp"}]);
    app["ports"] = json!([{"containerPort":8080}]);
    app["readinessProbe"] = json!({"httpGet":{"path":"/v1/ready","port":8080},"periodSeconds":3});
    app["securityContext"] = json!({"readOnlyRootFilesystem":true});
    parse_and_validate(&ir.to_string())?;

    for (field, rejected) in [
        (
            "/volumes/0",
            json!({"name":"cache","hostPath":{"path":"/tmp"}}),
        ),
        (
            "/volumes/0",
            json!({"name":"cache","projected":{"sources":[{"serviceAccountToken":{"path":"token"}}]}}),
        ),
        ("/volumes/0/emptyDir/medium", json!("")),
        ("/volumes/0/emptyDir/sizeLimit", json!("0Mi")),
        ("/volumes/0/emptyDir", json!({"medium":"Memory"})),
        ("/volumes", json!([])),
        ("/containers/0/volumeMounts/0/name", json!("different")),
        ("/containers/0/volumeMounts/0/mountPath", json!("/etc")),
        (
            "/containers/0/volumeMounts/0",
            json!({"name":"cache","mountPath":"/tmp","subPath":"foo"}),
        ),
        (
            "/containers/0/ports",
            json!([{"protocol":"UDP","containerPort":8080}]),
        ),
        ("/containers/0/readinessProbe/httpGet/port", json!(9000)),
        (
            "/containers/0/readinessProbe/httpGet/path",
            json!("//example.com/"),
        ),
        (
            "/containers/0/readinessProbe/httpGet",
            json!({"path":"/","port":8080,"host":"other"}),
        ),
        (
            "/containers/0/readinessProbe",
            json!({"exec":{"command":["probe"]}}),
        ),
        ("/containers/0/readinessProbe/periodSeconds", json!(0)),
        ("/containers/0/command", json!([""])),
        ("/containers/0/args", json!(["bad\0word"])),
        (
            "/containers/0/securityContext/readOnlyRootFilesystem",
            json!(false),
        ),
    ] {
        let mut invalid = ir.clone();
        let spec = &mut invalid["resources"][0]["desired"]["spec"]["template"]["spec"];
        *spec
            .pointer_mut(field)
            .ok_or_else(|| Error::Invalid(field.into()))? = rejected;
        assert!(parse_and_validate(&invalid.to_string()).is_err(), "{field}");
    }
    let pod = &mut ir["resources"][0]["desired"]["spec"]["template"]["spec"];
    let mut sidecar = pod["containers"][0].clone();
    sidecar["name"] = json!("sidecar");
    pod["containers"]
        .as_array_mut()
        .ok_or_else(|| Error::Invalid("containers".into()))?
        .push(sidecar);
    assert!(parse_and_validate(&ir.to_string()).is_err());
    Ok(())
}

#[test]
fn custom_resource_mapping_drives_exact_capabilities_and_base_validation() -> Result<()> {
    let mut value = fixture();
    value["resources"] = json!([{
        "id":"database","apiVersion":"postgresql.cnpg.io/v1","kind":"Cluster",
        "apiResource":{"plural":"clusters","scope":"Namespaced",
            "schemaSha256":format!("sha256:{}", "a".repeat(64))},
        "name":"database","namespace":"workload",
        "desired":{"apiVersion":"postgresql.cnpg.io/v1","kind":"Cluster",
            "metadata":{"name":"database","namespace":"workload"},
            "spec":{"instances":1,"storage":{"size":"1Gi"}}},
        "lifecycle":{"deletionPolicy":"orphan"},"source":source()
    }]);
    value["reactions"] = json!([]);
    let plan = parse_and_validate(&value.to_string())?;
    assert!(plan.capabilities.iter().any(|capability| {
        capability.api_group == "postgresql.cnpg.io"
            && capability.resource == "clusters"
            && capability.verb == "patch"
            && matches!(capability.names.as_slice(), [name] if name == "database")
    }));
    assert!(
        plan.indirect_risks
            .contains(&"opaque-custom-resource-effects".into())
    );
    let accepted = ceiling(&plan);
    validate_ceiling(&plan, &accepted)?;
    let mut missing = accepted;
    missing
        .accepted_indirect_risks
        .retain(|risk| risk != "opaque-custom-resource-effects");
    assert!(validate_ceiling(&plan, &missing).is_err());

    let mut remapped_builtin = fixture();
    remapped_builtin["resources"][0]["apiResource"] = value["resources"][0]["apiResource"].clone();
    assert!(parse_and_validate(&remapped_builtin.to_string()).is_err());

    value["resources"][0]["desired"]["status"] = json!({});
    assert!(parse_and_validate(&value.to_string()).is_err());
    Ok(())
}

#[test]
fn independent_ceiling_requires_scope_gaps_risks_and_unmodified_derivation() -> TestResult {
    let plan = plan(&fixture())?;
    let policy = ceiling(&plan);
    validate_ceiling(&plan, &policy)?;
    let mut missing = policy.clone();
    missing.capabilities.pop();
    assert!(validate_ceiling(&plan, &missing).is_err());
    let mut missing = policy.clone();
    missing.accepted_enforcement_gaps.clear();
    assert!(validate_ceiling(&plan, &missing).is_err());
    let mut missing = policy.clone();
    missing.accepted_indirect_risks.clear();
    assert!(validate_ceiling(&plan, &missing).is_err());
    let mut wrong_cluster = policy.clone();
    wrong_cluster.cluster_binding = "other".into();
    assert!(validate_ceiling(&plan, &wrong_cluster).is_err());
    let mut forged = plan.clone();
    forged.capabilities.clear();
    assert!(validate_ceiling(&forged, &policy).is_err());
    let mut wildcard = policy.clone();
    wildcard.capabilities[0].resource = "*".into();
    assert!(validate_ceiling(&plan, &wildcard).is_err());
    let mut named_create = policy;
    let create = named_create
        .capabilities
        .iter_mut()
        .find(|c| c.verb == "create")
        .ok_or("derived ceiling has no create capability")?;
    create.names = vec!["api".into()];
    assert!(validate_ceiling(&plan, &named_create).is_err());
    Ok(())
}

#[test]
fn rollout_matches_independent_python_hash_vector_and_relevant_changes_only() -> TestResult {
    let plan = plan(&fixture())?;
    let input = snapshots("config", json!({"fixture":"synthetic-only"}));
    let expected = RolloutOutcome::Ready {
        revision: "sha256:39e1b1b65e421a21c491e03d5c6186c610756bd9cddde84815ab1a9440a3164e".into(),
    };
    assert_eq!(evaluate_rollout(&plan, "api", &input, None)?, expected);
    assert_eq!(evaluate_rollout(&plan, "api", &input, None)?, expected);
    assert_ne!(
        evaluate_rollout(
            &plan,
            "api",
            &snapshots("config", json!({"fixture":"changed"})),
            None
        )?,
        expected
    );
    Ok(())
}

#[test]
fn every_input_failure_blocks_without_encoding_projection_contents() -> TestResult {
    let plan = plan(&fixture())?;
    for (snapshot, reason) in [
        (InputSnapshot::Missing, BlockReason::Missing),
        (InputSnapshot::Unauthorized, BlockReason::Unauthorized),
        (InputSnapshot::Unavailable, BlockReason::Unavailable),
        (InputSnapshot::Invalid, BlockReason::Invalid),
        (
            InputSnapshot::Available {
                data: json!({"password":{"malformed":"TOP-SECRET"}}),
                authoritative_applied: true,
            },
            BlockReason::Invalid,
        ),
    ] {
        let result = evaluate_rollout(
            &plan,
            "api",
            &BTreeMap::from([("config".into(), snapshot)]),
            None,
        )?;
        assert_eq!(
            result,
            RolloutOutcome::Blocked {
                input_id: "config".into(),
                reason
            }
        );
        assert!(!serde_json::to_string(&result)?.contains("TOP-SECRET"));
    }
    Ok(())
}

fn secret_fixture() -> Value {
    let mut value = fixture();
    value["inputs"][0]["id"] = json!("secret");
    value["inputs"][0]["kind"] = json!("Secret");
    value["inputs"][0]["sensitive"] = json!(true);
    value["reactions"][0]["inputs"] = json!(["secret"]);
    value
}

#[test]
fn secret_rollout_matches_independent_hmac_vector_and_requires_key() -> TestResult {
    let plan = plan(&secret_fixture())?;
    let input = snapshots("secret", json!({"fixture":"c3ludGhldGljLW9ubHk="}));
    let key = RolloutKey {
        id: "key-v1".into(),
        bytes: vec![0x5a; 32],
    };
    let expected = RolloutOutcome::Ready {
        revision:
            "hmac-sha256:key-v1:97c4af687ec4f1926a956792c549059aee34607fed12714bf729241342d7ab9c"
                .into(),
    };
    assert_eq!(
        evaluate_rollout(&plan, "api", &input, Some(&key))?,
        expected
    );
    assert!(matches!(
        evaluate_rollout(&plan, "api", &input, None)?,
        RolloutOutcome::Blocked {
            reason: BlockReason::KeyUnavailable,
            ..
        }
    ));
    let other_key = RolloutKey {
        id: "key-v1".into(),
        bytes: vec![0x42; 32],
    };
    assert_ne!(
        evaluate_rollout(&plan, "api", &input, Some(&other_key))?,
        expected
    );
    let bad = snapshots("secret", json!({"fixture":"this is not base64!"}));
    assert!(matches!(
        evaluate_rollout(&plan, "api", &bad, Some(&key))?,
        RolloutOutcome::Blocked {
            reason: BlockReason::Invalid,
            ..
        }
    ));
    assert!(plan.capabilities.iter().any(|c| c.resource == "secrets"
        && c.namespace == "apsides-system"
        && c.names == ["apsides-rollout-key-example"]));
    let mut declassified = secret_fixture();
    declassified["inputs"][0]["sensitive"] = json!(false);
    assert!(parse_and_validate(&declassified.to_string()).is_err());
    Ok(())
}

#[test]
fn managed_config_uses_authoritative_projection_only_after_successful_apply() -> TestResult {
    let mut value = fixture();
    value["resources"].as_array_mut().ok_or("fixture resources is not an array")?.push(json!({"id":"owned-config","apiVersion":"v1","kind":"ConfigMap","name":"external","namespace":"workload","desired":{"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"external","namespace":"workload"},"data":{"fixture":"synthetic-only"}},"lifecycle":{"deletionPolicy":"orphan"},"source":source()}));
    assert!(
        parse_and_validate(&value.to_string()).is_err(),
        "observed alias must be rejected"
    );
    value["inputs"][0]["mode"] = json!("managed");
    value["inputs"][0]["managedResourceId"] = json!("owned-config");
    let plan = plan(&value)?;
    let expected = evaluate_rollout(
        &plan,
        "api",
        &snapshots("config", json!({"fixture":"synthetic-only"})),
        None,
    )?;
    let drift = evaluate_rollout(
        &plan,
        "api",
        &snapshots("config", json!({"fixture":"UNAPPROVED-DRIFT"})),
        None,
    )?;
    assert_eq!(expected, drift);
    let not_applied = BTreeMap::from([(
        "config".into(),
        InputSnapshot::Available {
            data: json!({}),
            authoritative_applied: false,
        },
    )]);
    assert!(matches!(
        evaluate_rollout(&plan, "api", &not_applied, None)?,
        RolloutOutcome::Blocked {
            reason: BlockReason::ManagedSourceNotApplied,
            ..
        }
    ));
    Ok(())
}

#[test]
fn generated_coverage_does_not_claim_unexecuted_integration_evidence() -> TestResult {
    for fixture in [fixture(), secret_fixture()] {
        let plan = plan(&fixture)?;
        let report = run_semantic_tests(&plan)?;
        assert_eq!(report.ir_digest, plan.ir_digest);
        assert!(!report.production_release_ready);
        assert!(report.test_only);
        assert_eq!(report.results.len(), 16);
        assert_eq!(
            report
                .results
                .iter()
                .filter(|r| r.status == CaseStatus::Passed)
                .count(),
            10
        );
        assert_eq!(
            report
                .results
                .iter()
                .filter(|r| r.status == CaseStatus::Unsupported)
                .count(),
            6
        );
        assert!(
            report
                .results
                .iter()
                .all(|r| r.status != CaseStatus::Failed)
        );
        assert!(!serde_json::to_string(&report)?.contains("c3ludGhldGljLW9ubHk="));
    }
    Ok(())
}

fn mixed_modes_fixture() -> TestResult<Value> {
    let mut value = fixture();
    value["resources"].as_array_mut().ok_or("fixture resources is not an array")?.push(json!({
        "id":"managed-config","apiVersion":"v1","kind":"ConfigMap","name":"managed-config","namespace":"workload",
        "desired":{"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"managed-config","namespace":"workload"},"data":{"fixture":"managed-baseline"}},
        "lifecycle":{"deletionPolicy":"orphan"},"source":source()
    }));
    value["inputs"].as_array_mut().ok_or("fixture inputs is not an array")?.extend([
        json!({"id":"secret","apiVersion":"v1","kind":"Secret","name":"external-secret","namespace":"workload","mode":"observed","projection":["data"],"sensitive":true,"missing":"block-dependent-mutations","source":source()}),
        json!({"id":"managed","apiVersion":"v1","kind":"ConfigMap","name":"managed-config","namespace":"workload","mode":"managed","managedResourceId":"managed-config","projection":["data"],"sensitive":false,"missing":"block-dependent-mutations","source":source()}),
    ]);
    value["reactions"][0]["inputs"] = json!(["config", "secret", "managed"]);
    Ok(value)
}

#[test]
fn generated_semantics_exercise_every_reaction_input_and_separate_real_auth() -> TestResult {
    let value = mixed_modes_fixture()?;
    let report = run_semantic_tests(&plan(&value)?)?;
    for scenario in [
        "projected-change",
        "coalesced-inputs",
        "missing-input",
        "input-returned",
        "unauthorized-input",
        "unavailable-input",
        "invalid-input",
    ] {
        let result = report
            .results
            .iter()
            .find(|result| result.case.scenario == scenario)
            .ok_or("generated plan is missing the required scenario")?;
        assert_eq!(result.status, CaseStatus::Passed);
        assert!(result.detail.contains("[config,secret]"));
        assert_eq!(result.case.input_ids, ["config", "secret"]);
    }
    let credential_case = report
        .results
        .iter()
        .find(|result| result.case.scenario == "credential-read-denial")
        .ok_or("generated plan is missing the credential-read-denial scenario")?;
    assert_eq!(credential_case.case.layer, "api");
    assert_eq!(credential_case.status, CaseStatus::Unsupported);
    assert!(!report.production_release_ready);
    Ok(())
}

#[test]
fn generated_cases_preserve_managed_and_observed_applicability_without_fabricated_repairs()
-> TestResult {
    let value = mixed_modes_fixture()?;
    let compiled = plan(&value)?;
    for (scenario, layer) in [
        ("managed-drift-repair", "workload"),
        ("managed-missing", "api"),
        ("managed-read-denial", "api"),
        ("managed-unavailable", "api"),
    ] {
        let matching: Vec<_> = compiled
            .test_plan
            .iter()
            .filter(|case| case.scenario == scenario)
            .collect();
        assert_eq!(matching.len(), 1);
        assert_eq!(matching[0].input_ids, ["managed"]);
        assert_eq!(matching[0].layer, layer);
        let report = run_semantic_tests(&compiled)?;
        assert_eq!(
            report
                .results
                .iter()
                .find(|r| r.case.scenario == scenario)
                .ok_or("generated plan is missing the required scenario")?
                .status,
            CaseStatus::Unsupported
        );
    }
    let initial = compiled
        .test_plan
        .iter()
        .find(|case| case.scenario == "initial-evaluation")
        .ok_or("generated plan is missing the initial-evaluation case")?;
    assert_eq!(initial.input_ids, ["config", "managed", "secret"]);
    let mut managed_only = value;
    managed_only["reactions"][0]["inputs"] = json!(["managed"]);
    let only = plan(&managed_only)?;
    assert_eq!(only.test_plan.len(), 11);
    assert!(
        only.test_plan
            .iter()
            .all(|case| case.input_ids == ["managed"])
    );
    assert!(!only.test_plan.iter().any(|case| matches!(
        case.scenario.as_str(),
        "projected-change"
            | "coalesced-inputs"
            | "missing-input"
            | "credential-read-denial"
            | "restart-and-relist"
    )));
    assert!(
        run_semantic_tests(&only)?
            .results
            .iter()
            .all(|result| result.status != CaseStatus::Failed)
    );
    Ok(())
}

#[test]
fn generated_case_identities_and_applicability_ignore_declaration_order() -> TestResult {
    let mut value = mixed_modes_fixture()?;
    let mut additional = value["reactions"][0].clone();
    additional["id"] = json!("additional");
    value["reactions"]
        .as_array_mut()
        .ok_or("fixture reactions is not an array")?
        .push(additional);
    let baseline = plan(&value)?.test_plan;
    value["inputs"]
        .as_array_mut()
        .ok_or("fixture inputs is not an array")?
        .reverse();
    value["resources"]
        .as_array_mut()
        .ok_or("fixture resources is not an array")?
        .reverse();
    value["reactions"]
        .as_array_mut()
        .ok_or("fixture reactions is not an array")?
        .reverse();
    for reaction in value["reactions"]
        .as_array_mut()
        .ok_or("fixture reactions is not an array")?
    {
        reaction["inputs"]
            .as_array_mut()
            .ok_or("reaction inputs is not an array")?
            .reverse();
    }
    assert_eq!(baseline, plan(&value)?.test_plan);
    let unique: std::collections::BTreeSet<_> = baseline
        .iter()
        .map(|case| (&case.reaction_id, &case.scenario))
        .collect();
    assert_eq!(unique.len(), baseline.len());
    Ok(())
}

#[test]
fn managed_drift_repair_requires_a_declared_owned_data_key() -> TestResult {
    let mut value = mixed_modes_fixture()?;
    value["reactions"][0]["inputs"] = json!(["managed"]);
    let resource = value["resources"]
        .as_array_mut()
        .ok_or("fixture resources is not an array")?
        .iter_mut()
        .find(|r| r["id"] == "managed-config")
        .ok_or("fixture has no managed-config resource")?;
    resource["desired"]["data"] = json!({});
    let compiled = plan(&value)?;
    assert!(
        !compiled
            .test_plan
            .iter()
            .any(|case| case.scenario == "managed-drift-repair")
    );
    for scenario in [
        "managed-missing",
        "managed-read-denial",
        "managed-unavailable",
    ] {
        assert!(
            compiled
                .test_plan
                .iter()
                .any(|case| case.scenario == scenario && case.input_ids == ["managed"])
        );
    }
    Ok(())
}

#[test]
fn forced_resource_requires_exact_policy_acceptance_and_force_aware_evidence() -> TestResult {
    let baseline = plan(&fixture())?;
    let mut value = fixture();
    value["resources"][0]["force"] = json!(true);
    let forced = plan(&value)?;
    assert_ne!(baseline.ir_digest, forced.ir_digest);
    assert!(
        forced
            .indirect_risks
            .contains(&"force-apply:Deployment/workload/api".into())
    );
    assert!(validate_ceiling(&forced, &ceiling(&baseline)).is_err());
    validate_ceiling(&forced, &ceiling(&forced))?;
    assert!(
        forced
            .test_plan
            .iter()
            .any(|case| case.scenario == "forced-field-conflict")
    );
    assert!(
        !forced
            .test_plan
            .iter()
            .any(|case| case.scenario == "field-conflict")
    );
    value["resources"][0]["force"] = json!(false);
    assert_eq!(plan(&value)?, baseline);
    Ok(())
}

fn stateful() -> Value {
    let mut ir = fixture();
    ir["reactions"] = json!([]);
    let spec = &mut ir["resources"][0]["desired"]["spec"];
    spec["strategy"] = json!({"type":"Recreate"});
    let pod = &mut spec["template"]["spec"];
    let image = pod["containers"][0]["image"].clone();
    pod["terminationGracePeriodSeconds"] = json!(60);
    pod["securityContext"] = json!({
        "runAsNonRoot":true,"runAsUser":10001,"runAsGroup":10001,"fsGroup":10001,
        "fsGroupChangePolicy":"OnRootMismatch","seccompProfile":{"type":"RuntimeDefault"}});
    pod["volumes"] = json!([
        {"name":"data","persistentVolumeClaim":{"claimName":"api-data"}},
        {"name":"config","configMap":{"name":"api-config"}},
        {"name":"keys","secret":{"secretName":"api","items":[{"key":"keys.json","path":"keys.json"}]}}
    ]);
    pod["initContainers"] = json!([{
        "name":"keys","image":image,"command":["install","/etc/api/keys/keys.json","/var/lib/api/"],
        "volumeMounts":[
            {"name":"data","mountPath":"/var/lib/api"},
            {"name":"keys","mountPath":"/etc/api/keys","readOnly":true}]
    }]);
    let app = &mut pod["containers"][0];
    app["ports"] = json!([{"name":"http","containerPort":8080}]);
    app["startupProbe"] =
        json!({"httpGet":{"path":"/health","port":"http"},"periodSeconds":5,"failureThreshold":60});
    app["volumeMounts"] = json!([
        {"name":"data","mountPath":"/var/lib/api"},
        {"name":"config","mountPath":"/etc/api/config","readOnly":true}]);
    let source = ir["resources"][0]["source"].clone();
    if let Some(resources) = ir["resources"].as_array_mut() {
        resources.push(json!({
            "id":"data","apiVersion":"v1","kind":"PersistentVolumeClaim","name":"api-data",
            "namespace":"workload","desired":{"apiVersion":"v1","kind":"PersistentVolumeClaim",
                "metadata":{"name":"api-data","namespace":"workload"},
                "spec":{"accessModes":["ReadWriteOnce"],"storageClassName":"replicated",
                    "resources":{"requests":{"storage":"20Gi"}}}},
            "lifecycle":{"deletionPolicy":"orphan"},"source":source}));
    }
    ir
}

#[test]
fn stateful_workloads_declare_storage_and_report_its_risks() -> TestResult {
    let mut ir = stateful();
    let compiled = plan(&ir)?;
    for (verb, names) in [("patch", vec!["api-data"]), ("create", vec![])] {
        assert!(compiled.capabilities.iter().any(|c| {
            c.api_group.is_empty()
                && c.resource == "persistentvolumeclaims"
                && c.verb == verb
                && c.names == names
        }));
    }
    let risks = &compiled.indirect_risks;
    assert!(risks.contains(&"workload-secret-reference".into()));
    assert!(!risks.contains(&"persistent-data-deletion".into()));
    assert!(!risks.contains(&"mutable-workload-image".into()));

    ir["resources"][1]["lifecycle"]["deletionPolicy"] = json!("delete");
    ir["resources"][0]["desired"]["spec"]["template"]["spec"]["initContainers"][0]["image"] =
        json!("example.invalid/api:latest");
    let compiled = plan(&ir)?;
    let risks = &compiled.indirect_risks;
    assert!(risks.contains(&"persistent-data-deletion".into()));
    assert!(risks.contains(&"mutable-workload-image".into()));
    assert!(
        derive_surface(&compiled)
            .images
            .iter()
            .any(|image| image.container == "keys" && !image.pinned)
    );
    Ok(())
}

fn rejects_each(ir: &Value, cases: Vec<(String, Value)>) -> TestResult {
    for (path, rejected) in cases {
        let mut invalid = ir.clone();
        let (parent, field) = path.rsplit_once('/').ok_or("path")?;
        let parent = invalid.pointer_mut(parent).ok_or("parent")?;
        if let Some(items) = parent.as_array_mut() {
            items[field.parse::<usize>()?] = rejected.clone();
        } else {
            parent[field] = rejected.clone();
        }
        assert!(plan(&invalid).is_err(), "{path} accepted {rejected}");
    }
    Ok(())
}

#[test]
fn stateful_workloads_reject_wider_storage_and_pod_effects() -> TestResult {
    let pod = "/resources/0/desired/spec/template/spec";
    let claim = "/resources/1/desired/spec";
    rejects_each(
        &stateful(),
        vec![
            (format!("{claim}/accessModes"), json!([])),
            (
                format!("{claim}/accessModes"),
                json!(["ReadWriteOnce", "ReadWriteOnce"]),
            ),
            (format!("{claim}/accessModes/0"), json!("Any")),
            (format!("{claim}/storageClassName"), json!("")),
            (format!("{claim}/resources"), json!({})),
            (format!("{claim}/resources/requests/storage"), json!("0Gi")),
            (
                format!("{claim}/resources/requests/storage"),
                json!("1.5Gi"),
            ),
            (
                format!("{claim}/resources"),
                json!({"requests":{"storage":"1Gi"},"limits":{"storage":"2Gi"}}),
            ),
            (
                "/resources/0/desired/spec/strategy/type".into(),
                json!("OnDelete"),
            ),
            (format!("{pod}/terminationGracePeriodSeconds"), json!(0)),
            (format!("{pod}/securityContext/fsGroup"), json!(0)),
            (
                format!("{pod}/securityContext/fsGroupChangePolicy"),
                json!("Never"),
            ),
            (format!("{pod}/volumes/0"), json!({"name":"data"})),
            (
                format!("{pod}/volumes/0"),
                json!({"name":"data","hostPath":{"path":"/srv"}}),
            ),
            (
                format!("{pod}/volumes/0"),
                json!({"name":"data","persistentVolumeClaim":{"claimName":"api-data"},"configMap":{"name":"api-config"}}),
            ),
            (
                format!("{pod}/volumes/0"),
                json!({"name":"data","emptyDir":{"medium":"Memory","sizeLimit":"4Mi"}}),
            ),
            (format!("{pod}/volumes/1/name"), json!("data")),
            (
                format!("{pod}/volumes/1/configMap/name"),
                json!("apsides-environment"),
            ),
            (
                format!("{pod}/volumes/2/secret/items/0/path"),
                json!("../keys.json"),
            ),
            (
                format!("{pod}/volumes/2/secret/items/0/path"),
                json!("/keys.json"),
            ),
            (format!("{pod}/volumes/2/secret/items/0/mode"), json!(511)),
        ],
    )
}

#[test]
fn stateful_workloads_reject_wider_container_and_mount_effects() -> TestResult {
    let pod = "/resources/0/desired/spec/template/spec";
    rejects_each(
        &stateful(),
        vec![
            (format!("{pod}/initContainers/0/name"), json!("api")),
            (
                format!("{pod}/initContainers/0/restartPolicy"),
                json!("Always"),
            ),
            (
                format!("{pod}/initContainers/0/securityContext"),
                json!({"privileged":true}),
            ),
            (
                format!("{pod}/initContainers/0/env"),
                json!([{"name":"A","valueFrom":{"fieldRef":{"fieldPath":"status.hostIP"}}}]),
            ),
            (
                format!("{pod}/initContainers/0/readinessProbe"),
                json!({"httpGet":{"path":"/","port":8080}}),
            ),
            (
                format!("{pod}/containers/0/startupProbe/failureThreshold"),
                json!(0),
            ),
            (
                format!("{pod}/containers/0/volumeMounts/1/name"),
                json!("missing"),
            ),
            (
                format!("{pod}/containers/0/volumeMounts/1/name"),
                json!("data"),
            ),
            (
                format!("{pod}/containers/0/volumeMounts/1/mountPath"),
                json!("/"),
            ),
            (
                format!("{pod}/containers/0/volumeMounts/1/mountPath"),
                json!("etc/api"),
            ),
            (
                format!("{pod}/containers/0/volumeMounts/1/mountPath"),
                json!("/etc/../api"),
            ),
            (
                format!("{pod}/containers/0/volumeMounts/1/mountPath"),
                json!("/var/lib"),
            ),
            (
                format!("{pod}/containers/0/volumeMounts/1/mountPath"),
                json!("/var/lib/api/config"),
            ),
            (
                format!("{pod}/containers/0/volumeMounts/1/subPath"),
                json!("forge"),
            ),
        ],
    )
}
