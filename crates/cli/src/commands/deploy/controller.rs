//! The objects that make up a program's controller: an identity, the access its
//! program needs, and a Deployment.

use compiler_core::{CompiledPlan, field_manager, program_labels, rbac_rules};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

/// Marks the controller's own objects, which are not part of the program.
pub const COMPONENT_LABEL: &str = "apsides.dev/component";
pub const COMPONENT: &str = "controller";
/// The build a Deployment runs, and the name of that build's access.
pub const BUILD_ANNOTATION: &str = "apsides.dev/build";

const RBAC: &str = "rbac.authorization.k8s.io";
const BYTES_PER_MI: u64 = 1024 * 1024;

pub struct Controller {
    name: String,
    deployment: Value,
    access: Vec<Value>,
    namespaces: Vec<String>,
}

impl Controller {
    pub fn new(plan: &CompiledPlan, image: &str, pull_secrets: &[String]) -> Self {
        let name = build_name(plan, image);
        let capabilities = plan.stateless_capabilities();
        let rules = rbac_rules(&capabilities);
        let mut namespaces = vec![plan.ir.domain.control_namespace.clone()];
        namespaces.extend(
            rules
                .keys()
                .filter(|namespace| {
                    !namespace.is_empty() && **namespace != plan.ir.domain.control_namespace
                })
                .map(|namespace| (*namespace).to_owned()),
        );
        let access = access(plan, &name, rules);
        Self {
            deployment: deployment(plan, &name, image, pull_secrets),
            access,
            namespaces,
            name,
        }
    }

    /// The name of this build's access. Another graph or image has another name,
    /// so the previous controller keeps its own access until it has stopped.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub const fn deployment(&self) -> &Value {
        &self.deployment
    }

    /// Everything the Deployment needs, in the order to apply it.
    pub fn access(&self) -> &[Value] {
        &self.access
    }

    /// The namespaces the controller works in, its own first.
    pub fn namespaces(&self) -> &[String] {
        &self.namespaces
    }
}

pub fn deployment_name(plan: &CompiledPlan) -> String {
    field_manager(&plan.ir.domain.id)
}

fn build_name(plan: &CompiledPlan, image: &str) -> String {
    let build = format!("{:x}", Sha256::digest([&plan.ir_digest, image].join("\n")));
    format!("{}-{}", deployment_name(plan), &build[..12])
}

fn labels(plan: &CompiledPlan) -> Value {
    let mut labels = json!({ COMPONENT_LABEL: COMPONENT });
    for (key, value) in program_labels(&plan.ir.domain) {
        labels[key] = json!(value);
    }
    labels
}

fn access(
    plan: &CompiledPlan,
    name: &str,
    rules: std::collections::BTreeMap<&str, Vec<Value>>,
) -> Vec<Value> {
    let control = &plan.ir.domain.control_namespace;
    let mut objects = vec![json!({
        "apiVersion": "v1", "kind": "ServiceAccount",
        "metadata": {"name": name, "namespace": control, "labels": labels(plan)},
        "automountServiceAccountToken": false,
    })];
    for (namespace, rules) in rules {
        let (role, binding) = if namespace.is_empty() {
            ("ClusterRole", "ClusterRoleBinding")
        } else {
            ("Role", "RoleBinding")
        };
        let mut metadata = json!({"name": name, "labels": labels(plan)});
        if !namespace.is_empty() {
            metadata["namespace"] = json!(namespace);
        }
        let api_version = format!("{RBAC}/v1");
        objects.push(json!({
            "apiVersion": api_version, "kind": role, "metadata": metadata, "rules": rules,
        }));
        objects.push(json!({
            "apiVersion": api_version, "kind": binding, "metadata": metadata,
            "roleRef": {"apiGroup": RBAC, "kind": role, "name": name},
            "subjects": [{"kind": "ServiceAccount", "name": name, "namespace": control}],
        }));
    }
    objects
}

fn deployment(plan: &CompiledPlan, name: &str, image: &str, pull_secrets: &[String]) -> Value {
    let heap = plan
        .ir
        .handlers
        .iter()
        .map(|handler| handler.max_heap_bytes);
    let memory = compiler_core::controller_memory_limit_bytes(heap.max().unwrap_or(0));
    let mut deployment = json!({
        "apiVersion": "apps/v1", "kind": "Deployment",
        "metadata": {
            "name": deployment_name(plan),
            "namespace": plan.ir.domain.control_namespace,
            "labels": labels(plan),
            "annotations": {BUILD_ANNOTATION: name},
        },
        "spec": {
            "replicas": 1,
            // Two controllers with different programs must not run at once.
            "strategy": {"type": "Recreate"},
            "selector": {"matchLabels": labels(plan)},
            "template": {
                "metadata": {
                    "labels": labels(plan),
                    "annotations": {BUILD_ANNOTATION: name},
                },
                "spec": {
                    "serviceAccountName": name,
                    "automountServiceAccountToken": true,
                    "securityContext": {
                        "runAsNonRoot": true,
                        "runAsUser": 65532,
                        "seccompProfile": {"type": "RuntimeDefault"},
                    },
                    "containers": [{
                        "name": "controller",
                        "image": image,
                        "imagePullPolicy": "IfNotPresent",
                        "env": [{"name": "APSIDES_IR_DIGEST", "value": plan.ir_digest}],
                        "securityContext": {
                            "allowPrivilegeEscalation": false,
                            "readOnlyRootFilesystem": true,
                            "capabilities": {"drop": ["ALL"]},
                        },
                        "ports": [{"containerPort": 8080, "name": "diagnostics"}],
                        "resources": {
                            "requests": {"cpu": "10m", "memory": "32Mi"},
                            "limits": {
                                "cpu": "1",
                                "memory": format!("{}Mi", memory.div_ceil(BYTES_PER_MI)),
                            },
                        },
                        "livenessProbe": {"httpGet": {"path": "/livez", "port": "diagnostics"}},
                        "readinessProbe": {
                            "httpGet": {"path": "/readyz", "port": "diagnostics"},
                            "periodSeconds": 2,
                        },
                    }],
                },
            },
        },
    });
    if !pull_secrets.is_empty() {
        let secrets: Vec<_> = pull_secrets
            .iter()
            .map(|name| json!({"name": name}))
            .collect();
        deployment["spec"]["template"]["spec"]["imagePullSecrets"] = json!(secrets);
    }
    deployment
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Result, commands::deploy::cleanup::tests::plan};

    const IMAGE: &str = "ghcr.io/example/controller@sha256:1111";

    #[test]
    fn the_controller_can_do_what_its_program_needs_and_nothing_else() -> Result<()> {
        let controller = Controller::new(&plan()?, IMAGE, &[]);
        assert_eq!(controller.namespaces(), ["control", "workload"]);
        let kinds: Vec<_> = controller
            .access()
            .iter()
            .map(|object| object["kind"].as_str().unwrap_or_default())
            .collect();
        assert_eq!(
            kinds,
            [
                "ServiceAccount",
                "ClusterRole",
                "ClusterRoleBinding",
                "Role",
                "RoleBinding"
            ]
        );
        let access = serde_json::to_string(controller.access())?;
        for state in [
            "apsides-activation",
            "apsides-inventory",
            "apsides-policy",
            "delete",
        ] {
            assert!(!access.contains(state), "{state}");
        }
        Ok(())
    }

    #[test]
    fn another_image_or_program_gets_its_own_access() -> Result<()> {
        let plan = plan()?;
        let one = Controller::new(&plan, IMAGE, &[]);
        assert_eq!(one.name(), Controller::new(&plan, IMAGE, &[]).name());
        assert_ne!(
            one.name(),
            Controller::new(&plan, "other@sha256:2", &[]).name()
        );
        let mut changed = plan;
        changed.ir_digest = "sha256:other".into();
        let two = Controller::new(&changed, IMAGE, &[]);
        assert_ne!(one.name(), two.name());
        assert_eq!(
            one.deployment()["metadata"]["name"],
            two.deployment()["metadata"]["name"]
        );
        assert_eq!(
            one.deployment()["spec"]["selector"],
            two.deployment()["spec"]["selector"]
        );
        Ok(())
    }

    #[test]
    fn the_longest_program_name_still_fits_a_label() -> Result<()> {
        let mut plan = plan()?;
        plan.ir.domain.id = "a".repeat(40);
        assert!(Controller::new(&plan, IMAGE, &[]).name().len() <= 63);
        Ok(())
    }

    #[test]
    fn the_pod_reads_nothing_but_its_identity() -> Result<()> {
        let plan = plan()?;
        let controller = Controller::new(&plan, IMAGE, &["registry".into()]);
        let pod = &controller.deployment()["spec"]["template"]["spec"];
        assert!(pod.get("volumes").is_none());
        assert_eq!(pod["serviceAccountName"], controller.name());
        assert_eq!(pod["containers"][0]["env"][0]["value"], plan.ir_digest);
        assert_eq!(pod["imagePullSecrets"], json!([{"name": "registry"}]));
        Ok(())
    }
}
