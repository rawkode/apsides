//! Kubernetes field shapes come from pinned upstream generated types. The
//! allowlist below defines Apsides's smaller effect vocabulary, not a competing
//! Kubernetes schema. API admission and defaulting are checked only against a
//! live API server, never here.
use crate::{Error, REVISION_ANNOTATION, Resource, Result};
use k8s_openapi::api::{
    apps::v1::Deployment,
    core::v1::{ConfigMap, PersistentVolumeClaim, Service},
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

mod storage;
mod workload;

/// Every container of a Pod, those that run to completion first included.
pub(crate) fn pod_containers(pod: &Value) -> impl Iterator<Item = &Value> {
    ["initContainers", "containers"]
        .into_iter()
        .filter_map(|field| pod[field].as_array())
        .flatten()
}

fn invalid(path: &str, message: &str) -> Error {
    Error::Invalid(format!("{path}: {message}"))
}

pub(crate) fn string_map(value: &Value, path: &str) -> Result<()> {
    let map = value
        .as_object()
        .ok_or_else(|| invalid(path, "expected string map"))?;
    if map.len() > 1024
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
    let typed: T = serde_json::from_value(value.clone()).map_err(|_| {
        invalid(
            path,
            "resource does not match the pinned Kubernetes structural schema",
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

fn allowed_fields(path: &str, kind: &str) -> Option<&'static [&'static str]> {
    if let Some(field) = path.strip_prefix("/spec/template/spec/initContainers/") {
        return allowed_fields(&format!("/spec/template/spec/containers/{field}"), kind);
    }
    match path {
        "" if kind == "ConfigMap" => Some(&["apiVersion", "kind", "metadata", "data"]),
        "" => Some(&["apiVersion", "kind", "metadata", "spec"]),
        "/metadata" => Some(&["name", "namespace", "labels", "annotations"]),
        "/spec" if kind == "Service" => Some(&["selector", "ports", "type"]),
        "/spec/ports/*" => Some(&["name", "port", "targetPort", "protocol"]),
        "/spec" if kind == "PersistentVolumeClaim" => {
            Some(&["accessModes", "storageClassName", "resources"])
        }
        "/spec/resources" => Some(&["requests"]),
        "/spec/resources/requests" => Some(&["storage"]),
        "/spec" => Some(&[
            "replicas",
            "revisionHistoryLimit",
            "strategy",
            "selector",
            "template",
        ]),
        "/spec/strategy" => Some(&["type"]),
        "/spec/selector" if kind == "Deployment" => Some(&["matchLabels"]),
        "/spec/template" => Some(&["metadata", "spec"]),
        "/spec/template/metadata" => Some(&["labels", "annotations"]),
        "/spec/template/spec" => Some(&[
            "serviceAccountName",
            "automountServiceAccountToken",
            "terminationGracePeriodSeconds",
            "volumes",
            "initContainers",
            "containers",
            "securityContext",
        ]),
        "/spec/template/spec/volumes/*" => Some(&[
            "name",
            "emptyDir",
            "persistentVolumeClaim",
            "configMap",
            "secret",
        ]),
        "/spec/template/spec/volumes/*/persistentVolumeClaim" => Some(&["claimName"]),
        "/spec/template/spec/volumes/*/configMap" => Some(&["name", "items"]),
        "/spec/template/spec/volumes/*/secret" => Some(&["secretName", "items"]),
        "/spec/template/spec/volumes/*/configMap/items/*"
        | "/spec/template/spec/volumes/*/secret/items/*" => Some(&["key", "path"]),
        "/spec/template/spec/volumes/*/emptyDir" => Some(&["medium", "sizeLimit"]),
        "/spec/template/spec/securityContext" => Some(&[
            "runAsNonRoot",
            "runAsUser",
            "runAsGroup",
            "fsGroup",
            "fsGroupChangePolicy",
            "seccompProfile",
        ]),
        "/spec/template/spec/containers/*" => Some(&[
            "name",
            "image",
            "imagePullPolicy",
            "ports",
            "envFrom",
            "env",
            "resources",
            "command",
            "args",
            "volumeMounts",
            "startupProbe",
            "readinessProbe",
            "livenessProbe",
            "securityContext",
        ]),
        "/spec/template/spec/containers/*/volumeMounts/*" => {
            Some(&["name", "mountPath", "readOnly"])
        }
        "/spec/template/spec/containers/*/startupProbe"
        | "/spec/template/spec/containers/*/readinessProbe"
        | "/spec/template/spec/containers/*/livenessProbe" => {
            Some(&["httpGet", "periodSeconds", "failureThreshold"])
        }
        "/spec/template/spec/containers/*/startupProbe/httpGet"
        | "/spec/template/spec/containers/*/readinessProbe/httpGet"
        | "/spec/template/spec/containers/*/livenessProbe/httpGet" => Some(&["path", "port"]),
        "/spec/template/spec/containers/*/ports/*" => Some(&["name", "containerPort", "protocol"]),
        "/spec/template/spec/containers/*/envFrom/*" => {
            Some(&["configMapRef", "secretRef", "prefix"])
        }
        "/spec/template/spec/containers/*/envFrom/*/configMapRef"
        | "/spec/template/spec/containers/*/envFrom/*/secretRef" => Some(&["name"]),
        "/spec/template/spec/containers/*/env/*" => Some(&["name", "value", "valueFrom"]),
        "/spec/template/spec/containers/*/env/*/valueFrom" => {
            Some(&["secretKeyRef", "configMapKeyRef", "fieldRef"])
        }
        "/spec/template/spec/containers/*/env/*/valueFrom/secretKeyRef"
        | "/spec/template/spec/containers/*/env/*/valueFrom/configMapKeyRef" => {
            Some(&["name", "key"])
        }
        "/spec/template/spec/containers/*/env/*/valueFrom/fieldRef" => {
            Some(&["apiVersion", "fieldPath"])
        }
        "/spec/template/spec/containers/*/resources" => Some(&["requests", "limits"]),
        "/spec/template/spec/containers/*/resources/requests"
        | "/spec/template/spec/containers/*/resources/limits" => Some(&["cpu", "memory"]),
        "/spec/template/spec/containers/*/securityContext" => Some(&[
            "runAsNonRoot",
            "allowPrivilegeEscalation",
            "readOnlyRootFilesystem",
            "capabilities",
        ]),
        _ => None,
    }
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

fn effect_vocabulary(value: &Value, path: &str, kind: &str, source: &str) -> Result<()> {
    match value {
        Value::Object(map) => {
            if allowed_fields(path, kind)
                .is_some_and(|allowed| map.keys().any(|key| !allowed.contains(&key.as_str())))
            {
                return Err(invalid(
                    source,
                    &format!("unsupported effect field at {path}"),
                ));
            }
            reserved_annotations(map, path, source)?;
            for (key, value) in map {
                effect_vocabulary(value, &format!("{path}/{key}"), kind, source)?;
            }
        }
        Value::Array(values) => {
            if values.len() > 128 {
                return Err(invalid(source, "array exceeds supported cardinality"));
            }
            for value in values {
                effect_vocabulary(value, &format!("{path}/*"), kind, source)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn custom_effect_vocabulary(value: &Value, path: &str, source: &str) -> Result<()> {
    match value {
        Value::Object(map) => {
            let allowed = match path {
                "" => Some(&["apiVersion", "kind", "metadata", "spec"][..]),
                "/metadata" => Some(&["name", "namespace", "labels", "annotations"][..]),
                _ => None,
            };
            if allowed.is_some_and(|fields| map.keys().any(|key| !fields.contains(&key.as_str()))) {
                return Err(invalid(
                    source,
                    &format!("unsupported custom resource field at {path}"),
                ));
            }
            reserved_annotations(map, path, source)?;
            if map.len() > 1024 || map.keys().any(|key| key.is_empty() || key.len() > 253) {
                return Err(invalid(source, "custom resource object is oversized"));
            }
            for (key, child) in map {
                custom_effect_vocabulary(child, &format!("{path}/{key}"), source)?;
            }
        }
        Value::Array(values) => {
            if values.len() > 128 {
                return Err(invalid(source, "array exceeds supported cardinality"));
            }
            for child in values {
                custom_effect_vocabulary(child, &format!("{path}/*"), source)?;
            }
        }
        Value::Null => {
            return Err(invalid(
                source,
                "null custom resource fields are unsupported",
            ));
        }
        _ => {}
    }
    Ok(())
}

pub(crate) fn validate_resource(resource: &Resource) -> Result<()> {
    let source = format!(
        "{}:{}:{} resource {}",
        resource.source.file, resource.source.line, resource.source.column, resource.id
    );
    let value = &resource.desired;
    if value["apiVersion"] != resource.api_version
        || value["kind"] != resource.kind
        || value["metadata"]["name"] != resource.name
        || value["metadata"]["namespace"] != resource.namespace
    {
        return Err(invalid(
            &source,
            "desired identity differs from declared fixed identity",
        ));
    }
    match (resource.kind.as_str(), resource.api_resource.is_some()) {
        ("ConfigMap", false) => upstream_shape::<ConfigMap>(value, &source)?,
        ("Service", false) => upstream_shape::<Service>(value, &source)?,
        ("PersistentVolumeClaim", false) => {
            upstream_shape::<PersistentVolumeClaim>(value, &source)?;
        }
        ("Deployment", false) => upstream_shape::<Deployment>(value, &source)?,
        (_, true) => {
            if !value.is_object()
                || !value.get("spec").is_some_and(Value::is_object)
                || !value.get("metadata").is_some_and(Value::is_object)
            {
                return Err(invalid(
                    &source,
                    "custom managed resource requires object metadata and spec",
                ));
            }
            for field in ["labels", "annotations"] {
                if let Some(map) = value.pointer(&format!("/metadata/{field}")) {
                    string_map(map, &format!("{source} metadata.{field}"))?;
                }
            }
            custom_effect_vocabulary(value, "", &source)?;
        }
        _ => return Err(invalid(&source, "unsupported managed type")),
    }
    if resource.api_resource.is_none() {
        effect_vocabulary(value, "", &resource.kind, &source)?;
    }
    if resource.kind == "Service"
        && value["spec"]
            .get("type")
            .is_some_and(|kind| kind != "ClusterIP")
    {
        return Err(invalid(
            &source,
            "only ClusterIP Service effects are supported",
        ));
    }
    match resource.kind.as_str() {
        "PersistentVolumeClaim" => storage::validate_claim(&value["spec"], &source)?,
        "Deployment" => deployment_contract(value, &source)?,
        _ => {}
    }
    Ok(())
}

fn deployment_contract(value: &Value, source: &str) -> Result<()> {
    let selector = value
        .pointer("/spec/selector/matchLabels")
        .and_then(Value::as_object)
        .ok_or_else(|| invalid(source, "explicit matchLabels selector is required"))?;
    for (key, label) in selector {
        if value
            .pointer("/spec/template/metadata/labels")
            .and_then(|labels| labels.get(key))
            != Some(label)
        {
            return Err(invalid(
                source,
                "Deployment selector does not match its Pod template",
            ));
        }
    }
    if selector.is_empty() {
        return Err(invalid(source, "empty selector is unsupported"));
    }
    if value
        .pointer("/spec/replicas")
        .is_some_and(|replicas| replicas.as_u64().is_none_or(|n| n > 10000))
    {
        return Err(invalid(source, "replicas exceeds supported range"));
    }
    if value
        .pointer("/spec/revisionHistoryLimit")
        .is_some_and(|limit| limit.as_u64().is_none_or(|n| n > i32::MAX as u64))
    {
        return Err(invalid(source, "invalid Deployment revisionHistoryLimit"));
    }
    if value.pointer("/spec/strategy").is_some_and(|strategy| {
        strategy["type"] != "Recreate" && strategy["type"] != "RollingUpdate"
    }) {
        return Err(invalid(
            source,
            "strategy type must be Recreate or RollingUpdate",
        ));
    }
    let pod = &value["spec"]["template"]["spec"];
    deployment_env_contract(pod, source)?;
    let containers = value
        .pointer("/spec/template/spec/containers")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid(source, "containers are required"))?;
    if containers.is_empty() {
        return Err(invalid(source, "at least one container is required"));
    }
    workload::validate(pod, source)?;
    storage::validate_volumes(pod, source)?;
    let mut names = std::collections::BTreeSet::new();
    for container in pod_containers(pod) {
        if container["name"].as_str().is_none_or(str::is_empty)
            || container["image"].as_str().is_none_or(str::is_empty)
            || !names.insert(container["name"].as_str())
        {
            return Err(invalid(
                source,
                "container names/images must be present and names unique",
            ));
        }
        if let Some(security) = container.get("securityContext").and_then(Value::as_object) {
            for (key, value) in security {
                if key == "capabilities" && *value == serde_json::json!({"drop":["ALL"]}) {
                    continue;
                }
                if value != &Value::Bool(key != "allowPrivilegeEscalation") {
                    return Err(invalid(
                        source,
                        "only restrictive container security values are supported",
                    ));
                }
            }
        }
    }
    pod_security_contract(pod, source)
}

fn pod_security_contract(pod: &Value, source: &str) -> Result<()> {
    if let Some(policy) = pod.get("securityContext") {
        for key in ["runAsUser", "runAsGroup", "fsGroup"] {
            if policy.get(key).is_some_and(|v| {
                v.as_i64()
                    .is_none_or(|id| !(1..=2_147_483_647).contains(&id))
            }) {
                return Err(invalid(
                    source,
                    "only positive non-root user and group IDs are supported",
                ));
            }
        }
        if policy
            .get("fsGroupChangePolicy")
            .is_some_and(|change| change != "OnRootMismatch" && change != "Always")
        {
            return Err(invalid(source, "unsupported fsGroupChangePolicy"));
        }
        if policy
            .get("seccompProfile")
            .is_some_and(|profile| *profile != serde_json::json!({"type":"RuntimeDefault"}))
        {
            return Err(invalid(source, "only RuntimeDefault seccomp is supported"));
        }
    }
    if pod
        .pointer("/securityContext/runAsNonRoot")
        .is_some_and(|value| value != true)
    {
        return Err(invalid(source, "runAsNonRoot must be true when declared"));
    }
    Ok(())
}

fn valid_env_source(source: &Value) -> bool {
    let Some(fields) = source.as_object().filter(|fields| fields.len() == 1) else {
        return false;
    };
    if let Some(field) = fields.get("fieldRef") {
        return field["fieldPath"] == "metadata.uid"
            && field.get("apiVersion").is_none_or(|v| v == "v1");
    }
    let Some(reference) = fields
        .get("configMapKeyRef")
        .or_else(|| fields.get("secretKeyRef"))
    else {
        return false;
    };
    reference["name"].as_str().is_some_and(|name| {
        name.len() <= 253
            && name
                .split('.')
                .all(|part| crate::validate::dns_label(part, 63))
    }) && reference["key"].as_str().is_some_and(data_key)
}

fn data_key(key: &str) -> bool {
    (1..=253).contains(&key.len())
        && key != "."
        && !key.starts_with("..")
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
}

fn deployment_env_contract(pod: &Value, source: &str) -> Result<()> {
    for container in pod_containers(pod) {
        let Some(env) = container.get("env").and_then(Value::as_array) else {
            continue;
        };
        let mut names = std::collections::BTreeSet::new();
        for variable in env {
            let valid = match (variable.get("value"), variable.get("valueFrom")) {
                (Some(value), None) => value.is_string(),
                (None, Some(from)) => valid_env_source(from),
                _ => false,
            };
            if !valid
                || variable["name"].as_str().is_none_or(|n| {
                    n.is_empty()
                        || !n.bytes().all(|b| (b' '..=b'~').contains(&b) && b != b'=')
                        || !names.insert(n)
                })
            {
                return Err(invalid(
                    source,
                    "Deployment env requires unique names and exactly one supported value or reference",
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::deployment_contract;
    use serde_json::json;

    #[test]
    fn restrictive_security_fields_do_not_enable_other_security_values() -> crate::Result<()> {
        let mut d = json!({"spec":{"selector":{"matchLabels":{"app":"x"}},"template":{
            "metadata":{"labels":{"app":"x"}},"spec":{
            "securityContext":{"runAsUser":101,"runAsGroup":101,"runAsNonRoot":true,"seccompProfile":{"type":"RuntimeDefault"}},
            "containers":[{"name":"app","image":"repo/image","securityContext":{"capabilities":{"drop":["ALL"]},"allowPrivilegeEscalation":false}}]
        }}}});
        deployment_contract(&d, "test")?;
        for (path, bad) in [
            ("/spec/template/spec/securityContext/runAsUser", json!(0)),
            ("/spec/template/spec/securityContext/runAsGroup", json!(-1)),
            (
                "/spec/template/spec/securityContext/seccompProfile",
                json!({"type":"Unconfined"}),
            ),
            (
                "/spec/template/spec/containers/0/securityContext/capabilities",
                json!({"drop":["ALL"],"add":["SYS_ADMIN"]}),
            ),
            (
                "/spec/template/spec/containers/0/securityContext/allowPrivilegeEscalation",
                json!(true),
            ),
        ] {
            let field = d
                .pointer_mut(path)
                .ok_or_else(|| crate::Error::Invalid("missing test field".into()))?;
            let previous = std::mem::replace(field, bad);
            assert!(deployment_contract(&d, "test").is_err(), "{path}");
            *d.pointer_mut(path)
                .ok_or_else(|| crate::Error::Invalid("missing test field".into()))? = previous;
        }
        Ok(())
    }
}
