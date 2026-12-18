//! Stable input module and independent checks on the emitted Kubernetes objects.

use crate::{
    Error, Result,
    catalog::{Binding, Resolved, Target},
    decode,
    profile::PROFILE_NAME,
    require,
};
use compiler_core::{CompiledPlan, InputMode, Ir, canonical_bytes, digest};
use ring::digest::{SHA256, digest as hash};
use serde_json::{Value, json};
use std::fmt::Write as _;

pub const MODULE: &str = "apsides.target.ts";
pub const BINDING_NAME: &str = "apsides-environment-binding";

impl Target {
    /// # Errors
    /// Rejects serialization errors. Values are encoded as data, never interpolated as code.
    pub fn module(&self) -> Result<String> {
        let data = String::from_utf8(canonical_bytes(self)?)
            .map_err(|_| Error::Invalid("invalid target encoding"))?;
        Ok(format!("export const target = {data} as const;\n"))
    }

    /// # Errors
    /// Same as [`Self::module`].
    pub fn module_hash(&self) -> Result<String> {
        let mut result = String::with_capacity(64);
        for byte in hash(&SHA256, self.module()?.as_bytes()).as_ref() {
            write!(result, "{byte:02x}").map_err(|_| Error::Invalid("invalid module hash"))?;
        }
        Ok(result)
    }
}

/// An environment observation is exclusively a safety guard. Reject aliases
/// and any path that would consume live profile changes as desired state.
///
/// # Errors
/// Rejects an incomplete or conflicting guard. Ordinary domains have none.
pub fn guard(ir: &Ir) -> Result<Option<Binding>> {
    let mut observed = ir
        .inputs
        .iter()
        .filter(|i| i.kind == "ConfigMap" && i.name == PROFILE_NAME);
    let mut bindings = ir
        .resources
        .iter()
        .filter(|r| r.kind == "ConfigMap" && r.name == BINDING_NAME);
    let (input, managed) = match (observed.next(), bindings.next()) {
        (None, None) => return Ok(None),
        (Some(i), Some(m)) => (i, m),
        _ => {
            return Err(Error::Invalid(
                "profile observation and compiled binding must be paired",
            ));
        }
    };
    require(
        observed.next().is_none()
            && bindings.next().is_none()
            && input.mode == InputMode::Observed
            && !managed.handler_output
            && !managed.force
            && ir.handlers.iter().all(|h| !h.inputs.contains(&input.id))
            && ir.reactions.iter().all(|r| !r.inputs.contains(&input.id)),
        "reserved profile cannot be a reaction or handler input",
    )?;
    let raw = managed
        .desired
        .pointer("/data/binding.json")
        .and_then(Value::as_str)
        .ok_or(Error::Invalid("missing binding.json"))?;
    let b: Binding = decode(raw, 8192, "profile binding")?;
    require(
        b.domain == ir.domain.id
            && b.cluster_binding == ir.domain.cluster_binding
            && b.namespace == ir.domain.namespace
            && b.epoch > 0
            && crate::sha256(&b.profile_digest)
            && crate::uid(&b.namespace_uid)
            && crate::uid(&b.source_uid)
            && crate::uid(&b.projection_uid)
            && crate::label(&b.target),
        "compiled profile binding differs from domain",
    )?;
    Ok(Some(b))
}

impl Resolved {
    /// Cross-check the app's target-specific outputs before review and at
    /// release admission. The first native deployment profile supports one
    /// Service, one Deployment and `ConfigMaps`. Routing remains a separate effect.
    ///
    /// # Errors
    /// Rejects substitution, unexpected resources and unsupported ownership.
    pub fn check(&self, plan: &CompiledPlan) -> Result<()> {
        let ir = &plan.ir;
        let d = &ir.domain;
        let t = &self.input;
        let expected = t.module_hash()?;
        require(
            !ir.test_only
                && digest(t)? == self.input_digest
                && ir
                    .provenance
                    .inputs
                    .iter()
                    .any(|p| p.path == MODULE && p.sha256 == expected)
                && d.id == t.domain
                && d.cluster_binding == t.cluster_binding
                && d.policy_ref == t.policy_ref
                && d.namespace == t.namespace
                && d.control_namespace == t.control_namespace
                && d.enforcement == "api-bound"
                && guard(ir)?.as_ref() == Some(&t.profile),
            "compiled IR does not match selected domain or locked environment",
        )?;
        let mut service = None;
        let mut deployment = None;
        for resource in &ir.resources {
            require(
                !resource.force && resource.api_resource.is_none(),
                "unexpected fleet ownership or custom resource",
            )?;
            match resource.kind.as_str() {
                "ConfigMap" if resource.name != PROFILE_NAME => {}
                "Deployment" if resource.name == t.application => {
                    deployment = Some(&resource.desired);
                }
                "Service" if resource.name == t.application => service = Some(&resource.desired),
                _ => {
                    return Err(Error::Invalid(
                        "unexpected managed object in fleet deployment",
                    ));
                }
            }
        }
        self.check_workload(
            service.ok_or(Error::Invalid("missing service"))?,
            deployment.ok_or(Error::Invalid("missing deployment"))?,
        )
    }

    fn check_workload(&self, svc: &Value, dep: &Value) -> Result<()> {
        let t = &self.input;
        let route = &self.route;
        let spec = &dep["spec"];
        let labels = &spec["template"]["metadata"]["labels"];
        let pod = &spec["template"]["spec"];
        let container = &pod["containers"][0];
        let ports = &svc["spec"]["ports"];
        let url = format!("https://{}", t.hostname);
        // This profile has no sidecars, projected volumes, ambient tokens or
        // external configuration. Never let envFrom or a volume turn a guard
        // into an unverified rollout input on the next restart.
        require(
            pod.as_object().is_some_and(|p| {
                p.keys()
                    .all(|k| matches!(k.as_str(), "containers" | "automountServiceAccountToken"))
            }) && container.as_object().is_some_and(|p| {
                p.keys().all(|k| {
                    matches!(
                        k.as_str(),
                        "name" | "image" | "env" | "ports" | "resources" | "imagePullPolicy"
                    )
                })
            }) && container["env"]
                .as_array()
                .is_some_and(|env| env.iter().all(|v| v.get("valueFrom").is_none())),
            "unsupported pod settings or live configuration reference",
        )?;
        require(
            route.service == t.application
                && route.hostname == t.hostname
                && route.namespace == t.namespace
                && route.ingress_class == t.ingress_class
                && route.tls_profile == t.tls_profile
                && route.port == 80
                && svc["spec"]["selector"] == *labels
                && spec["selector"]["matchLabels"] == *labels
                && labels["app"] == t.application
                && ports.as_array().is_some_and(|a| a.len() == 1)
                && ports[0]["port"] == route.port
                && ports[0]["targetPort"]
                    .as_u64()
                    .is_some_and(|v| (1..=65535).contains(&v))
                && container["ports"].as_array().is_some_and(|a| a.len() == 1)
                && container["ports"][0]
                    .get("protocol")
                    .is_none_or(|p| p == "TCP")
                && ports[0]["targetPort"] == container["ports"][0]["containerPort"]
                && ports[0].get("protocol").is_none_or(|p| p == "TCP"),
            "service or routing request differs from target",
        )?;
        require(
            spec["replicas"] == t.replicas
                && pod["automountServiceAccountToken"] == false
                && pod["containers"].as_array().is_some_and(|a| a.len() == 1)
                && container["image"] == t.image
                && container["env"].as_array().is_some_and(|env| {
                    env.iter()
                        .filter(|v| v["name"] == "PUBLIC_URL")
                        .eq([&json!({"name":"PUBLIC_URL","value":url})])
                }),
            "deployment does not use approved replicas, image and PUBLIC_URL",
        )
    }
}
