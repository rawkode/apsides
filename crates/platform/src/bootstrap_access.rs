//! The access a program's deployments need, as Kubernetes roles.
//!
//! Kubernetes lets the deployer create the controller's roles only if it holds
//! every permission in them, so it holds those too, and nothing wider.
use crate::{DeploymentSubject, Result, registry_authority_name};
use compiler_core::{Capability, CompiledPlan, DeletionPolicy};
use coordination::{ReviewDeletionPolicy, ReviewMetadata};
use deploy::ResourceIdentity;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const RBAC: &str = "rbac.authorization.k8s.io";

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Rule {
    api_groups: Vec<String>,
    resources: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    resource_names: Vec<String>,
    verbs: Vec<String>,
}

pub(crate) type Rules = BTreeSet<Rule>;

fn rule(group: &str, resource: &str, verbs: &[&str], names: &[&str]) -> Rule {
    let owned = |values: &[&str]| values.iter().map(|value| (*value).to_owned()).collect();
    Rule {
        api_groups: vec![group.to_owned()],
        resources: vec![resource.to_owned()],
        resource_names: owned(names),
        verbs: owned(verbs),
    }
}

/// What the live release was granted and manages.
#[derive(Debug, Default)]
pub(crate) struct LiveRelease {
    pub(crate) capabilities: Vec<Capability>,
    /// Each managed object, and whether a later release may delete it.
    pub(crate) objects: BTreeMap<ResourceIdentity, bool>,
}

impl LiveRelease {
    pub(crate) fn new(metadata: &ReviewMetadata) -> Self {
        Self {
            capabilities: metadata
                .runtime_permissions
                .iter()
                .map(|held| Capability {
                    namespace: held.namespace.clone(),
                    api_group: held.api_group.clone(),
                    resource: held.resource.clone(),
                    subresource: held.subresource.clone(),
                    verb: held.verb.clone(),
                    names: held.names.clone(),
                })
                .collect(),
            objects: metadata
                .resources
                .iter()
                .map(|resource| {
                    let id = &resource.identity;
                    let identity = ResourceIdentity {
                        api_group: id.api_group.clone(),
                        resource: id.resource.clone(),
                        namespace: id.namespace.clone(),
                        name: id.name.clone(),
                    };
                    let policy = resource.lifecycle.deletion_policy;
                    (identity, policy == ReviewDeletionPolicy::Delete)
                })
                .collect(),
        }
    }
}

/// The deployer's rules by namespace, with cluster-wide ones under `""`. An
/// upgrade also needs what the live release was granted: it retires that
/// release's bindings, reads its objects and approves deleting some.
pub(crate) fn deployer_rules(
    plan: &CompiledPlan,
    live: Option<&LiveRelease>,
) -> Result<BTreeMap<String, Rules>> {
    let domain = &plan.ir.domain;
    let mut granted: BTreeMap<String, Rules> = BTreeMap::new();
    let capabilities = plan
        .capabilities
        .iter()
        .cloned()
        .chain(
            live.into_iter()
                .flat_map(|live| &live.capabilities)
                .cloned(),
        )
        .collect::<BTreeSet<_>>();
    for held in capabilities {
        let resource = held.subresource.as_ref().map_or_else(
            || held.resource.clone(),
            |subresource| format!("{}/{subresource}", held.resource),
        );
        // Kubernetes cannot limit creation by name.
        let names = if held.verb == "create" {
            Vec::new()
        } else {
            held.names.iter().map(String::as_str).collect()
        };
        granted
            .entry(held.namespace.clone())
            .or_default()
            .insert(rule(&held.api_group, &resource, &[&held.verb], &names));
    }
    for (identity, deletable) in managed(plan, live)? {
        let verbs: &[&str] = if deletable {
            &["get", "delete"]
        } else {
            &["get"]
        };
        granted
            .entry(identity.namespace.clone())
            .or_default()
            .insert(rule(
                &identity.api_group,
                &identity.resource,
                verbs,
                &[&identity.name],
            ));
    }
    granted.entry(domain.namespace.clone()).or_default();
    for (namespace, rules) in &mut granted {
        let (role, binding) = if namespace.is_empty() {
            ("clusterroles", "clusterrolebindings")
        } else {
            ("roles", "rolebindings")
        };
        rules.insert(rule(RBAC, role, &["get", "create"], &[]));
        rules.insert(rule(RBAC, binding, &["get", "create", "delete"], &[]));
    }
    let namespaces = granted
        .keys()
        .map(String::as_str)
        .filter(|namespace| !namespace.is_empty())
        .chain([domain.control_namespace.as_str()])
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let namespaces = namespaces.iter().map(String::as_str).collect::<Vec<_>>();
    let cluster = granted.entry(String::new()).or_default();
    cluster.insert(rule("", "namespaces", &["get"], &namespaces));
    // Which nodes run the writers is not known in advance.
    cluster.insert(rule("", "nodes", &["get"], &[]));
    granted
        .entry(domain.control_namespace.clone())
        .or_default()
        .extend(control_rules(&domain.id, &domain.namespace));
    let anchor = registry_authority_name(&domain.control_namespace, &domain.namespace)?;
    granted
        .entry(crate::REGISTRY_AUTHORITY_NAMESPACE.to_owned())
        .or_default()
        .insert(rule("", "configmaps", &["get"], &[&anchor]));
    Ok(granted)
}

/// Every object either release manages, and whether a release may delete it.
fn managed(
    plan: &CompiledPlan,
    live: Option<&LiveRelease>,
) -> Result<BTreeMap<ResourceIdentity, bool>> {
    let mut managed = BTreeMap::new();
    for resource in &plan.ir.resources {
        let deletable = resource.lifecycle.deletion_policy == DeletionPolicy::Delete;
        managed.insert(deploy::resource_identity(resource)?, deletable);
    }
    for (identity, deletable) in live.into_iter().flat_map(|live| &live.objects) {
        *managed.entry(identity.clone()).or_default() |= *deletable;
    }
    Ok(managed)
}

/// Generation objects have allocated names, so only the fixed control objects
/// can be named here.
fn control_rules(domain: &str, workload: &str) -> Rules {
    let registry = format!("apsides-registry-{workload}");
    let [activation, inventory, published] = [
        "apsides-activation",
        "apsides-inventory",
        "apsides-published-inventory",
    ]
    .map(|name| format!("{name}-{domain}"));
    Rules::from([
        rule("", "configmaps", &["get", "create"], &[]),
        rule(
            "",
            "configmaps",
            &["update"],
            &[&registry, &activation, &inventory, &published],
        ),
        rule("", "secrets", &["get", "create"], &[]),
        rule("", "serviceaccounts", &["get", "create", "delete"], &[]),
        rule("", "services", &["get", "create"], &[]),
        rule("", "pods", &["get", "list"], &[]),
        rule("", "pods/exec", &["get"], &[]),
        rule("apps", "deployments", &["get", "create", "update"], &[]),
        rule("apps", "replicasets", &["get"], &[]),
        rule(RBAC, "roles", &["get", "create"], &[]),
        rule(RBAC, "rolebindings", &["get", "create", "delete"], &[]),
    ])
}

/// What CI's own identity may do: read what it must verify, and obtain the
/// deployer's short-lived credential. Returns the rules and the subject.
pub(crate) fn subject_role(
    domain: &str,
    deployer: &str,
    subject: &DeploymentSubject,
) -> (Rules, Value) {
    let trust = format!("apsides-trust-{domain}");
    let identity = format!("apsides-deploy-identity-{domain}");
    let rules = Rules::from([
        rule("", "configmaps", &["get"], &[&trust, &identity]),
        rule("", "serviceaccounts", &["get"], &[deployer]),
        rule("", "serviceaccounts/token", &["create"], &[deployer]),
        rule("", "secrets", &["get"], &[deployer]),
    ]);
    let (kind, name) = match subject {
        DeploymentSubject::User(name) => ("User", name),
        DeploymentSubject::Group(name) => ("Group", name),
    };
    (rules, json!({"apiGroup": RBAC, "kind": kind, "name": name}))
}
