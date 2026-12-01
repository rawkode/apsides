//! The Kubernetes objects one program's controller runs as, rendered without
//! a cluster.
//!
//! Everything here is a pure function of the compiled plan and the controller
//! image reference, so `--dry-run` prints exactly what a deploy applies.

use compiler_core::{CompiledPlan, InputMode};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// The field manager every deploy applies as.
pub const FIELD_MANAGER: &str = "aps-deploy";
/// The label naming the tool that manages an object.
pub const MANAGED_BY: &str = "app.kubernetes.io/managed-by";
/// The label naming the program's domain.
pub const DOMAIN: &str = "apsides.dev/domain";
/// Where the controller reads its startup configuration.
const CONFIG_DIRECTORY: &str = "/etc/apsides";
const CONFIG_KEY: &str = "config.json";
const BINARY: &str = "/usr/local/bin/apsides-controller";
const DIAGNOSTICS_PORT: u16 = 8080;
/// The non-root user the runtime base image runs as.
const USER: u64 = 65_532;
const BYTES_PER_MI: u64 = 1024 * 1024;

/// The name shared by the controller's `ServiceAccount`, `Role`s,
/// `RoleBinding`s and `Deployment`.
#[must_use]
pub fn controller_name(plan: &CompiledPlan) -> String {
    format!("apsides-{}", plan.ir.domain.id)
}

/// The name of the `ConfigMap` holding the controller's startup config.
#[must_use]
pub fn config_name(plan: &CompiledPlan) -> String {
    format!("{}-config", controller_name(plan))
}

/// The name of the `Secret` holding the domain's rollout key.
#[must_use]
pub fn rollout_key_name(plan: &CompiledPlan) -> String {
    format!("apsides-rollout-key-{}", plan.ir.domain.id)
}

/// Whether the controller needs a rollout key: only an observed sensitive
/// input is hashed with it.
#[must_use]
pub fn needs_rollout_key(plan: &CompiledPlan) -> bool {
    plan.ir
        .inputs
        .iter()
        .any(|input| input.mode == InputMode::Observed && input.sensitive)
}

/// The labels every deployed object carries.
#[must_use]
pub fn labels(plan: &CompiledPlan) -> Value {
    json!({MANAGED_BY: "aps", DOMAIN: plan.ir.domain.id})
}

/// The label selector matching every object [`labels`] marks.
#[must_use]
pub fn selector(plan: &CompiledPlan) -> String {
    format!("{MANAGED_BY}=aps,{DOMAIN}={}", plan.ir.domain.id)
}

/// The controller's production startup configuration.
#[must_use]
pub fn startup_config(plan: &CompiledPlan) -> Value {
    json!({
        "mode": "production",
        "irDigest": plan.ir_digest,
        "pollIntervalMillis": 5_000,
        "baseBackoffMillis": 500,
        "maxBackoffMillis": 30_000,
        "minMutationIntervalMillis": 100,
        "diagnosticsBind": format!("0.0.0.0:{DIAGNOSTICS_PORT}"),
    })
}

/// Every namespace the controller works in: its control namespace and each
/// namespace a resource, input or capability names.
#[must_use]
pub fn namespaces(plan: &CompiledPlan) -> BTreeSet<String> {
    let ir = &plan.ir;
    std::iter::once(&ir.domain.control_namespace)
        .chain(std::iter::once(&ir.domain.namespace))
        .chain(ir.resources.iter().map(|resource| &resource.namespace))
        .chain(ir.inputs.iter().map(|input| &input.namespace))
        .chain(plan.capabilities.iter().map(|grant| &grant.namespace))
        .cloned()
        .collect()
}

/// RBAC rules per namespace: one rule per plan capability, plus `get` on the
/// rollout key in the control namespace when the controller needs it.
#[must_use]
pub fn rules(plan: &CompiledPlan) -> BTreeMap<String, Vec<Value>> {
    let mut rules: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for capability in &plan.capabilities {
        let resource = capability.subresource.as_ref().map_or_else(
            || capability.resource.clone(),
            |sub| format!("{}/{sub}", capability.resource),
        );
        let mut rule = json!({"apiGroups": [capability.api_group], "resources": [resource],
            "verbs": [capability.verb]});
        if !capability.names.is_empty() {
            rule["resourceNames"] = json!(capability.names);
        }
        rules
            .entry(capability.namespace.clone())
            .or_default()
            .push(rule);
    }
    if needs_rollout_key(plan) {
        rules
            .entry(plan.ir.domain.control_namespace.clone())
            .or_default()
            .push(
                json!({"apiGroups": [""], "resources": ["secrets"], "verbs": ["get"],
                "resourceNames": [rollout_key_name(plan)]}),
            );
    }
    rules
}

/// The controller pod's memory limit as a whole `"<N>Mi"` quantity, from the
/// largest handler heap the plan declares.
#[must_use]
pub fn memory_limit(plan: &CompiledPlan) -> String {
    let heap = plan
        .ir
        .handlers
        .iter()
        .map(|handler| handler.max_heap_bytes)
        .max()
        .unwrap_or(0);
    let bytes = compiler_core::controller_memory_limit_bytes(heap);
    format!("{}Mi", bytes.div_ceil(BYTES_PER_MI))
}

fn metadata(plan: &CompiledPlan, name: &str, namespace: Option<&str>) -> Value {
    let mut metadata = json!({"name": name, "labels": labels(plan)});
    if let Some(namespace) = namespace {
        metadata["namespace"] = json!(namespace);
    }
    metadata
}

/// Every object a deploy applies, in apply order, except the rollout key
/// [`rollout_key_secret`] renders.
///
/// # Errors
/// Fails when the startup config cannot be serialised.
pub fn objects(plan: &CompiledPlan, image: &str) -> crate::Result<Vec<Value>> {
    let name = controller_name(plan);
    let control = plan.ir.domain.control_namespace.as_str();
    let mut objects: Vec<Value> = namespaces(plan)
        .iter()
        .map(|namespace| {
            json!({"apiVersion": "v1", "kind": "Namespace",
                "metadata": metadata(plan, namespace, None)})
        })
        .collect();
    objects.push(json!({"apiVersion": "v1", "kind": "ServiceAccount",
        "metadata": metadata(plan, &name, Some(control)),
        "automountServiceAccountToken": true}));
    for (namespace, rules) in rules(plan) {
        objects.push(
            json!({"apiVersion": "rbac.authorization.k8s.io/v1", "kind": "Role",
            "metadata": metadata(plan, &name, Some(&namespace)), "rules": rules}),
        );
        objects.push(
            json!({"apiVersion": "rbac.authorization.k8s.io/v1", "kind": "RoleBinding",
            "metadata": metadata(plan, &name, Some(&namespace)),
            "roleRef": {"apiGroup": "rbac.authorization.k8s.io", "kind": "Role", "name": name},
            "subjects": [{"kind": "ServiceAccount", "name": name, "namespace": control}]}),
        );
    }
    let config = serde_json::to_string(&startup_config(plan))?;
    let config_digest = compiler_core::digest(&startup_config(plan))?;
    objects.push(json!({"apiVersion": "v1", "kind": "ConfigMap",
        "metadata": metadata(plan, &config_name(plan), Some(control)),
        "data": {CONFIG_KEY: config}}));
    objects.push(deployment(plan, image, &config_digest));
    Ok(objects)
}

fn deployment(plan: &CompiledPlan, image: &str, config_digest: &str) -> Value {
    let name = controller_name(plan);
    let selector = json!({DOMAIN: plan.ir.domain.id, "app.kubernetes.io/component": "controller"});
    let mut pod_labels = labels(plan);
    pod_labels["app.kubernetes.io/component"] = json!("controller");
    json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": metadata(plan, &name, Some(&plan.ir.domain.control_namespace)),
        "spec": {
            "replicas": 1,
            "selector": {"matchLabels": selector},
            "strategy": {"type": "Recreate"},
            "template": {
                "metadata": {
                    "labels": pod_labels,
                    // A changed config restarts the controller, which reads
                    // it only at startup.
                    "annotations": {"apsides.dev/config-digest": config_digest},
                },
                "spec": {
                    "serviceAccountName": name,
                    "automountServiceAccountToken": true,
                    "securityContext": {
                        "runAsNonRoot": true,
                        "runAsUser": USER,
                        "runAsGroup": USER,
                        "seccompProfile": {"type": "RuntimeDefault"},
                    },
                    "containers": [{
                        "name": "controller",
                        "image": image,
                        "imagePullPolicy": "IfNotPresent",
                        "command": [BINARY],
                        "env": [{"name": "APSIDES_RUNTIME_CONFIG_PATH",
                            "value": format!("{CONFIG_DIRECTORY}/{CONFIG_KEY}")}],
                        "securityContext": {
                            "allowPrivilegeEscalation": false,
                            "readOnlyRootFilesystem": true,
                            "capabilities": {"drop": ["ALL"]},
                        },
                        "volumeMounts": [{"name": "config", "mountPath": CONFIG_DIRECTORY,
                            "readOnly": true}],
                        "ports": [{"containerPort": DIAGNOSTICS_PORT, "name": "diagnostics"}],
                        "resources": {
                            "requests": {"cpu": "10m", "memory": "32Mi"},
                            "limits": {"cpu": "1", "memory": memory_limit(plan)},
                        },
                        "livenessProbe": {"httpGet": {"path": "/livez", "port": "diagnostics"}},
                        "readinessProbe": {"httpGet": {"path": "/readyz", "port": "diagnostics"}},
                    }],
                    "volumes": [{"name": "config", "configMap": {"name": config_name(plan)}}],
                },
            },
        },
    })
}

/// The rollout key `Secret`, holding `key`, when the controller needs one.
#[must_use]
pub fn rollout_key_secret(plan: &CompiledPlan, key: &[u8; 32]) -> Option<Value> {
    use base64::Engine as _;
    needs_rollout_key(plan).then(|| {
        let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
        json!({"apiVersion": "v1", "kind": "Secret",
            "metadata": metadata(plan, &rollout_key_name(plan),
                Some(&plan.ir.domain.control_namespace)),
            "type": "Opaque",
            "data": {"keyId": encode(plan.ir.domain.id.as_bytes()), "key": encode(key)}})
    })
}

/// A `v1` `List` of `objects`, as `--dry-run` prints them.
#[must_use]
pub fn list(objects: &[Value]) -> Value {
    json!({"apiVersion": "v1", "kind": "List", "items": objects})
}

#[cfg(test)]
mod tests {
    use super::*;
    use compiler_core::parse_and_validate;

    type TestResult = std::result::Result<(), Box<dyn std::error::Error + Send + Sync>>;

    const IMAGE: &str = "localhost/apsides/example@sha256:1111111111111111111111111111111111111111111111111111111111111111";

    /// A plan with a managed `ConfigMap` in the workload namespace and the
    /// given inputs.
    fn plan(inputs: &Value) -> std::result::Result<CompiledPlan, compiler_core::Error> {
        let ir = json!({
            "schemaVersion":"apsides.dev/ir/v2","testOnly":false,
            "domain":{"id":"example","namespace":"workload","controlNamespace":"apsides-system","clusterBinding":"test-cluster","policyRef":"platform/example","enforcement":"api-bound","minKubernetesVersion":"1.34","budgets":{"maxResources":64,"maxInputs":64,"maxReactions":64,"maxObjectBytes":262_144,"maxQueueDepth":128,"maxConcurrentRequests":4}},
            "resources":[{"id":"config","apiVersion":"v1","kind":"ConfigMap","name":"config","namespace":"workload","desired":{"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"config","namespace":"workload"},"data":{"hello":"world"}},"lifecycle":{"deletionPolicy":"orphan"},"source":{"file":"program.tsx","line":1,"column":1}}],
            "inputs":inputs,"reactions":[],
            "handlers":[],"outputs":[],"provenance":{"compiler":"apsides/0.1","inputs":[{"path":"program.tsx","sha256":"0000000000000000000000000000000000000000000000000000000000000000"}]}
        });
        parse_and_validate(&ir.to_string())
    }

    fn secret_input() -> Value {
        json!([{"id":"credentials","apiVersion":"v1","kind":"Secret","name":"credentials","namespace":"workload","mode":"observed","projection":["data"],"sensitive":true,"missing":"block-dependent-mutations","source":{"file":"program.tsx","line":2,"column":1}}])
    }

    fn find<'a>(objects: &'a [Value], kind: &str, namespace: &str) -> Option<&'a Value> {
        objects.iter().find(|object| {
            object["kind"] == kind
                && object["metadata"]["namespace"].as_str().unwrap_or_default() == namespace
        })
    }

    #[test]
    fn every_object_is_labelled_for_its_domain() -> TestResult {
        let plan = plan(&json!([]))?;
        let objects = objects(&plan, IMAGE)?;
        assert!(!objects.is_empty());
        for object in &objects {
            assert_eq!(object["metadata"]["labels"][MANAGED_BY], "aps", "{object}");
            assert_eq!(object["metadata"]["labels"][DOMAIN], "example", "{object}");
        }
        assert_eq!(
            selector(&plan),
            "app.kubernetes.io/managed-by=aps,apsides.dev/domain=example"
        );
        Ok(())
    }

    #[test]
    fn the_control_and_workload_namespaces_come_first() -> TestResult {
        let plan = plan(&json!([]))?;
        let objects = objects(&plan, IMAGE)?;
        let names: Vec<&str> = objects
            .iter()
            .take_while(|object| object["kind"] == "Namespace")
            .filter_map(|object| object["metadata"]["name"].as_str())
            .collect();
        assert_eq!(names, ["apsides-system", "workload"]);
        Ok(())
    }

    #[test]
    fn roles_grant_exactly_the_plan_capabilities() -> TestResult {
        let plan = plan(&json!([]))?;
        let objects = objects(&plan, IMAGE)?;
        let workload_role = find(&objects, "Role", "workload").ok_or("no workload Role")?;
        let expected: Vec<Value> = plan
            .capabilities
            .iter()
            .filter(|grant| grant.namespace == "workload")
            .map(|grant| {
                let mut rule = json!({"apiGroups": [grant.api_group],
                    "resources": [grant.resource], "verbs": [grant.verb]});
                if !grant.names.is_empty() {
                    rule["resourceNames"] = json!(grant.names);
                }
                rule
            })
            .collect();
        assert!(!expected.is_empty());
        assert_eq!(workload_role["rules"], json!(expected));
        let binding = find(&objects, "RoleBinding", "workload").ok_or("no RoleBinding")?;
        assert_eq!(binding["roleRef"]["name"], "apsides-example");
        assert_eq!(
            binding["subjects"],
            json!([{"kind": "ServiceAccount", "name": "apsides-example",
                "namespace": "apsides-system"}])
        );
        let control_grants = plan
            .capabilities
            .iter()
            .filter(|grant| grant.namespace == "apsides-system")
            .count();
        let control_rules = find(&objects, "Role", "apsides-system")
            .and_then(|role| role["rules"].as_array())
            .map_or(0, Vec::len);
        assert_eq!(control_rules, control_grants);
        assert!(rollout_key_secret(&plan, &[0; 32]).is_none());
        Ok(())
    }

    #[test]
    fn an_observed_sensitive_input_adds_the_rollout_key() -> TestResult {
        let plan = plan(&secret_input())?;
        assert!(needs_rollout_key(&plan));
        let objects = objects(&plan, IMAGE)?;
        let role = find(&objects, "Role", "apsides-system").ok_or("no control Role")?;
        let rules = role["rules"].as_array().ok_or("no rules")?;
        assert_eq!(
            rules.last(),
            Some(
                &json!({"apiGroups": [""], "resources": ["secrets"], "verbs": ["get"],
                "resourceNames": ["apsides-rollout-key-example"]})
            )
        );
        let secret = rollout_key_secret(&plan, &[7; 32]).ok_or("no Secret")?;
        assert_eq!(secret["metadata"]["name"], "apsides-rollout-key-example");
        assert_eq!(secret["metadata"]["namespace"], "apsides-system");
        let data = secret["data"].as_object().ok_or("no data")?;
        assert_eq!(data.len(), 2);
        assert_eq!(data["keyId"], "ZXhhbXBsZQ==");
        assert_eq!(data["key"], "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=");
        Ok(())
    }

    #[test]
    fn the_deployment_runs_the_image_hardened_with_its_config() -> TestResult {
        let plan = plan(&json!([]))?;
        let objects = objects(&plan, IMAGE)?;
        let deployment = find(&objects, "Deployment", "apsides-system").ok_or("no Deployment")?;
        let spec = &deployment["spec"];
        assert_eq!(spec["replicas"], 1);
        assert_eq!(spec["strategy"]["type"], "Recreate");
        let pod = &spec["template"]["spec"];
        assert_eq!(pod["serviceAccountName"], "apsides-example");
        assert_eq!(pod["securityContext"]["runAsUser"], 65_532);
        assert_eq!(pod["securityContext"]["runAsNonRoot"], true);
        assert_eq!(
            pod["securityContext"]["seccompProfile"]["type"],
            "RuntimeDefault"
        );
        let container = &pod["containers"][0];
        assert_eq!(container["image"], IMAGE);
        assert_eq!(container["command"], json!([BINARY]));
        assert_eq!(
            container["env"],
            json!([{"name": "APSIDES_RUNTIME_CONFIG_PATH", "value": "/etc/apsides/config.json"}])
        );
        assert_eq!(container["securityContext"]["readOnlyRootFilesystem"], true);
        assert_eq!(
            container["securityContext"]["allowPrivilegeEscalation"],
            false
        );
        assert_eq!(
            container["securityContext"]["capabilities"]["drop"],
            json!(["ALL"])
        );
        assert_eq!(container["livenessProbe"]["httpGet"]["path"], "/livez");
        assert_eq!(container["readinessProbe"]["httpGet"]["path"], "/readyz");
        assert_eq!(container["ports"][0]["containerPort"], 8080);
        let limit = compiler_core::controller_memory_limit_bytes(0).div_ceil(BYTES_PER_MI);
        assert_eq!(
            container["resources"]["limits"]["memory"],
            format!("{limit}Mi")
        );
        assert_eq!(
            pod["volumes"][0]["configMap"]["name"],
            "apsides-example-config"
        );
        let selector = &spec["selector"]["matchLabels"];
        for (key, value) in selector.as_object().ok_or("no selector")? {
            assert_eq!(&spec["template"]["metadata"]["labels"][key], value);
        }
        Ok(())
    }

    #[test]
    fn the_config_map_holds_the_production_startup_config() -> TestResult {
        let plan = plan(&json!([]))?;
        let objects = objects(&plan, IMAGE)?;
        let config = objects
            .iter()
            .find(|object| object["kind"] == "ConfigMap")
            .ok_or("no ConfigMap")?;
        assert_eq!(config["metadata"]["name"], "apsides-example-config");
        let document: Value =
            serde_json::from_str(config["data"]["config.json"].as_str().ok_or("no config")?)?;
        assert_eq!(
            document,
            json!({"mode": "production", "irDigest": plan.ir_digest,
                "pollIntervalMillis": 5_000, "baseBackoffMillis": 500,
                "maxBackoffMillis": 30_000, "minMutationIntervalMillis": 100,
                "diagnosticsBind": "0.0.0.0:8080"})
        );
        let deployment = objects
            .iter()
            .find(|object| object["kind"] == "Deployment")
            .ok_or("no Deployment")?;
        assert_eq!(
            deployment["spec"]["template"]["metadata"]["annotations"]["apsides.dev/config-digest"],
            compiler_core::digest(&document)?
        );
        Ok(())
    }

    /// Every rendered object names its kind and itself, and every namespaced
    /// object its namespace, so the API server accepts it as an apply target.
    #[test]
    fn rendered_objects_are_complete() -> TestResult {
        for plan in [plan(&json!([]))?, plan(&secret_input())?] {
            for object in objects(&plan, IMAGE)? {
                assert!(object["apiVersion"].is_string(), "{object}");
                assert!(object["kind"].is_string(), "{object}");
                assert!(object["metadata"]["name"].is_string(), "{object}");
                if object["kind"] != "Namespace" {
                    assert!(object["metadata"]["namespace"].is_string(), "{object}");
                }
            }
        }
        Ok(())
    }

    /// Renders the plan `aps compile` produces for `examples/web-application`.
    /// The source compile runs under Deno with the repository's installed
    /// modules, as every `aps compile` does (`cuenv task install`).
    #[test]
    fn the_web_application_example_renders() -> TestResult {
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/web-application/program.tsx");
        let directory = tempfile::tempdir()?;
        let output = directory.path().join("compiled");
        let stage = crate::commands::compile::stage_source(&source, &output)?;
        let plan = crate::source::plan(&stage, crate::cli::Mode::Production)?;
        let objects = objects(&plan, IMAGE)?;
        let name = controller_name(&plan);
        let control = plan.ir.domain.control_namespace.as_str();
        assert!(find(&objects, "Deployment", control).is_some());
        assert!(find(&objects, "ServiceAccount", control).is_some());
        for namespace in rules(&plan).keys() {
            let role = find(&objects, "Role", namespace).ok_or("missing Role")?;
            assert_eq!(role["metadata"]["name"], name.as_str());
            assert!(find(&objects, "RoleBinding", namespace).is_some());
        }
        let rules: usize = rules(&plan).values().map(Vec::len).sum();
        let extra = usize::from(needs_rollout_key(&plan));
        assert_eq!(rules, plan.capabilities.len() + extra);
        Ok(())
    }
}
