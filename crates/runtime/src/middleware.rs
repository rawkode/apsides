//! Materialize only the finite fields authorized by a middleware plan.
use compiler_core::{MIDDLEWARE_LABEL, MIDDLEWARE_VARIANT_LABEL, Middleware, Resource};
use serde_json::Value;

use crate::RuntimeError;

fn invalid(message: &str) -> RuntimeError {
    RuntimeError::Plan(message.into())
}

/// Build a full server-side apply object; never send a partial Deployment.
pub(crate) fn variant_desired(
    middleware: &Middleware,
    resource: &Resource,
    replicas: Option<u32>,
    revision: &str,
    max_bytes: usize,
) -> Result<Value, RuntimeError> {
    if resource.middleware_owner.as_deref() != Some(&middleware.id)
        || !middleware
            .variants
            .iter()
            .any(|variant| variant.resource == resource.id)
        || replicas.is_some_and(|count| {
            count > 10_000
                || !middleware
                    .apply_fields
                    .iter()
                    .any(|field| field == "spec.replicas")
        })
        || !revision.strip_prefix("sha256:").is_some_and(|hex| {
            hex.len() == 64
                && hex
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
    {
        return Err(invalid("middleware apply is outside its reviewed scope"));
    }
    let mut desired = resource.desired.clone();
    if let Some(count) = replicas {
        let spec = desired
            .get_mut("spec")
            .and_then(Value::as_object_mut)
            .ok_or_else(|| invalid("middleware Deployment spec is invalid"))?;
        spec.insert("replicas".into(), Value::from(count));
    }
    crate::insert_revision(&mut desired, revision)?;
    if compiler_core::canonical_bytes(&desired)
        .map_err(|_| invalid("middleware Deployment cannot be encoded"))?
        .len()
        > max_bytes
    {
        return Err(invalid("middleware Deployment exceeds its byte budget"));
    }
    Ok(desired)
}

/// Preserve the complete Service under the reconciler's existing field
/// manager, applying only the durable routing overlay to its selector.
pub(crate) fn service_desired(
    middleware: &Middleware,
    service: &Resource,
    target: Option<&str>,
    max_bytes: usize,
) -> Result<Value, RuntimeError> {
    if service.middleware_selector_owner.as_deref() != Some(&middleware.id)
        || !middleware.services.contains(&service.id)
        || service.kind != "Service"
    {
        return Err(invalid("middleware Service is outside its reviewed scope"));
    }
    let mut desired = service.desired.clone();
    let selector = desired
        .pointer_mut("/spec/selector")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| invalid("middleware Service selector is invalid"))?;
    match target {
        None => selector.clear(),
        Some(target) => {
            let variant = middleware
                .variants
                .iter()
                .find(|variant| variant.resource == target)
                .ok_or_else(|| {
                    invalid("middleware Service target is outside its reviewed scope")
                })?;
            selector.insert(
                MIDDLEWARE_LABEL.into(),
                Value::String(middleware.id.clone()),
            );
            selector.insert(
                MIDDLEWARE_VARIANT_LABEL.into(),
                Value::String(variant.key.clone()),
            );
        }
    }
    if compiler_core::canonical_bytes(&desired)
        .map_err(|_| invalid("middleware Service cannot be encoded"))?
        .len()
        > max_bytes
    {
        return Err(invalid("middleware Service exceeds its byte budget"));
    }
    Ok(desired)
}

/// Durable evidence from the successful, claim-bound apply immediately before
/// a `ready` operation. Any later spec change invalidates its generation.
pub(crate) struct AppliedVariant<'a> {
    pub uid: &'a str,
    pub generation: u64,
    pub replicas: u32,
    pub revision: &'a str,
}

pub(crate) fn variant_ready(live: &Value, applied: &AppliedVariant<'_>) -> bool {
    let count_is = |path: &str, expected: u32| match live.pointer(path) {
        None | Some(Value::Null) => expected == 0,
        Some(value) => value.as_u64() == Some(u64::from(expected)),
    };
    let desired_replicas = live
        .pointer("/spec/replicas")
        .map_or(Some(1), Value::as_u64);
    live.pointer("/metadata/uid").and_then(Value::as_str) == Some(applied.uid)
        && live
            .pointer("/metadata/deletionTimestamp")
            .is_none_or(Value::is_null)
        && live.pointer("/metadata/generation").and_then(Value::as_u64) == Some(applied.generation)
        && applied.generation > 0
        && desired_replicas == Some(u64::from(applied.replicas))
        && live
            .pointer("/spec/template/metadata/annotations")
            .and_then(Value::as_object)
            .and_then(|annotations| annotations.get(compiler_core::REVISION_ANNOTATION))
            .and_then(Value::as_str)
            == Some(applied.revision)
        && live
            .pointer("/status/observedGeneration")
            .and_then(Value::as_u64)
            .is_some_and(|observed| observed >= applied.generation)
        && count_is("/status/replicas", applied.replicas)
        && count_is("/status/updatedReplicas", applied.replicas)
        && count_is("/status/readyReplicas", applied.replicas)
        && count_is("/status/availableReplicas", applied.replicas)
        && count_is("/status/unavailableReplicas", 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn resources() -> std::result::Result<(Middleware, Resource, Resource), serde_json::Error> {
        let source = json!({"file":"app.tsx","line":1,"column":1});
        let resource = json!({"id":"api-green","apiVersion":"apps/v1","kind":"Deployment","name":"api-green","namespace":"workload",
            "desired":{"apiVersion":"apps/v1","kind":"Deployment","metadata":{"name":"api-green","namespace":"workload"},"spec":{"replicas":3,"template":{"metadata":{"labels":{"app":"api"}},"spec":{"containers":[{"name":"api","image":"example:v1"}]}}}},
            "middlewareOwner":"rollout","lifecycle":{"deletionPolicy":"orphan"},"source":source});
        let service = json!({"id":"frontend","apiVersion":"v1","kind":"Service","name":"frontend","namespace":"workload",
            "desired":{"apiVersion":"v1","kind":"Service","metadata":{"name":"frontend","namespace":"workload"},"spec":{"selector":{"app":"api"},"ports":[{"port":80}]}},
            "middlewareSelectorOwner":"rollout","lifecycle":{"deletionPolicy":"orphan"},"source":source});
        let mut target = resource.clone();
        target
            .as_object_mut()
            .map(|object| object.remove("middlewareOwner"));
        let middleware = json!({"id":"rollout","target":target,"module":"rollout.ts","export":"default","config":{},"variants":[{"key":"green","resource":"api-green"}],"egress":[],"applyFields":["spec.replicas"],"services":["frontend"],"bundleSha256":"a".repeat(64),"source":source});
        Ok((
            serde_json::from_value(middleware)?,
            serde_json::from_value(resource)?,
            serde_json::from_value(service)?,
        ))
    }

    #[test]
    fn variant_overrides_are_bounded_and_preserve_reviewed_template()
    -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let (mut middleware, variant, _) = resources()?;
        let revision = format!("sha256:{}", "a".repeat(64));
        let preview = variant_desired(&middleware, &variant, Some(1), &revision, 262_144)?;
        assert_eq!(preview["spec"]["replicas"], 1);
        assert_eq!(
            preview["spec"]["template"]["spec"],
            variant.desired["spec"]["template"]["spec"]
        );
        assert_eq!(
            preview["spec"]["template"]["metadata"]["annotations"]
                [compiler_core::REVISION_ANNOTATION],
            revision
        );
        assert_eq!(
            variant_desired(&middleware, &variant, None, &revision, 262_144)?["spec"]["replicas"],
            3
        );
        assert!(variant_desired(&middleware, &variant, Some(10_001), &revision, 262_144).is_err());
        middleware.apply_fields.clear();
        assert!(variant_desired(&middleware, &variant, Some(1), &revision, 262_144).is_err());
        Ok(())
    }

    #[test]
    fn service_overlays_keep_full_object_and_bootstrap_without_pod_selection()
    -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let (middleware, _, service) = resources()?;
        let empty = service_desired(&middleware, &service, None, 262_144)?;
        assert_eq!(empty["spec"]["selector"], json!({}));
        let routed = service_desired(&middleware, &service, Some("api-green"), 262_144)?;
        assert_eq!(routed["spec"]["ports"], service.desired["spec"]["ports"]);
        assert_eq!(
            routed["spec"]["selector"],
            json!({"app":"api", "apsides.dev/middleware":"rollout", "apsides.dev/variant":"green"})
        );
        assert!(service_desired(&middleware, &service, Some("foreign"), 262_144).is_err());
        Ok(())
    }

    #[test]
    fn readiness_is_bound_to_uid_generation_and_updated_available_replicas() {
        let revision = format!("sha256:{}", "b".repeat(64));
        let evidence = AppliedVariant {
            uid: "uid-1",
            generation: 9,
            replicas: 1,
            revision: &revision,
        };
        let live = json!({"metadata":{"uid":"uid-1","generation":9},"spec":{"replicas":1,"template":{"metadata":{"annotations":{"apsides.dev/revision":revision}}}},
            "status":{"observedGeneration":9,"replicas":1,"updatedReplicas":1,"readyReplicas":1,"availableReplicas":1}});
        assert!(variant_ready(&live, &evidence));
        for (pointer, bad) in [
            ("/metadata/uid", json!("replacement")),
            ("/metadata/generation", json!(10)),
            ("/status/observedGeneration", json!(8)),
            ("/status/updatedReplicas", json!(0)),
            ("/status/availableReplicas", json!(0)),
        ] {
            let mut changed = live.clone();
            if let Some(value) = changed.pointer_mut(pointer) {
                *value = bad;
            }
            assert!(
                !variant_ready(&changed, &evidence),
                "accepted invalid readiness at {pointer}"
            );
        }
    }

    #[test]
    fn embedded_bundles_must_match_the_exact_middleware_catalog()
    -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>> {
        use sha2::{Digest, Sha256};
        let (mut middleware, _, _) = resources()?;
        middleware.bundle_sha256 = format!("{:x}", Sha256::digest(b"export default 1"));
        assert!(
            crate::verify_embedded_middlewares(
                &[middleware.clone()],
                &[("rollout", "export default 1")]
            )
            .is_ok()
        );
        assert!(crate::verify_embedded_middlewares(&[middleware.clone()], &[]).is_err());
        assert!(
            crate::verify_embedded_middlewares(&[middleware.clone()], &[("rollout", "changed")])
                .is_err()
        );
        assert!(
            crate::verify_embedded_middlewares(
                &[middleware.clone()],
                &[("foreign", "export default 1")]
            )
            .is_err()
        );
        assert!(
            crate::verify_embedded_middlewares(
                &[middleware],
                &[
                    ("rollout", "export default 1"),
                    ("rollout", "export default 1")
                ]
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn platform_and_engine_bind_the_same_runtime_context()
    -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let (mut middleware, _, _) = resources()?;
        middleware.service_reads.push("frontend".into());
        let binding = platform::RuntimeBinding {
            domain_id: "example".into(),
            cluster_binding: "cluster".into(),
            generation_id: "generation".into(),
            build_digest: format!("sha256:{}", "1".repeat(64)),
            ir_digest: format!("sha256:{}", "2".repeat(64)),
            policy_digest: format!("sha256:{}", "3".repeat(64)),
            capability_digest: format!("sha256:{}", "4".repeat(64)),
            service_account_name: "controller".into(),
            controller_image: format!("example.invalid/controller@sha256:{}", "5".repeat(64)),
            max_handler_heap_bytes: 0,
        };
        let identity = platform::middleware_run_identity(&binding, &middleware)?;
        let context: engine::MiddlewareContext =
            serde_json::from_value(platform::middleware_context_value(&middleware)?)?;
        assert_eq!(identity.config_digest, context.digest()?);
        assert_eq!(identity.desired_revision, context.variants[0].revision);
        Ok(())
    }
}
