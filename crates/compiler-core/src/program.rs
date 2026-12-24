//! How the objects of a program are recognized on a cluster when nothing about
//! the deployment is stored there.

use crate::{Capability, CompiledPlan, DeletionPolicy, Domain, HELD_FOR_ROLES, Resource};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

/// Names the program an object belongs to. Only the controller writes it.
pub const PROGRAM_LABEL: &str = "apsides.dev/program";
/// The namespace the program's controller runs in. Programs with the same id in
/// different namespaces are different programs.
pub const PROGRAM_NAMESPACE_LABEL: &str = "apsides.dev/program-namespace";
/// The deletion policy an author set, kept on the object because a program that
/// dropped the object no longer says anything about it.
pub const DELETION_POLICY_ANNOTATION: &str = "apsides.dev/deletion-policy";

/// Requests that only a controller with protected platform state makes.
const PROTECTED_STATE: [&str; 4] = [
    "activation-check",
    "platform-policy-check",
    "runtime-inventory",
    "rollout-key",
];

/// The field manager under which a program's controller applies its objects.
#[must_use]
pub fn field_manager(domain_id: &str) -> String {
    format!("apsides-{domain_id}")
}

/// The labels that mark an object as part of the program.
#[must_use]
pub fn program_labels(domain: &Domain) -> [(&'static str, &str); 2] {
    [
        (PROGRAM_LABEL, &domain.id),
        (PROGRAM_NAMESPACE_LABEL, &domain.control_namespace),
    ]
}

/// `desired` marked as part of the program. Pod templates stay as they are, so
/// the marks never restart a workload.
#[must_use]
pub fn mark_program_object(domain: &Domain, resource: &Resource, desired: &Value) -> Value {
    let mut marked = desired.clone();
    let mut set = |field: &str, key: &str, value: &str| {
        let values = marked["metadata"]
            .as_object_mut()
            .map(|metadata| metadata.entry(field).or_insert_with(|| Map::new().into()))
            .and_then(Value::as_object_mut);
        if let Some(values) = values {
            values.insert(key.into(), value.into());
        }
    };
    for (key, value) in program_labels(domain) {
        set("labels", key, value);
    }
    if let Some(policy) = resource.lifecycle.deletion_policy {
        let policy = match policy {
            DeletionPolicy::Orphan => "orphan",
            DeletionPolicy::Delete => "delete",
        };
        set("annotations", DELETION_POLICY_ANNOTATION, policy);
    }
    marked
}

/// Where a kind falls when a program is applied. What other objects depend on
/// comes first, and what intercepts their writes comes last. Deleting goes the
/// other way.
#[must_use]
pub fn kind_order(kind: &str) -> u8 {
    match kind {
        "Namespace" => 0,
        "CustomResourceDefinition" => 1,
        "ServiceAccount" => 2,
        "ClusterRole" | "Role" => 3,
        "ClusterRoleBinding" | "RoleBinding" => 4,
        "APIService"
        | "MutatingWebhookConfiguration"
        | "ValidatingAdmissionPolicy"
        | "ValidatingAdmissionPolicyBinding"
        | "ValidatingWebhookConfiguration" => 6,
        _ => 5,
    }
}

impl CompiledPlan {
    /// The authority of a controller that keeps no state on the cluster: what
    /// its own graph needs and nothing else.
    #[must_use]
    pub fn stateless_capabilities(&self) -> Vec<Capability> {
        let needed: BTreeSet<_> = self
            .request_plan
            .iter()
            .filter(|request| !PROTECTED_STATE.contains(&request.purpose.as_str()))
            .map(|request| request.capability.clone())
            .collect();
        needed.into_iter().collect()
    }

    /// The authority the controller's own requests need, leaving out what it
    /// holds only for the roles it manages.
    #[must_use]
    pub fn exercised_capabilities(&self) -> Vec<Capability> {
        let used: BTreeSet<_> = self
            .request_plan
            .iter()
            .filter(|request| request.purpose != HELD_FOR_ROLES)
            .map(|request| request.capability.clone())
            .collect();
        used.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Error, parse_and_validate};
    use serde_json::json;

    fn plan(lifecycle: &Value) -> Result<CompiledPlan, Error> {
        parse_and_validate(
            &json!({
                "schemaVersion": "apsides.dev/ir/v2",
                "domain": {
                    "id": "example", "namespace": "workload", "controlNamespace": "control",
                    "clusterBinding": "cluster-a", "policyRef": "platform/example",
                    "enforcement": "api-bound", "minKubernetesVersion": "1.34",
                    "budgets": {"maxResources": 8, "maxInputs": 8, "maxReactions": 8,
                        "maxObjectBytes": 262_144, "maxQueueDepth": 8, "maxConcurrentRequests": 2},
                },
                "resources": [{
                    "id": "config", "apiVersion": "v1", "kind": "ConfigMap",
                    "name": "config", "namespace": "workload", "lifecycle": lifecycle,
                    "desired": {"apiVersion": "v1", "kind": "ConfigMap", "metadata":
                        {"name": "config", "namespace": "workload", "labels": {"app": "web"}}},
                    "source": {"file": "program.ts", "line": 1, "column": 1},
                }],
                "inputs": [], "reactions": [], "handlers": [], "outputs": [],
                "provenance": {"compiler": "apsides/0.1",
                    "inputs": [{"path": "program.ts", "sha256": "0".repeat(64)}]},
            })
            .to_string(),
        )
    }

    #[test]
    fn an_object_names_its_program_and_an_explicit_deletion_policy() -> Result<(), Error> {
        for (lifecycle, policy) in [
            (json!({}), Value::Null),
            (json!({"deletionPolicy": "orphan"}), json!("orphan")),
            (json!({"deletionPolicy": "delete"}), json!("delete")),
        ] {
            let plan = plan(&lifecycle)?;
            let resource = &plan.ir.resources[0];
            let marked = mark_program_object(&plan.ir.domain, resource, &resource.desired);
            assert_eq!(
                marked["metadata"]["labels"],
                json!({"app": "web", PROGRAM_LABEL: "example", PROGRAM_NAMESPACE_LABEL: "control"})
            );
            assert_eq!(
                marked["metadata"]["annotations"][DELETION_POLICY_ANNOTATION],
                policy
            );
        }
        Ok(())
    }

    #[test]
    fn a_stateless_controller_cannot_reach_the_control_namespace() -> Result<(), Error> {
        let plan = plan(&json!({}))?;
        let capabilities = plan.stateless_capabilities();
        assert!(!capabilities.is_empty());
        assert!(
            capabilities
                .iter()
                .all(|capability| capability.namespace == "workload" && capability.verb != "delete")
        );
        assert!(plan.capabilities.len() > capabilities.len());
        Ok(())
    }
}
