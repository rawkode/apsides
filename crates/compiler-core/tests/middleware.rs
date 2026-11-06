use compiler_core::{CompiledPlan, IR_SCHEMA, Result, parse_and_validate};
use serde_json::{Value, json};

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn fixture() -> Value {
    let source = json!({"file":"app.tsx", "line":1, "column":1});
    let target = json!({
        "id":"api", "apiVersion":"apps/v1", "kind":"Deployment", "name":"api", "namespace":"workload",
        "desired":{"apiVersion":"apps/v1", "kind":"Deployment", "metadata":{"name":"api", "namespace":"workload"},
            "spec":{"replicas":3, "selector":{"matchLabels":{"app":"api"}}, "template":{"metadata":{"labels":{"app":"api"}}, "spec":{"containers":[{"name":"api", "image":"api:v1"}]}}}},
        "lifecycle":{"deletionPolicy":"orphan"}, "source":source,
    });
    let variant = |key: &str| {
        let mut resource = target.clone();
        resource["id"] = json!(format!("api-{key}"));
        resource["name"] = json!(format!("api-{key}"));
        resource["desired"]["metadata"]["name"] = json!(format!("api-{key}"));
        resource["desired"]["spec"]["selector"]["matchLabels"]["apsides.dev/middleware"] =
            json!("api-middleware");
        resource["desired"]["spec"]["selector"]["matchLabels"]["apsides.dev/variant"] = json!(key);
        resource["desired"]["spec"]["template"]["metadata"]["labels"]["apsides.dev/middleware"] =
            json!("api-middleware");
        resource["desired"]["spec"]["template"]["metadata"]["labels"]["apsides.dev/variant"] =
            json!(key);
        resource["middlewareOwner"] = json!("api-middleware");
        resource
    };
    json!({
        "schemaVersion":IR_SCHEMA,
        "domain":{"id":"example", "namespace":"workload", "controlNamespace":"control", "clusterBinding":"cluster", "policyRef":"policy", "enforcement":"api-bound", "minKubernetesVersion":"1.34",
            "budgets":{"maxResources":32,"maxInputs":32,"maxReactions":32,"maxObjectBytes":262_144,"maxQueueDepth":32,"maxConcurrentRequests":4}},
        "resources":[variant("green"),variant("blue"),{
            "id":"frontend", "apiVersion":"v1", "kind":"Service", "name":"frontend", "namespace":"workload",
            "desired":{"apiVersion":"v1","kind":"Service","metadata":{"name":"frontend","namespace":"workload"},"spec":{"selector":{"app":"api"},"ports":[{"port":80}]}},
            "lifecycle":{"deletionPolicy":"orphan"}, "source":source, "middlewareSelectorOwner":"api-middleware"
        }],
        "inputs":[], "reactions":[], "handlers":[], "outputs":[],
        "middlewares":[{"id":"api-middleware", "target":target, "module":"blue-green.ts", "export":"default", "config":{"service":{"$resource":"frontend"}},
            "variants":[{"key":"green","resource":"api-green"},{"key":"blue","resource":"api-blue"}],
            "applyFields":["spec.replicas"], "serviceReads":["frontend"], "services":["frontend"], "egress":[{"host":"prometheus.example.com","port":443}],
            "bundleSha256":"1".repeat(64), "source":source}],
        "provenance":{"compiler":"apsides/0.1","inputs":[{"path":"app.tsx","sha256":"0".repeat(64)},{"path":"blue-green.ts","sha256":"1".repeat(64)}]},
    })
}

fn plan(value: &Value) -> Result<CompiledPlan> {
    parse_and_validate(&value.to_string())
}

#[test]
fn fractional_config_uses_a_canonical_finite_number_marker() -> TestResult {
    let mut value = fixture();
    value["middlewares"][0]["config"]["numbers"] = json!([
        {"$number":"3f847ae147ae147b"}, // 0.01
        {"$number":"0000000000000001"}, // smallest positive subnormal
        {"$number":"7fefffffffffffff"}, // largest finite double
        {"$number":"4340000000000000"}, // first integer outside the safe range
        {"$number":"8000000000000000"}, // negative zero
        0
    ]);
    plan(&value)?;

    for marker in [
        json!({"$number":"3F847AE147AE147B"}),
        json!({"$number":"3f847ae147ae147"}),
        json!({"$number":"7ff0000000000000"}), // infinity
        json!({"$number":"7ff8000000000000"}), // NaN
        json!({"$number":"3ff0000000000000"}), // a safe integer uses JSON directly
        json!({"$number":"3f847ae147ae147b", "extra": true}),
        json!({"$number":1}),
    ] {
        value["middlewares"][0]["config"]["numbers"] = json!([marker]);
        assert!(plan(&value).is_err());
    }
    Ok(())
}

#[test]
fn direct_native_validation_rejects_unencoded_config_numbers() -> TestResult {
    let mut ir = plan(&fixture())?.ir;
    for number in [json!(0.01), json!(-0.0), json!(9_007_199_254_740_992_u64)] {
        ir.middlewares[0].config["nested"] = json!([number]);
        assert!(compiler_core::validate(&ir).is_err());
    }
    ir.middlewares[0].config["nested"] = json!([{"$number":"3f847ae147ae147b"}]);
    compiler_core::validate(&ir)?;
    Ok(())
}

#[test]
fn derives_only_finite_variant_and_selector_effects() -> Result<()> {
    let plan = plan(&fixture())?;
    assert!(
        !plan
            .ir
            .resources
            .iter()
            .any(|resource| resource.name == "api")
    );
    for (target, operation, paths) in [
        (
            "api-green",
            "middleware-apply",
            vec![
                "/spec/replicas",
                "/spec/template/metadata/annotations/apsides.dev~1revision",
            ],
        ),
        (
            "api-blue",
            "middleware-apply",
            vec![
                "/spec/replicas",
                "/spec/template/metadata/annotations/apsides.dev~1revision",
            ],
        ),
        ("frontend", "middleware-route", vec!["/spec/selector"]),
    ] {
        assert!(plan.effects.iter().any(|effect| effect.target == target
            && effect.operation == operation
            && effect.field_paths == paths));
    }
    for name in ["api-green", "api-blue", "frontend"] {
        for verb in ["get", "list", "watch"] {
            assert!(
                plan.capabilities
                    .iter()
                    .any(|capability| capability.verb == verb && capability.names == [name])
            );
        }
    }
    for verb in ["get", "update"] {
        assert!(
            plan.capabilities
                .iter()
                .any(|capability| capability.verb == verb
                    && capability.namespace == "control"
                    && capability.resource == "secrets"
                    && capability.names == ["apsides-workflow-example-api-middleware"])
        );
    }
    Ok(())
}

#[test]
fn rejects_forged_ownership_and_unauthorized_variant_changes() {
    let mut bad = Vec::new();
    let mut value = fixture();
    value["resources"][0]["desired"]["spec"]["template"]["spec"]["containers"][0]["image"] =
        json!("attacker:v1");
    bad.push(value);
    let mut value = fixture();
    value["resources"][0]["middlewareOwner"] = json!("someone-else");
    bad.push(value);
    let mut value = fixture();
    value["resources"][2]["middlewareSelectorOwner"] = json!("someone-else");
    bad.push(value);
    let mut value = fixture();
    value["middlewares"][0]["services"] = json!([]);
    bad.push(value);
    let mut value = fixture();
    value["middlewares"][0]["serviceReads"] = json!([]);
    bad.push(value);
    let mut value = fixture();
    value["resources"][2]["desired"]["spec"]["selector"]["app"] = json!("another-workload");
    bad.push(value);
    let mut value = fixture();
    value["middlewares"][0]["config"] = json!({"service":{"$resource":"missing"}});
    bad.push(value);
    let mut value = fixture();
    value["middlewares"][0]["config"] = json!({"service":{"$resource":"frontend","extra":true}});
    bad.push(value);
    let mut value = fixture();
    value["middlewares"][0]["config"]["padding"] = json!("x".repeat(64 * 1024));
    bad.push(value);
    let mut value = fixture();
    value["middlewares"][0]["applyFields"] = json!(["spec.template"]);
    bad.push(value);
    let mut value = fixture();
    value["middlewares"][0]["egress"] = json!([{"host":"127.0.0.1","port":443}]);
    bad.push(value);
    let mut value = fixture();
    value["middlewares"][0]["variants"][1] = value["middlewares"][0]["variants"][0].clone();
    bad.push(value);
    let mut value = fixture();
    value["resources"][2]["desired"]["spec"]["selector"]["apsides.dev/variant"] = json!("green");
    bad.push(value);
    for (index, value) in bad.iter().enumerate() {
        assert!(
            plan(value).is_err(),
            "invalid middleware fixture {index} accepted"
        );
    }
}

#[test]
fn read_only_services_do_not_gain_selector_write_authority() -> TestResult {
    let mut value = fixture();
    value["middlewares"][0]["services"] = json!([]);
    // This unrelated Service does not select the target Pods.
    value["resources"][2]["desired"]["spec"]["selector"]["app"] = json!("other");
    value["resources"][2]
        .as_object_mut()
        .ok_or("resource object")?
        .remove("middlewareSelectorOwner");
    let plan = plan(&value)?;
    assert!(
        plan.capabilities
            .iter()
            .any(|capability| capability.resource == "services"
                && capability.verb == "get"
                && capability.names == ["frontend"])
    );
    assert!(
        !plan
            .effects
            .iter()
            .any(|effect| effect.operation == "middleware-route")
    );
    Ok(())
}

#[test]
fn rejects_unbound_managed_selectors_that_can_reach_a_variant() -> TestResult {
    let mut value = fixture();
    let mut another_service = value["resources"][2].clone();
    another_service["id"] = json!("admin");
    another_service["name"] = json!("admin");
    another_service["desired"]["metadata"]["name"] = json!("admin");
    another_service
        .as_object_mut()
        .ok_or("resource object")?
        .remove("middlewareSelectorOwner");
    value["resources"]
        .as_array_mut()
        .ok_or("resource array")?
        .push(another_service);
    assert!(plan(&value).is_err());
    let mut value = fixture();
    let mut another_deployment = value["middlewares"][0]["target"].clone();
    another_deployment["id"] = json!("other-deployment");
    another_deployment["name"] = json!("other-deployment");
    another_deployment["desired"]["metadata"]["name"] = json!("other-deployment");
    value["resources"]
        .as_array_mut()
        .ok_or("resource array")?
        .push(another_deployment);
    assert!(plan(&value).is_err());
    assert!(
        plan(&fixture())?
            .indirect_risks
            .contains(&"middleware-uncontrolled-routing".into())
    );
    Ok(())
}

#[test]
fn reserves_object_budget_for_the_runtime_revision_annotation() -> TestResult {
    let mut value = fixture();
    value["domain"]["budgets"]["maxObjectBytes"] = json!(1024);
    let mut found = false;
    for length in 1..1024 {
        let padding = "x".repeat(length);
        value["middlewares"][0]["target"]["desired"]["metadata"]["annotations"]["padding"] =
            json!(padding);
        value["resources"][0]["desired"]["metadata"]["annotations"]["padding"] = json!(padding);
        value["resources"][1]["desired"]["metadata"]["annotations"]["padding"] = json!(padding);
        let bytes = compiler_core::canonical_bytes(&value["resources"][0]["desired"])?.len();
        if (950..=1024).contains(&bytes) {
            let error = plan(&value)
                .err()
                .ok_or("runtime annotation must fit the object budget")?;
            assert!(error.to_string().contains("after overrides"), "{error}");
            found = true;
            break;
        }
    }
    assert!(found, "could not construct an object near the budget");
    Ok(())
}
