//! Structural checks for managed objects.
//!
//! Known types must match the pinned upstream generated types, so a misspelled
//! field cannot disappear. Every other type is checked by the live API server's
//! strict dry run. What an object may do is classified in [`crate::effects`],
//! never refused here field by field.
use crate::{
    ApiResourceScope, Error, REVISION_ANNOTATION, Resource, Result, effects::pod_spec,
    resolve_resource_api,
};
use k8s_openapi::api::{
    admissionregistration::v1::{
        MutatingWebhookConfiguration, ValidatingAdmissionPolicy, ValidatingAdmissionPolicyBinding,
        ValidatingWebhookConfiguration,
    },
    apps::v1::{DaemonSet, Deployment, ReplicaSet, StatefulSet},
    autoscaling,
    batch::v1::{CronJob, Job},
    core::v1::{
        ConfigMap, Namespace, PersistentVolumeClaim, Pod, PodTemplate, ReplicationController,
        Secret, Service, ServiceAccount,
    },
    networking::v1::{Ingress, NetworkPolicy},
    policy::v1::PodDisruptionBudget,
    rbac::v1::{ClusterRole, ClusterRoleBinding, Role, RoleBinding},
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

const MAX_ITEMS: usize = 1024;

fn invalid(path: &str, message: &str) -> Error {
    Error::Invalid(format!("{path}: {message}"))
}

pub(crate) fn string_map(value: &Value, path: &str) -> Result<()> {
    let map = value
        .as_object()
        .ok_or_else(|| invalid(path, "expected string map"))?;
    if map.len() > MAX_ITEMS
        || map
            .iter()
            .any(|(key, value)| key.is_empty() || key.len() > 253 || !value.is_string())
    {
        return Err(invalid(path, "invalid or oversized string map"));
    }
    Ok(())
}

fn preserved(input: &Value, output: &Value) -> bool {
    match input {
        Value::Object(map) => map
            .iter()
            .all(|(key, value)| output.get(key).is_some_and(|out| preserved(value, out))),
        Value::Array(values) => output.as_array().is_some_and(|out| {
            values.len() == out.len() && values.iter().zip(out).all(|(a, b)| preserved(a, b))
        }),
        _ => input == output,
    }
}

fn upstream_shape<T: DeserializeOwned + Serialize>(value: &Value, path: &str) -> Result<()> {
    let typed: T = serde_json::from_value(value.clone()).map_err(|error| {
        invalid(
            path,
            &format!("resource does not match the pinned Kubernetes structural schema: {error}"),
        )
    })?;
    let roundtrip = serde_json::to_value(typed)
        .map_err(|_| invalid(path, "Kubernetes resource cannot be represented"))?;
    // Generated deserializers may ignore unknown fields. No authored value may
    // disappear during the upstream type's serialization roundtrip.
    if !preserved(value, &roundtrip) {
        return Err(invalid(
            path,
            "unknown, null, or non-roundtrippable Kubernetes field",
        ));
    }
    Ok(())
}

fn known_shape(api_version: &str, kind: &str, value: &Value, path: &str) -> Result<()> {
    let check = match (api_version, kind) {
        ("v1", "ConfigMap") => upstream_shape::<ConfigMap>,
        ("v1", "Namespace") => upstream_shape::<Namespace>,
        ("v1", "PersistentVolumeClaim") => upstream_shape::<PersistentVolumeClaim>,
        ("v1", "Pod") => upstream_shape::<Pod>,
        ("v1", "PodTemplate") => upstream_shape::<PodTemplate>,
        ("v1", "ReplicationController") => upstream_shape::<ReplicationController>,
        ("v1", "Secret") => upstream_shape::<Secret>,
        ("v1", "Service") => upstream_shape::<Service>,
        ("v1", "ServiceAccount") => upstream_shape::<ServiceAccount>,
        ("apps/v1", "DaemonSet") => upstream_shape::<DaemonSet>,
        ("apps/v1", "Deployment") => upstream_shape::<Deployment>,
        ("apps/v1", "ReplicaSet") => upstream_shape::<ReplicaSet>,
        ("apps/v1", "StatefulSet") => upstream_shape::<StatefulSet>,
        ("batch/v1", "CronJob") => upstream_shape::<CronJob>,
        ("batch/v1", "Job") => upstream_shape::<Job>,
        ("autoscaling/v1", "HorizontalPodAutoscaler") => {
            upstream_shape::<autoscaling::v1::HorizontalPodAutoscaler>
        }
        ("autoscaling/v2", "HorizontalPodAutoscaler") => {
            upstream_shape::<autoscaling::v2::HorizontalPodAutoscaler>
        }
        ("policy/v1", "PodDisruptionBudget") => upstream_shape::<PodDisruptionBudget>,
        ("networking.k8s.io/v1", "Ingress") => upstream_shape::<Ingress>,
        ("networking.k8s.io/v1", "NetworkPolicy") => upstream_shape::<NetworkPolicy>,
        ("rbac.authorization.k8s.io/v1", "ClusterRole") => upstream_shape::<ClusterRole>,
        ("rbac.authorization.k8s.io/v1", "ClusterRoleBinding") => {
            upstream_shape::<ClusterRoleBinding>
        }
        ("rbac.authorization.k8s.io/v1", "Role") => upstream_shape::<Role>,
        ("rbac.authorization.k8s.io/v1", "RoleBinding") => upstream_shape::<RoleBinding>,
        ("admissionregistration.k8s.io/v1", "MutatingWebhookConfiguration") => {
            upstream_shape::<MutatingWebhookConfiguration>
        }
        ("admissionregistration.k8s.io/v1", "ValidatingWebhookConfiguration") => {
            upstream_shape::<ValidatingWebhookConfiguration>
        }
        ("admissionregistration.k8s.io/v1", "ValidatingAdmissionPolicy") => {
            upstream_shape::<ValidatingAdmissionPolicy>
        }
        ("admissionregistration.k8s.io/v1", "ValidatingAdmissionPolicyBinding") => {
            upstream_shape::<ValidatingAdmissionPolicyBinding>
        }
        // CRD schemas are open-ended, so only the API server checks them.
        _ => return Ok(()),
    };
    check(value, path)
}

fn reserved_annotations(
    map: &serde_json::Map<String, Value>,
    path: &str,
    source: &str,
) -> Result<()> {
    if path.ends_with("/annotations") {
        for (key, description) in [
            (
                crate::HANDLER_INPUT_REVISION_ANNOTATION,
                "handler checkpoint",
            ),
            (REVISION_ANNOTATION, "rollout annotation"),
            (crate::DELETION_POLICY_ANNOTATION, "deletion policy"),
        ] {
            if map.contains_key(key) {
                return Err(invalid(
                    source,
                    &format!("reserved {description} has a compiled writer"),
                ));
            }
        }
    }
    Ok(())
}

/// Bound the document and keep out fields another component owns.
fn document(value: &Value, path: &str, source: &str) -> Result<()> {
    match value {
        Value::Object(map) => {
            if path == "/metadata"
                && let Some(field) = map.keys().find(|key| {
                    !matches!(
                        key.as_str(),
                        "name" | "namespace" | "labels" | "annotations"
                    )
                })
            {
                return Err(invalid(source, &format!("unsupported metadata.{field}")));
            }
            reserved_annotations(map, path, source)?;
            if map.len() > MAX_ITEMS || map.keys().any(|key| key.is_empty() || key.len() > 253) {
                return Err(invalid(source, "resource object is oversized"));
            }
            for (key, child) in map {
                document(child, &format!("{path}/{key}"), source)?;
            }
        }
        Value::Array(values) => {
            if values.len() > MAX_ITEMS {
                return Err(invalid(source, "array exceeds supported cardinality"));
            }
            for child in values {
                document(child, &format!("{path}/*"), source)?;
            }
        }
        Value::Null => return Err(invalid(source, "null resource fields are unsupported")),
        _ => {}
    }
    Ok(())
}

pub(crate) fn validate_resource(resource: &Resource) -> Result<()> {
    let source = format!(
        "{}:{}:{} resource {}",
        resource.source.file, resource.source.line, resource.source.column, resource.id
    );
    let api = resolve_resource_api(resource)?;
    let value = &resource.desired;
    let namespace = value["metadata"].get("namespace");
    if value["apiVersion"] != resource.api_version
        || value["kind"] != resource.kind
        || value["metadata"]["name"] != resource.name
        || match api.scope {
            ApiResourceScope::Namespaced => {
                namespace.and_then(Value::as_str) != Some(resource.namespace.as_str())
            }
            ApiResourceScope::Cluster => namespace.is_some(),
        }
    {
        return Err(invalid(
            &source,
            "desired identity differs from declared fixed identity",
        ));
    }
    if value.get("status").is_some() {
        return Err(invalid(&source, "status is written by the cluster"));
    }
    for field in ["labels", "annotations"] {
        if let Some(map) = value["metadata"].get(field) {
            string_map(map, &format!("{source} metadata.{field}"))?;
        }
    }
    for label in [crate::PROGRAM_LABEL, crate::PROGRAM_NAMESPACE_LABEL] {
        if value["metadata"]["labels"].get(label).is_some() {
            return Err(invalid(
                &source,
                &format!("label {label} is written by the controller"),
            ));
        }
    }
    document(value, "", &source)?;
    known_shape(&resource.api_version, &api.kind, value, &source)?;
    if api.api_group.is_empty()
        && api.kind == "Secret"
        && (value.get("data").is_some() || value.get("stringData").is_some())
    {
        return Err(invalid(
            &source,
            "a managed Secret cannot carry values; another component must fill it",
        ));
    }
    if pod_spec(resource).is_some() && api.api_group == "apps" {
        selector_matches_template(value, &source)?;
    }
    Ok(())
}

fn selector_matches_template(value: &Value, source: &str) -> Result<()> {
    let labels = value.pointer("/spec/template/metadata/labels");
    let matches = value
        .pointer("/spec/selector/matchLabels")
        .and_then(Value::as_object)
        .is_none_or(|selector| {
            selector
                .iter()
                .all(|(key, label)| labels.and_then(|labels| labels.get(key)) == Some(label))
        });
    if !matches {
        return Err(invalid(source, "selector does not match its Pod template"));
    }
    Ok(())
}
