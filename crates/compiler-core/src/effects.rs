//! What a managed object could do beyond its own fields.
//!
//! Every finding must be accepted by the platform's permission ceiling, so a
//! powerful object is reported rather than refused.
use crate::{DeletionPolicy, Resource, resource_api::KNOWN_APIS};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// The Pod specification inside any known type that creates Pods.
pub(crate) fn pod_spec(resource: &Resource) -> Option<&Value> {
    pod_spec_in(resource, &resource.desired)
}

fn pod_spec_in<'a>(resource: &Resource, object: &'a Value) -> Option<&'a Value> {
    let path = match (resource.api_version.as_str(), resource.kind.as_str()) {
        ("v1", "Pod") => "/spec",
        ("v1", "PodTemplate") => "/template/spec",
        ("v1", "ReplicationController")
        | ("apps/v1", "DaemonSet" | "Deployment" | "ReplicaSet" | "StatefulSet")
        | ("batch/v1", "Job") => "/spec/template/spec",
        ("batch/v1", "CronJob") => "/spec/jobTemplate/spec/template/spec",
        _ => return None,
    };
    object.pointer(path)
}

/// Every container of a Pod, those that run to completion first included.
pub(crate) fn pod_containers(pod: &Value) -> impl Iterator<Item = &Value> {
    ["initContainers", "containers", "ephemeralContainers"]
        .into_iter()
        .filter_map(|field| pod[field].as_array())
        .flatten()
}

pub(crate) fn volume_images(pod: &Value) -> impl Iterator<Item = (&str, &str)> {
    pod["volumes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|volume| !volume["image"].is_null())
        .map(|volume| {
            (
                volume["name"].as_str().unwrap_or_default(),
                volume["image"]["reference"].as_str().unwrap_or_default(),
            )
        })
}

impl Resource {
    /// Kubernetes can silently drop image volumes when `ImageVolume` is off,
    /// even with strict field validation. Admission may reorder the volumes.
    #[must_use]
    pub fn preserves_image_volumes(&self, observed: &Value) -> bool {
        let Some(pod) = pod_spec(self) else {
            return true;
        };
        let mut expected = volume_images(pod).peekable();
        if expected.peek().is_none() {
            return true;
        }
        let Some(actual) = pod_spec_in(self, observed) else {
            return false;
        };
        let by_name: BTreeMap<_, _> = volume_images(actual).collect();
        expected.all(|(name, image)| {
            !name.is_empty() && !image.is_empty() && by_name.get(name) == Some(&image)
        })
    }
}

/// `Kind/namespace/name`, or `Kind/name` for a cluster-scoped object.
pub(crate) fn object(resource: &Resource) -> String {
    if resource.namespace.is_empty() {
        format!("{}/{}", resource.kind, resource.name)
    } else {
        format!("{}/{}/{}", resource.kind, resource.namespace, resource.name)
    }
}

pub(crate) fn risks(resource: &Resource, risks: &mut BTreeSet<String>) {
    let object = object(resource);
    if !KNOWN_APIS
        .iter()
        .any(|api| api.api_version == resource.api_version && api.kind == resource.kind)
    {
        risks.insert("opaque-custom-resource-effects".into());
    }
    if resource.force {
        risks.insert(format!("force-apply:{object}"));
    }
    if let Some(pod) = pod_spec(resource) {
        pod_risks(pod, &object, risks);
    }
    let deletes = resource.lifecycle.protected_policy() == DeletionPolicy::Delete;
    match (resource.api_version.as_str(), resource.kind.as_str()) {
        ("v1", "PersistentVolumeClaim") if deletes => {
            risks.insert("persistent-data-deletion".into());
        }
        ("v1", "Namespace") => {
            risks.insert(format!("namespace-administration:{object}"));
            if deletes {
                risks.insert("persistent-data-deletion".into());
            }
        }
        ("v1", "Secret") => {
            risks.insert(format!("managed-secret:{object}"));
        }
        ("v1", "Service") => {
            let spec = &resource.desired["spec"];
            if spec
                .get("type")
                .is_some_and(|service| service != "ClusterIP")
                || spec["externalIPs"]
                    .as_array()
                    .is_some_and(|addresses| !addresses.is_empty())
            {
                risks.insert(format!("network-exposure:{object}"));
            }
        }
        ("networking.k8s.io/v1", "Ingress") => {
            risks.insert(format!("network-exposure:{object}"));
        }
        (
            "rbac.authorization.k8s.io/v1",
            "ClusterRole" | "ClusterRoleBinding" | "Role" | "RoleBinding",
        ) => {
            risks.insert(format!("role-administration:{object}"));
        }
        ("apiextensions.k8s.io/v1", _) => {
            risks.insert(format!("api-extension:{object}"));
            if deletes {
                risks.insert("persistent-data-deletion".into());
            }
        }
        ("apiregistration.k8s.io/v1", _) => {
            risks.insert(format!("api-extension:{object}"));
        }
        ("admissionregistration.k8s.io/v1", _) => {
            risks.insert(format!("admission-control:{object}"));
        }
        _ => {}
    }
}

fn pod_risks(pod: &Value, object: &str, risks: &mut BTreeSet<String>) {
    risks.insert("workload-template-modification".into());
    risks.insert("workload-service-account-authority".into());
    let volumes = || pod["volumes"].as_array().into_iter().flatten();
    if ["hostNetwork", "hostPID", "hostIPC"]
        .iter()
        .any(|field| pod[field] == true)
        || volumes().any(|volume| volume.get("hostPath").is_some())
    {
        risks.insert(format!("host-access:{object}"));
    }
    if unconfined(&pod["securityContext"]) {
        risks.insert(format!("privileged-workload:{object}"));
    }
    if volumes().any(uses_secret_volume) {
        risks.insert("workload-secret-reference".into());
    }
    if volume_images(pod).any(|(_, image)| !immutable_image(image)) {
        risks.insert("mutable-workload-image".into());
    }
    for container in pod_containers(pod) {
        if container["image"]
            .as_str()
            .is_some_and(|image| !immutable_image(image))
        {
            risks.insert("mutable-workload-image".into());
        }
        if container_uses_secret(container) {
            risks.insert("workload-secret-reference".into());
        }
        let security = &container["securityContext"];
        if security["privileged"] == true
            || security["allowPrivilegeEscalation"] == true
            || security["procMount"] == "Unmasked"
            || security["capabilities"]["add"]
                .as_array()
                .is_some_and(|added| !added.is_empty())
            || unconfined(security)
        {
            risks.insert(format!("privileged-workload:{object}"));
        }
        if container["ports"].as_array().is_some_and(|ports| {
            ports
                .iter()
                .any(|port| port["hostPort"].as_u64().is_some_and(|port| port != 0))
        }) {
            risks.insert(format!("host-access:{object}"));
        }
    }
}

/// Confinement that a Pod or a container turns off.
fn unconfined(security: &Value) -> bool {
    security["seccompProfile"]["type"] == "Unconfined"
        || security["appArmorProfile"]["type"] == "Unconfined"
        || security["windowsOptions"]["hostProcess"] == true
}

fn uses_secret_volume(volume: &Value) -> bool {
    volume.get("secret").is_some()
        || volume["projected"]["sources"]
            .as_array()
            .is_some_and(|sources| sources.iter().any(|source| source.get("secret").is_some()))
        || volume["csi"].get("nodePublishSecretRef").is_some()
}

fn container_uses_secret(container: &Value) -> bool {
    let entries = |field: &str| container[field].as_array().into_iter().flatten();
    entries("envFrom").any(|value| value.get("secretRef").is_some())
        || entries("env").any(|value| value.pointer("/valueFrom/secretKeyRef").is_some())
}

/// Match `isPinnedImage` in the TypeScript SDK. This checks the digest
/// format, not the existence or provenance of the referenced content.
pub(crate) fn immutable_image(image: &str) -> bool {
    image
        .split_once("@sha256:")
        .is_some_and(|(prefix, digest)| {
            !prefix.is_empty()
                && !prefix.contains(['@', '\u{feff}'])
                && !prefix.contains(char::is_whitespace)
                && !prefix.starts_with('/')
                && !prefix.ends_with('/')
                && !prefix.contains("//")
                && digest.len() == 64
                && digest.bytes().any(|c| c != b'0')
                && digest
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        })
}
