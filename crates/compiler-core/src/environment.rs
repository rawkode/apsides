//! Reserved projection and binding names must agree at every IR trust boundary.
use crate::{
    Error, InputMode, Ir, Result,
    validate::{dns_label, require},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const PROFILE_NAME: &str = "apsides-environment";
pub const BINDING_NAME: &str = "apsides-environment-binding";

fn uid(s: &str) -> bool {
    (1..=128).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn references_reserved_name(value: &Value) -> bool {
    match value {
        Value::Object(fields) => fields.iter().any(|(field, v)| {
            (matches!(
                field.as_str(),
                "configMap" | "configMapRef" | "configMapKeyRef"
            ) && matches!(v["name"].as_str(), Some(PROFILE_NAME | BINDING_NAME)))
                || references_reserved_name(v)
        }),
        Value::Array(values) => values.iter().any(references_reserved_name),
        _ => false,
    }
}

/// Pinned by the approved compiled generation, outside the workload's control.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ProfileBinding {
    pub target: String,
    pub cluster_binding: String,
    pub domain: String,
    pub namespace: String,
    pub namespace_uid: String,
    pub source_uid: String,
    pub projection_uid: String,
    pub epoch: u64,
    pub profile_digest: String,
    pub publisher_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_until: Option<i64>,
}

/// An environment observation is exclusively a safety guard. Reject aliases
/// and any path that would consume live profile changes as desired state.
///
/// # Errors
/// Rejects an incomplete or conflicting guard. Ordinary domains have none.
pub fn environment_binding(ir: &Ir) -> Result<Option<ProfileBinding>> {
    require(
        ir.inputs
            .iter()
            .all(|i| i.kind != "ConfigMap" || i.name != BINDING_NAME)
            && ir.resources.iter().all(|r| {
                r.kind != "Deployment"
                    || !references_reserved_name(&r.desired["spec"]["template"]["spec"])
            }),
        "reserved profile is read-only and cannot supply workload configuration",
    )?;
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
                "profile observation and compiled binding must be paired".into(),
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
        .ok_or_else(|| Error::Invalid("missing binding.json".into()))?;
    let data = crate::parse_bounded(raw, 8192, "profile binding")?;
    let b = ProfileBinding::deserialize(&data)
        .map_err(|_| Error::Invalid("malformed profile binding".into()))?;
    require(
        serde_json::to_value(&b).ok().as_ref() == Some(&data)
            && managed.desired["data"]
                .as_object()
                .is_some_and(|obj| obj.len() == 1)
            && managed.desired.get("binaryData").is_none(),
        "reserved profile is read-only and cannot supply workload configuration",
    )?;
    require(
        b.domain == ir.domain.id
            && b.cluster_binding == ir.domain.cluster_binding
            && b.namespace == ir.domain.namespace
            && b.epoch > 0
            && b.profile_digest.strip_prefix("sha256:").is_some_and(|v| {
                v.len() == 64
                    && v.bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            })
            && uid(&b.namespace_uid)
            && uid(&b.source_uid)
            && uid(&b.projection_uid)
            && dns_label(&b.target, 63)
            && STANDARD
                .decode(&b.publisher_key)
                .is_ok_and(|x| x.len() == 32)
            && b.valid_until.is_none_or(|t| t > 0),
        "compiled profile binding differs from domain",
    )?;
    Ok(Some(b))
}
