//! The authority a controller must hold to manage roles.
//!
//! Kubernetes lets a client write a role, or bind one, only while it already
//! holds every rule in it. Holding those rules keeps the API server's own check
//! in force: the controller cannot widen a role past what was reviewed. The
//! `escalate` and `bind` verbs switch that check off, so they are derived only
//! where the rules cannot be held or known, and are reported.
use crate::{Capability, Error, Ir, Resource, Result, effects::object};
use k8s_openapi::api::rbac::v1::{PolicyRule, RoleRef};
use serde_json::Value;
use std::collections::BTreeSet;

const RBAC: &str = "rbac.authorization.k8s.io";
const RBAC_V1: &str = "rbac.authorization.k8s.io/v1";

fn field<T: serde::de::DeserializeOwned>(resource: &Resource, name: &str) -> Result<Option<T>> {
    resource
        .desired
        .get(name)
        .map(|value| serde_json::from_value(value.clone()))
        .transpose()
        .map_err(|_| Error::Invalid(format!("{} has invalid {name}", object(resource))))
}

fn is_role(resource: &Resource) -> bool {
    resource.api_version == RBAC_V1 && matches!(resource.kind.as_str(), "ClusterRole" | "Role")
}

fn is_binding(resource: &Resource) -> bool {
    resource.api_version == RBAC_V1
        && matches!(resource.kind.as_str(), "ClusterRoleBinding" | "RoleBinding")
}

/// Rules over paths outside the resource API, and rules collected from other
/// roles, have no equivalent the controller could hold by itself.
fn can_hold(resource: &Resource, rules: &[PolicyRule]) -> bool {
    resource
        .desired
        .get("aggregationRule")
        .is_none_or(Value::is_null)
        && rules.iter().all(|rule| {
            rule.non_resource_urls
                .as_deref()
                .unwrap_or_default()
                .is_empty()
        })
}

fn held(namespace: &str, rule: &PolicyRule, held: &mut BTreeSet<Capability>) {
    let mut names = rule.resource_names.clone().unwrap_or_default();
    names.sort();
    names.dedup();
    for api_group in rule.api_groups.iter().flatten() {
        for resource in rule.resources.iter().flatten() {
            let (resource, subresource) = resource
                .split_once('/')
                .map_or((resource.as_str(), None), |(resource, sub)| {
                    (resource, Some(sub.to_owned()))
                });
            for verb in &rule.verbs {
                held.insert(Capability {
                    namespace: namespace.into(),
                    api_group: api_group.clone(),
                    resource: resource.into(),
                    subresource: subresource.clone(),
                    verb: verb.clone(),
                    names: names.clone(),
                });
            }
        }
    }
}

fn unchecked(verb: &str, namespace: &str, kind: &str, name: &str) -> Capability {
    Capability {
        namespace: namespace.into(),
        api_group: RBAC.into(),
        resource: if kind == "ClusterRole" {
            "clusterroles".into()
        } else {
            "roles".into()
        },
        subresource: None,
        verb: verb.into(),
        names: vec![name.into()],
    }
}

/// Derive what the controller must hold to write every declared role and
/// binding, and report each place where Kubernetes' own check is switched off.
///
/// # Errors
/// Rejects a role or binding whose rules or reference cannot be read.
pub(crate) fn derive(ir: &Ir, risks: &mut BTreeSet<String>) -> Result<BTreeSet<Capability>> {
    let mut capabilities = BTreeSet::new();
    let mut holdable = BTreeSet::new();
    for role in ir.resources.iter().filter(|resource| is_role(resource)) {
        let rules = field::<Vec<PolicyRule>>(role, "rules")?.unwrap_or_default();
        if can_hold(role, &rules) {
            holdable.insert((
                role.kind.as_str(),
                role.namespace.as_str(),
                role.name.as_str(),
            ));
            for rule in &rules {
                held(&role.namespace, rule, &mut capabilities);
            }
        } else {
            capabilities.insert(unchecked(
                "escalate",
                &role.namespace,
                &role.kind,
                &role.name,
            ));
            risks.insert(format!("role-escalation:{}", object(role)));
        }
    }
    for binding in ir.resources.iter().filter(|resource| is_binding(resource)) {
        let role = field::<RoleRef>(binding, "roleRef")?
            .filter(|role| role.api_group.as_deref().is_none_or(|group| group == RBAC))
            .ok_or_else(|| Error::Invalid(format!("{} requires a roleRef", object(binding))))?;
        let namespace = if role.kind == "ClusterRole" {
            ""
        } else {
            binding.namespace.as_str()
        };
        if !holdable.contains(&(role.kind.as_str(), namespace, role.name.as_str())) {
            capabilities.insert(unchecked(
                "bind",
                &binding.namespace,
                &role.kind,
                &role.name,
            ));
            risks.insert(format!("role-escalation:{}", object(binding)));
        }
    }
    Ok(capabilities)
}
