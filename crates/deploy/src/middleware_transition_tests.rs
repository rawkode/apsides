use super::*;
use inventory::{INVENTORY_SCHEMA, InventorySnapshot, ResourceKey, TrackedResource};
use serde_json::{Value, json};

type TestResult = std::result::Result<(), Box<dyn std::error::Error + Send + Sync>>;

fn resource(kind: &str, name: &str) -> Value {
    json!({
        "id":name, "apiVersion":if kind == "Service" { "v1" } else { "apps/v1" },
        "kind":kind, "name":name, "namespace":"workload", "desired":{},
        "lifecycle":{"deletionPolicy":"orphan"}, "source":{"file":"app.tsx","line":1,"column":1},
    })
}

fn ir() -> std::result::Result<compiler_core::Ir, serde_json::Error> {
    let target = resource("Deployment", "api");
    let mut green = resource("Deployment", "api-green");
    green["middlewareOwner"] = json!("api-rollout");
    let mut blue = resource("Deployment", "api-blue");
    blue["middlewareOwner"] = json!("api-rollout");
    let mut service = resource("Service", "frontend");
    service["middlewareSelectorOwner"] = json!("api-rollout");
    serde_json::from_value(json!({
        "schemaVersion":"apsides.dev/ir/v2",
        "domain":{"id":"example","namespace":"workload","controlNamespace":"control","clusterBinding":"cluster","policyRef":"policy","enforcement":"api-bound","minKubernetesVersion":"1.34","budgets":{"maxResources":32,"maxInputs":32,"maxReactions":32,"maxObjectBytes":262_144,"maxQueueDepth":32,"maxConcurrentRequests":4}},
        "resources":[green,blue,service], "inputs":[], "reactions":[], "handlers":[], "outputs":[],
        "middlewares":[{"id":"api-rollout","target":target,"module":"rollout.ts","export":"default","config":{"endpoint":"https://example.com"},
            "variants":[{"key":"green","resource":"api-green"},{"key":"blue","resource":"api-blue"}],
            "egress":[],"serviceReads":["frontend"],"services":["frontend"],"applyFields":["spec.replicas"],"bundleSha256":"a".repeat(64),"source":{"file":"app.tsx","line":1,"column":1}}],
        "provenance":{"compiler":"test","inputs":[{"path":"app.tsx","sha256":"a".repeat(64)}]},
    }))
}

fn snapshot(resources: Vec<TrackedResource>) -> InventorySnapshot {
    InventorySnapshot {
        schema_version: INVENTORY_SCHEMA.into(),
        generation: "old".into(),
        resources,
        middleware_topology_digest: None,
    }
}

fn tracked(group: &str, plural: &str, kind: &str, name: &str) -> TrackedResource {
    TrackedResource {
        identity: ResourceKey {
            api_group: group.into(),
            resource: plural.into(),
            namespace: "workload".into(),
            name: name.into(),
        },
        api_version: if group.is_empty() {
            "v1".into()
        } else {
            "apps/v1".into()
        },
        kind: kind.into(),
        uid: None,
        deletion_policy: DeletionPolicy::Orphan,
    }
}

#[test]
fn rejects_unsupported_adoption_and_topology_changes() -> TestResult {
    let ir = ir()?;
    assert!(validate_middleware_transition(None, &ir).is_ok());
    let unrelated = snapshot(vec![tracked("", "configmaps", "ConfigMap", "settings")]);
    assert!(validate_middleware_transition(Some(&unrelated), &ir).is_ok());
    for existing in [
        tracked("apps", "deployments", "Deployment", "api"),
        tracked("apps", "deployments", "Deployment", "api-green"),
        tracked("", "services", "Service", "frontend"),
    ] {
        assert!(validate_middleware_transition(Some(&snapshot(vec![existing])), &ir).is_err());
    }
    let mut previous = snapshot(vec![]);
    previous.middleware_topology_digest = crate::inventory::middleware_topology_digest(&ir)?;
    assert!(validate_middleware_transition(Some(&previous), &ir).is_ok());
    let mut changed = ir;
    changed.middlewares[0].config = json!({"endpoint":"https://other.example.com"});
    changed.middlewares[0].variants.reverse();
    assert!(validate_middleware_transition(Some(&previous), &changed).is_ok());
    let mut selector_changed = changed.clone();
    selector_changed.resources[2].desired = json!({"spec":{"selector":{"app":"changed"}}});
    assert!(validate_middleware_transition(Some(&previous), &selector_changed).is_err());
    let mut selector_changed = changed.clone();
    selector_changed.resources[0].desired =
        json!({"spec":{"selector":{"matchLabels":{"app":"changed"}}}});
    assert!(validate_middleware_transition(Some(&previous), &selector_changed).is_err());
    changed.middlewares[0].services.clear();
    assert!(validate_middleware_transition(Some(&previous), &changed).is_err());
    changed.middlewares.clear();
    assert!(validate_middleware_transition(Some(&previous), &changed).is_err());
    Ok(())
}
