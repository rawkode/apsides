use crate::{ApiResourceMapping, ApiResourceScope, Error, Resource, Result};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedApiResource {
    pub api_group: String,
    pub version: String,
    pub kind: String,
    pub plural: String,
    pub scope: ApiResourceScope,
}

fn dns_label(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn dns_subdomain(value: &str) -> bool {
    value.len() <= 253 && value.split('.').all(|part| dns_label(part, 63))
}

fn kind(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && value.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn digest(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|hash| {
        hash.len() == 64
            && hash
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

/// A Kubernetes type whose REST identity is fixed by Kubernetes itself.
pub(crate) struct KnownApi {
    pub(crate) api_version: &'static str,
    pub(crate) kind: &'static str,
    pub(crate) plural: &'static str,
    pub(crate) scope: ApiResourceScope,
}

const fn known(
    api_version: &'static str,
    kind: &'static str,
    plural: &'static str,
    scope: ApiResourceScope,
) -> KnownApi {
    KnownApi {
        api_version,
        kind,
        plural,
        scope,
    }
}

use ApiResourceScope::{Cluster, Namespaced};

/// The types whose effects Apsides classifies. Any other type is accepted
/// through its declared mapping and reported as opaque.
pub(crate) const KNOWN_APIS: &[KnownApi] = &[
    known("v1", "ConfigMap", "configmaps", Namespaced),
    known("v1", "Namespace", "namespaces", Cluster),
    known(
        "v1",
        "PersistentVolumeClaim",
        "persistentvolumeclaims",
        Namespaced,
    ),
    known("v1", "Pod", "pods", Namespaced),
    known("v1", "PodTemplate", "podtemplates", Namespaced),
    known(
        "v1",
        "ReplicationController",
        "replicationcontrollers",
        Namespaced,
    ),
    known("v1", "Secret", "secrets", Namespaced),
    known("v1", "Service", "services", Namespaced),
    known("v1", "ServiceAccount", "serviceaccounts", Namespaced),
    known("apps/v1", "DaemonSet", "daemonsets", Namespaced),
    known("apps/v1", "Deployment", "deployments", Namespaced),
    known("apps/v1", "ReplicaSet", "replicasets", Namespaced),
    known("apps/v1", "StatefulSet", "statefulsets", Namespaced),
    known("batch/v1", "CronJob", "cronjobs", Namespaced),
    known("batch/v1", "Job", "jobs", Namespaced),
    known(
        "autoscaling/v1",
        "HorizontalPodAutoscaler",
        "horizontalpodautoscalers",
        Namespaced,
    ),
    known(
        "autoscaling/v2",
        "HorizontalPodAutoscaler",
        "horizontalpodautoscalers",
        Namespaced,
    ),
    known(
        "policy/v1",
        "PodDisruptionBudget",
        "poddisruptionbudgets",
        Namespaced,
    ),
    known("networking.k8s.io/v1", "Ingress", "ingresses", Namespaced),
    known(
        "networking.k8s.io/v1",
        "NetworkPolicy",
        "networkpolicies",
        Namespaced,
    ),
    known(
        "rbac.authorization.k8s.io/v1",
        "ClusterRole",
        "clusterroles",
        Cluster,
    ),
    known(
        "rbac.authorization.k8s.io/v1",
        "ClusterRoleBinding",
        "clusterrolebindings",
        Cluster,
    ),
    known("rbac.authorization.k8s.io/v1", "Role", "roles", Namespaced),
    known(
        "rbac.authorization.k8s.io/v1",
        "RoleBinding",
        "rolebindings",
        Namespaced,
    ),
    known(
        "apiextensions.k8s.io/v1",
        "CustomResourceDefinition",
        "customresourcedefinitions",
        Cluster,
    ),
    known(
        "apiregistration.k8s.io/v1",
        "APIService",
        "apiservices",
        Cluster,
    ),
    known(
        "admissionregistration.k8s.io/v1",
        "MutatingWebhookConfiguration",
        "mutatingwebhookconfigurations",
        Cluster,
    ),
    known(
        "admissionregistration.k8s.io/v1",
        "ValidatingWebhookConfiguration",
        "validatingwebhookconfigurations",
        Cluster,
    ),
    known(
        "admissionregistration.k8s.io/v1",
        "ValidatingAdmissionPolicy",
        "validatingadmissionpolicies",
        Cluster,
    ),
    known(
        "admissionregistration.k8s.io/v1",
        "ValidatingAdmissionPolicyBinding",
        "validatingadmissionpolicybindings",
        Cluster,
    ),
];

fn group_of(api_version: &str) -> &str {
    api_version.split_once('/').map_or("", |(group, _)| group)
}

/// The fixed `(apiVersion, group, plural)` of a kind that needs no declared
/// mapping.
#[must_use]
pub fn builtin_api(kind: &str) -> Option<(&'static str, &'static str, &'static str)> {
    match kind {
        "ConfigMap" => Some(("v1", "", "configmaps")),
        "Service" => Some(("v1", "", "services")),
        "PersistentVolumeClaim" => Some(("v1", "", "persistentvolumeclaims")),
        "Deployment" => Some(("apps/v1", "apps", "deployments")),
        _ => None,
    }
}

/// Validate a resolved Kubernetes REST identity.
///
/// A known kind or plural keeps the identity Kubernetes gives it, so a mapping
/// cannot present one type's authority under another type's name.
///
/// # Errors
/// Rejects malformed GVK/GVR pairs and alternate routing for known types.
pub fn resolve_api(
    api_version: &str,
    kind_name: &str,
    api_group: &str,
    plural: &str,
    scope: ApiResourceScope,
) -> Result<ResolvedApiResource> {
    let (derived_group, version) = api_version
        .split_once('/')
        .map_or(("", api_version), |(group, version)| (group, version));
    // Several served versions can share a REST identity. Once either its
    // kind or its plural is reserved, require a complete known mapping.
    let reserved = KNOWN_APIS.iter().any(|api| {
        group_of(api.api_version) == derived_group
            && (api.kind == kind_name || api.plural == plural)
    });
    let known_matches = !reserved
        || KNOWN_APIS.iter().any(|api| {
            api.api_version == api_version
                && api.kind == kind_name
                && api.plural == plural
                && api.scope == scope
        });
    if api_version.matches('/').count() > 1
        || derived_group != api_group
        || !(derived_group.is_empty() && !api_version.contains('/') || dns_subdomain(derived_group))
        || !dns_label(version, 63)
        || !kind(kind_name)
        || !dns_label(plural, 63)
    {
        return Err(Error::Invalid(
            "invalid Kubernetes API resource mapping".into(),
        ));
    }
    if !known_matches {
        return Err(Error::Invalid(format!(
            "unsupported Kubernetes API resource mapping for {api_version}/{kind_name} ({plural})"
        )));
    }
    Ok(ResolvedApiResource {
        api_group: api_group.into(),
        version: version.into(),
        kind: kind_name.into(),
        plural: plural.into(),
        scope,
    })
}

/// Resolve the canonical REST identity for one managed resource.
///
/// # Errors
/// Rejects a missing or malformed mapping, a remapped builtin, and a namespace
/// that does not fit the declared scope.
pub fn resolve_resource_api(resource: &Resource) -> Result<ResolvedApiResource> {
    let api = match (builtin_api(&resource.kind), &resource.api_resource) {
        (Some((api_version, group, plural)), None) if resource.api_version == api_version => {
            resolve_api(
                &resource.api_version,
                &resource.kind,
                group,
                plural,
                Namespaced,
            )?
        }
        (_, None) => {
            return Err(Error::Invalid(format!(
                "{} requires an explicit REST mapping",
                resource.kind
            )));
        }
        (Some((api_version, ..)), Some(_)) if resource.api_version == api_version => {
            return Err(Error::Invalid(
                "builtin Kubernetes resources require their canonical REST mapping".into(),
            ));
        }
        (
            _,
            Some(ApiResourceMapping {
                plural,
                scope,
                schema_sha256,
            }),
        ) => {
            if !digest(schema_sha256) {
                return Err(Error::Invalid("invalid resource schema digest".into()));
            }
            resolve_api(
                &resource.api_version,
                &resource.kind,
                group_of(&resource.api_version),
                plural,
                *scope,
            )?
        }
    };
    if resource.namespace.is_empty() != (api.scope == Cluster) {
        return Err(Error::Invalid(format!(
            "{} {} must declare a namespace exactly when its type is namespaced",
            resource.kind, resource.name
        )));
    }
    Ok(api)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DeletionPolicy, Lifecycle, SourceLocation};
    use serde_json::json;

    fn resource(api_version: &str, kind: &str) -> Resource {
        Resource {
            force: false,
            id: "database".into(),
            api_version: api_version.into(),
            kind: kind.into(),
            api_resource: None,
            name: "database".into(),
            namespace: "workload".into(),
            desired: json!({}),
            lifecycle: Lifecycle {
                deletion_policy: Some(DeletionPolicy::Orphan),
            },
            source: SourceLocation {
                file: "program.tsx".into(),
                line: 1,
                column: 1,
            },
            handler_output: false,
        }
    }

    fn mapping() -> ApiResourceMapping {
        ApiResourceMapping {
            plural: "clusters".into(),
            scope: ApiResourceScope::Namespaced,
            schema_sha256: format!("sha256:{}", "a".repeat(64)),
        }
    }

    #[test]
    fn resolves_builtin_and_custom_namespaced_resources() -> Result<()> {
        assert_eq!(
            resolve_resource_api(&resource("apps/v1", "Deployment"))?,
            ResolvedApiResource {
                api_group: "apps".into(),
                version: "v1".into(),
                kind: "Deployment".into(),
                plural: "deployments".into(),
                scope: ApiResourceScope::Namespaced,
            }
        );
        assert_eq!(
            resolve_resource_api(&resource("v1", "PersistentVolumeClaim"))?.plural,
            "persistentvolumeclaims"
        );
        let mut custom = resource("postgresql.cnpg.io/v1", "Cluster");
        custom.api_resource = Some(mapping());
        assert_eq!(resolve_resource_api(&custom)?.plural, "clusters");
        assert_eq!(
            resolve_resource_api(&custom)?.api_group,
            "postgresql.cnpg.io"
        );
        Ok(())
    }

    #[test]
    fn rejects_builtin_remapping_and_malformed_custom_mappings() {
        let mut builtin = resource("v1", "ConfigMap");
        builtin.api_resource = Some(mapping());
        assert!(resolve_resource_api(&builtin).is_err());

        for (api_version, kind, plural, digest) in [
            (
                "v1",
                "Settings",
                "secrets",
                format!("sha256:{}", "a".repeat(64)),
            ),
            (
                "postgresql.cnpg.io/v1",
                "cluster",
                "clusters",
                format!("sha256:{}", "a".repeat(64)),
            ),
            (
                "postgresql.cnpg.io/v1",
                "Cluster",
                "Clusters",
                format!("sha256:{}", "a".repeat(64)),
            ),
            (
                "postgresql.cnpg.io/v1",
                "Cluster",
                "clusters",
                "sha256:wrong".into(),
            ),
        ] {
            let mut custom = resource(api_version, kind);
            custom.api_resource = Some(ApiResourceMapping {
                plural: plural.into(),
                scope: ApiResourceScope::Namespaced,
                schema_sha256: digest,
            });
            assert!(resolve_resource_api(&custom).is_err(), "{custom:?}");
        }
    }
}
