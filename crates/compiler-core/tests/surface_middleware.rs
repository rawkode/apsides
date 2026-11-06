use compiler_core::*;
use serde_json::{Value, json};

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
            "applyFields":["spec.replicas"], "services":["frontend"], "serviceReads":["frontend"], "egress":[{"host":"prometheus.example.com","port":443}],
            "bundleSha256":"1".repeat(64), "source":source}],
        "provenance":{"compiler":"apsides/0.1","inputs":[{"path":"app.tsx","sha256":"0".repeat(64)},{"path":"blue-green.ts","sha256":"1".repeat(64)}]},
    })
}

fn plan(value: &Value) -> Result<CompiledPlan> {
    parse_and_validate(&value.to_string())
}

#[test]
fn middleware_surface_names_every_granted_identity_and_field() -> Result<()> {
    let surface = derive_surface(&plan(&fixture())?);
    let row = &surface.middlewares[0];
    assert_eq!(row.id, "api-middleware");
    assert_eq!(row.target.id, "api");
    assert_eq!(
        row.variants
            .iter()
            .map(|v| v.key.as_str())
            .collect::<Vec<_>>(),
        ["blue", "green"]
    );
    assert_eq!(row.variants[0].resource.name, "api-blue");
    assert_eq!(
        row.variants[0].selector["matchLabels"]["apsides.dev/variant"],
        "blue"
    );
    assert_eq!(row.services[0].resource.id, "frontend");
    assert_eq!(row.services[0].fields, ["/spec/selector"]);
    assert_eq!(row.apply_fields, ["spec.replicas"]);
    assert_eq!(row.egress[0].host, "prometheus.example.com");
    assert!(surface.egress.is_empty());
    let bytes = canonical_bytes(&surface)?;
    let encoded = String::from_utf8_lossy(&bytes);
    assert!(!encoded.contains("blue-green.ts"));
    assert!(!encoded.contains("bundleSha256"));
    assert!(!encoded.contains("$resource"));
    Ok(())
}

#[test]
fn middleware_surface_is_independent_of_declaration_order() -> Result<()> {
    let mut ir = fixture();
    let base = canonical_bytes(&derive_surface(&plan(&ir)?))?;
    ir["resources"]
        .as_array_mut()
        .ok_or_else(|| Error::Invalid("fixture resources".into()))?
        .reverse();
    ir["middlewares"][0]["variants"]
        .as_array_mut()
        .ok_or_else(|| Error::Invalid("fixture variants".into()))?
        .reverse();
    assert_eq!(base, canonical_bytes(&derive_surface(&plan(&ir)?))?);
    Ok(())
}

#[test]
fn no_middleware_keeps_existing_surface_and_diff_wire_shape() -> Result<()> {
    let mut surface = derive_surface(&plan(&fixture())?);
    surface.middlewares.clear();
    let encoded = canonical_bytes(&surface)?;
    assert!(!String::from_utf8_lossy(&encoded).contains("middlewares"));
    let decoded: Surface =
        serde_json::from_slice(&encoded).map_err(|error| Error::Invalid(error.to_string()))?;
    assert_eq!(decoded, surface);
    let diff = diff_surfaces(&surface, &surface);
    assert!(!String::from_utf8_lossy(&canonical_bytes(&diff)?).contains("middlewares"));
    assert!(!render_markdown(&diff).contains("middlewares"));
    Ok(())
}

#[test]
fn middleware_authority_changes_are_diffed_and_policy_reviewed() -> Result<()> {
    let base = derive_surface(&plan(&fixture())?);
    let mut head = base.clone();
    head.middlewares[0]
        .apply_fields
        .push("spec.template".into());
    head.middlewares[0].egress.push(SurfaceMiddlewareEgress {
        host: "another.example.com".into(),
        port: 8443,
    });
    let diff = diff_surfaces(&base, &head);
    assert_eq!(diff.middlewares.changed.len(), 1);
    assert_eq!(diff.middlewares.changed[0].base, base.middlewares[0]);
    assert_eq!(diff.middlewares.changed[0].head, head.middlewares[0]);
    let policy = parse_policy(
        r#"{"schemaVersion":"apsides.dev/surface-policy/v1","requireApproval":["middlewares.added","middlewares.changed","egress.added"]}"#,
    )?;
    assert_eq!(
        evaluate_policy(&policy, &diff),
        [PolicyRule::MiddlewaresChanged, PolicyRule::EgressAdded]
    );
    let reversed = diff_surfaces(&head, &base);
    assert_eq!(
        evaluate_policy(&policy, &reversed),
        [PolicyRule::MiddlewaresChanged]
    );
    let markdown = render_markdown(&diff);
    assert!(markdown.contains("spec.template"));
    assert!(markdown.contains("frontend=workload/frontend fields=[/spec/selector]"));
    assert!(markdown.contains("another.example.com:8443"));
    Ok(())
}

#[test]
fn middleware_and_handler_ids_never_share_egress_identity() -> Result<()> {
    let head = derive_surface(&plan(&fixture())?);
    let mut base = head.clone();
    base.middlewares.clear();
    base.handlers.push(SurfaceHandler {
        id: "api-middleware".into(),
        trigger: "settings".into(),
        inputs: vec!["settings".into()],
        outputs: vec![],
    });
    base.egress.push(SurfaceEgress {
        host: "prometheus.example.com".into(),
        port: 443,
        handler: "api-middleware".into(),
    });
    let mut next = base.clone();
    next.middlewares = head.middlewares;
    let diff = diff_surfaces(&base, &next);
    assert!(diff.egress.is_empty());
    assert!(diff.handlers.is_empty());
    assert_eq!(diff.middlewares.added.len(), 1);
    let policy = SurfacePolicy {
        schema_version: SURFACE_POLICY_SCHEMA.into(),
        require_approval: vec![PolicyRule::MiddlewaresAdded, PolicyRule::EgressAdded],
    };
    assert_eq!(
        evaluate_policy(&policy, &diff),
        [PolicyRule::MiddlewaresAdded, PolicyRule::EgressAdded]
    );
    Ok(())
}

#[test]
fn middleware_markdown_escapes_author_controlled_values() -> Result<()> {
    let mut head = derive_surface(&plan(&fixture())?);
    let mut base = head.clone();
    base.middlewares.clear();
    head.middlewares[0].id = "evil\n```\u{202e}".into();
    head.middlewares[0].variants[0].selector = json!({"matchLabels":{"key":"value\n```"}});
    let markdown = render_markdown(&diff_surfaces(&base, &head));
    assert!(markdown.contains("````diff"));
    assert!(markdown.contains("evil\\n```\\u{202e}"));
    assert!(!markdown.contains('\u{202e}'));
    Ok(())
}

#[test]
fn middleware_present_gates_private_behavior_changes_without_projecting_them() -> Result<()> {
    let base = derive_surface(&plan(&fixture())?);
    let diff = diff_surfaces(&base, &base);
    let policy = parse_policy(
        r#"{"schemaVersion":"apsides.dev/surface-policy/v1","requireApproval":["middlewares.present","middlewares.changed"]}"#,
    )?;
    assert_eq!(
        evaluate_policy(&policy, &diff),
        [PolicyRule::MiddlewaresPresent]
    );
    let mut empty = base;
    empty.middlewares.clear();
    assert!(evaluate_policy(&policy, &diff_surfaces(&empty, &empty)).is_empty());
    Ok(())
}
