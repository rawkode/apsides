//! The Kubernetes RBAC that grants a program's derived capabilities.

use crate::{Capability, CompiledPlan};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// RBAC rules by namespace, where `""` holds the rules of a `ClusterRole`.
/// Capabilities on the same objects share one rule.
#[must_use]
pub fn rbac_rules(capabilities: &[Capability]) -> BTreeMap<&str, Vec<Value>> {
    let mut verbs: BTreeMap<(&str, &str, String, &[String]), Vec<&str>> = BTreeMap::new();
    for capability in capabilities {
        let resource = capability.subresource.as_ref().map_or_else(
            || capability.resource.clone(),
            |sub| format!("{}/{sub}", capability.resource),
        );
        verbs
            .entry((
                &capability.namespace,
                &capability.api_group,
                resource,
                &capability.names,
            ))
            .or_default()
            .push(&capability.verb);
    }
    let mut rules: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
    for ((namespace, group, resource, names), verbs) in verbs {
        let mut rule = json!({"apiGroups":[group],"resources":[resource],"verbs":verbs});
        if !names.is_empty() {
            rule["resourceNames"] = json!(names);
        }
        rules.entry(namespace).or_default().push(rule);
    }
    rules
}

/// A `Role` in each namespace and a `ClusterRole` for cluster-wide access,
/// holding everything the program's resources, inputs, reactions and handlers
/// need and nothing else.
pub(crate) fn controller_roles(plan: &CompiledPlan) -> Value {
    let name = format!("apsides-{}", plan.ir.domain.id);
    let items: Vec<_> = rbac_rules(&plan.capabilities)
        .into_iter()
        .map(|(namespace, rules)| {
            let mut metadata =
                json!({"name":name,"annotations":{"apsides.dev/ir-digest":plan.ir_digest}});
            if !namespace.is_empty() {
                metadata["namespace"] = json!(namespace);
            }
            json!({
                "apiVersion":"rbac.authorization.k8s.io/v1",
                "kind":if namespace.is_empty() { "ClusterRole" } else { "Role" },
                "metadata":metadata,"rules":rules,
            })
        })
        .collect();
    json!({"apiVersion":"v1","kind":"List","items":items})
}
