//! Validate the finite authority declared for user-authored middleware.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::{
    Error, Ir, MAX_EGRESS_HOSTS, MAX_EGRESS_ROWS, MAX_HANDLERS, MAX_MIDDLEWARE_CONTEXT_BYTES,
    MIDDLEWARE_LABEL, MIDDLEWARE_VARIANT_LABEL, Middleware, Resource, Result, canonical_bytes,
    validate::{dns_label, is_egress_host, is_js_identifier, object_name, require, source_valid},
};

fn has_reserved_labels(value: &Value) -> bool {
    [
        "/metadata/labels",
        "/spec/selector",
        "/spec/selector/matchLabels",
        "/spec/template/metadata/labels",
    ]
    .iter()
    .filter_map(|path| value.pointer(path).and_then(Value::as_object))
    .any(|labels| {
        labels.contains_key(MIDDLEWARE_LABEL) || labels.contains_key(MIDDLEWARE_VARIANT_LABEL)
    })
}

fn config_refs<'a>(value: &'a Value, refs: &mut BTreeSet<&'a str>) -> Result<()> {
    match value {
        Value::Object(object) if object.contains_key("$resource") => {
            require(object.len() == 1, "invalid middleware resource reference")?;
            let id = object["$resource"]
                .as_str()
                .ok_or_else(|| Error::Invalid("invalid middleware resource reference".into()))?;
            refs.insert(id);
        }
        Value::Object(object) if object.contains_key("$number") => {
            let bits = object["$number"].as_str().filter(|bits| {
                bits.len() == 16
                    && bits
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            });
            let number = bits
                .and_then(|bits| u64::from_str_radix(bits, 16).ok())
                .map(f64::from_bits);
            require(
                object.len() == 1
                    && number.is_some_and(|number| {
                        number.is_finite()
                            && (number.fract() != 0.0
                                || number.abs() > 9_007_199_254_740_991.0
                                || (number == 0.0 && number.is_sign_negative()))
                    }),
                "invalid middleware number encoding",
            )?;
        }
        Value::Object(object) => {
            for child in object.values() {
                config_refs(child, refs)?;
            }
        }
        Value::Array(array) => {
            for child in array {
                config_refs(child, refs)?;
            }
        }
        Value::Number(number) => {
            require(
                number
                    .as_i64()
                    .is_some_and(|value| value.unsigned_abs() <= 9_007_199_254_740_991)
                    || number
                        .as_u64()
                        .is_some_and(|value| value <= 9_007_199_254_740_991),
                "invalid middleware JSON number",
            )?;
        }
        _ => {}
    }
    Ok(())
}

fn expected_variant(target: &Resource, owner: &str, key: &str) -> Result<Resource> {
    let mut resource = target.clone();
    resource.id = format!("{}-{key}", target.id);
    resource.name = format!("{}-{key}", target.name);
    resource.middleware_owner = Some(owner.to_owned());
    resource.desired["metadata"]["name"] = Value::String(resource.name.clone());
    for path in [
        "/spec/selector/matchLabels",
        "/spec/template/metadata/labels",
    ] {
        let labels = resource
            .desired
            .pointer_mut(path)
            .and_then(Value::as_object_mut)
            .ok_or_else(|| Error::Invalid("middleware target must have explicit labels".into()))?;
        labels.insert(MIDDLEWARE_LABEL.into(), Value::String(owner.to_owned()));
        labels.insert(
            MIDDLEWARE_VARIANT_LABEL.into(),
            Value::String(key.to_owned()),
        );
    }
    Ok(resource)
}

fn service_selects_target(service: &Resource, target: &Resource) -> bool {
    let Some(selector) = service
        .desired
        .pointer("/spec/selector")
        .and_then(Value::as_object)
    else {
        return false;
    };
    let Some(labels) = target
        .desired
        .pointer("/spec/template/metadata/labels")
        .and_then(Value::as_object)
    else {
        return false;
    };
    !selector.is_empty()
        && selector
            .iter()
            .all(|(key, value)| labels.get(key) == Some(value))
}

fn deployment_selects_variant(deployment: &Resource, variant: &Resource) -> bool {
    let Some(selector) = deployment
        .desired
        .pointer("/spec/selector/matchLabels")
        .and_then(Value::as_object)
    else {
        return false;
    };
    let Some(labels) = variant
        .desired
        .pointer("/spec/template/metadata/labels")
        .and_then(Value::as_object)
    else {
        return false;
    };
    // Treat matchExpressions conservatively: an overlapping matchLabels
    // selector is rejected even if expressions might narrow it further.
    !selector.is_empty()
        && selector
            .iter()
            .all(|(key, value)| labels.get(key) == Some(value))
}

fn validate_variant_budget(ir: &Ir, middleware: &Middleware, variant: &Resource) -> Result<()> {
    let mut desired = variant.desired.clone();
    let metadata = desired
        .pointer_mut("/spec/template/metadata")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| Error::Invalid("middleware template metadata is invalid".into()))?;
    let annotations = metadata
        .entry("annotations")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .ok_or_else(|| Error::Invalid("middleware annotations are invalid".into()))?;
    annotations.insert(
        crate::REVISION_ANNOTATION.into(),
        Value::String(format!("sha256:{}", "a".repeat(64))),
    );
    if middleware
        .apply_fields
        .iter()
        .any(|field| field == "spec.replicas")
    {
        desired["spec"]["replicas"] = Value::from(10_000);
    }
    require(
        canonical_bytes(&desired)?.len() <= ir.domain.budgets.max_object_bytes,
        "middleware variant exceeds object byte budget after overrides",
    )
}

fn validate_context_budget(middleware: &Middleware) -> Result<()> {
    let revision = format!("sha256:{}", "a".repeat(64));
    let replicas = middleware
        .target
        .desired
        .pointer("/spec/replicas")
        .and_then(Value::as_u64)
        .unwrap_or(1);
    let variants: Vec<_> = middleware
        .variants
        .iter()
        .map(|variant| {
            serde_json::json!({
                "key":variant.key, "id":variant.resource,
                "name":format!("{}-{}", middleware.target.name, variant.key), "revision":revision,
            })
        })
        .collect();
    let context = serde_json::json!({
        "targetReplicas":replicas, "variants":variants,
        "serviceReads":middleware.service_reads, "services":middleware.services,
        "config":middleware.config, "egress":middleware.egress,
    });
    require(
        canonical_bytes(&context)?.len() <= MAX_MIDDLEWARE_CONTEXT_BYTES,
        "middleware context exceeds isolate byte budget",
    )
}

fn validate_service_budget(ir: &Ir, middleware: &Middleware, service: &Resource) -> Result<()> {
    let mut desired = service.desired.clone();
    let selector = desired
        .pointer_mut("/spec/selector")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| Error::Invalid("middleware Service selector is invalid".into()))?;
    let longest = middleware
        .variants
        .iter()
        .map(|variant| &variant.key)
        .max_by_key(|key| key.len())
        .ok_or_else(|| Error::Invalid("middleware lacks variants".into()))?;
    selector.insert(
        MIDDLEWARE_LABEL.into(),
        Value::String(middleware.id.clone()),
    );
    selector.insert(
        MIDDLEWARE_VARIANT_LABEL.into(),
        Value::String(longest.clone()),
    );
    require(
        canonical_bytes(&desired)?.len() <= ir.domain.budgets.max_object_bytes,
        "middleware Service exceeds object byte budget after routing",
    )
}

fn validate_shape<'a>(
    ir: &Ir,
    middleware: &'a Middleware,
    resources: &BTreeMap<String, &Resource>,
) -> Result<BTreeSet<&'a str>> {
    let target = &middleware.target;
    require(
        target.api_version == "apps/v1"
            && target.kind == "Deployment"
            && target.api_resource.is_none()
            && target.namespace == ir.domain.namespace
            && dns_label(&target.id, 63)
            && object_name(&target.name)
            && target.middleware_owner.is_none()
            && target.middleware_selector_owner.is_none()
            && !target.handler_output
            && !has_reserved_labels(&target.desired),
        format!("middleware {} has an invalid logical target", middleware.id),
    )?;
    require(
        source_valid(&target.source, &ir.provenance)
            && canonical_bytes(&target.desired)?.len() <= ir.domain.budgets.max_object_bytes,
        "middleware target source or size is invalid",
    )?;
    crate::schema::validate_resource(target)?;
    require(
        ir.provenance
            .inputs
            .iter()
            .any(|input| input.path == middleware.module)
            && is_js_identifier(&middleware.export)
            && middleware.bundle_sha256.len() == 64
            && middleware
                .bundle_sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            && source_valid(&middleware.source, &ir.provenance),
        format!(
            "middleware {} module, bundle or source is invalid",
            middleware.id
        ),
    )?;
    require(
        canonical_bytes(&middleware.config)?.len() <= ir.domain.budgets.max_object_bytes,
        "middleware config exceeds object byte budget",
    )?;
    let mut refs = BTreeSet::new();
    config_refs(&middleware.config, &mut refs)?;
    for id in &refs {
        require(
            resources.contains_key(*id),
            "unresolved middleware resource reference",
        )?;
    }
    require(
        !middleware.variants.is_empty() && middleware.variants.len() <= 16,
        "middleware must declare between one and sixteen variants",
    )?;
    let unique_fields: BTreeSet<_> = middleware.apply_fields.iter().collect();
    require(
        unique_fields.len() == middleware.apply_fields.len()
            && middleware
                .apply_fields
                .iter()
                .all(|field| field == "spec.replicas"),
        "middleware applyFields contains duplicate or unsupported fields",
    )?;
    let unique_egress: BTreeSet<_> = middleware.egress.iter().collect();
    require(
        unique_egress.len() == middleware.egress.len(),
        "duplicate middleware egress",
    )?;
    for host in &middleware.egress {
        require(
            is_egress_host(&host.host) && host.port > 0,
            "middleware egress requires a lowercase HTTPS DNS host and port",
        )?;
    }
    Ok(refs)
}

fn validate_resource_owners(
    ir: &Ir,
    variants: &BTreeSet<&str>,
    services: &BTreeSet<&str>,
) -> Result<()> {
    for resource in &ir.resources {
        require(
            resource.middleware_owner.is_none() || variants.contains(resource.id.as_str()),
            "resource has an undeclared middleware owner",
        )?;
        require(
            resource.middleware_selector_owner.is_none() || services.contains(resource.id.as_str()),
            "resource has an undeclared middleware selector owner",
        )?;
        require(
            resource.middleware_owner.is_none() || resource.middleware_selector_owner.is_none(),
            "resource cannot have both middleware ownership roles",
        )?;
        if resource.middleware_owner.is_none() {
            require(
                !has_reserved_labels(&resource.desired),
                "middleware labels are reserved",
            )?;
        }
    }
    require(
        !ir.reactions
            .iter()
            .any(|reaction| variants.contains(reaction.target.as_str())),
        "middleware variants cannot also be reaction targets",
    )
}

fn validate_variants<'a>(
    ir: &Ir,
    middleware: &'a Middleware,
    resources: &BTreeMap<String, &Resource>,
    variants: &mut BTreeSet<&'a str>,
) -> Result<()> {
    for variant in &middleware.variants {
        require(
            dns_label(&variant.key, 63),
            "invalid middleware variant key",
        )?;
        let expected = expected_variant(&middleware.target, &middleware.id, &variant.key)?;
        require(
            dns_label(&expected.id, 63)
                && dns_label(&expected.name, 63)
                && variant.resource == expected.id
                && variants.insert(variant.resource.as_str())
                && resources
                    .get(&variant.resource)
                    .is_some_and(|resource| **resource == expected),
            format!(
                "middleware {} variant differs from its logical target",
                middleware.id
            ),
        )?;
        validate_variant_budget(ir, middleware, &expected)?;
        require(
            !ir.resources.iter().any(|other| {
                other.kind == "Deployment"
                    && other.id != expected.id
                    && deployment_selects_variant(other, &expected)
            }),
            "a managed Deployment selector overlaps a middleware variant",
        )?;
    }
    Ok(())
}

fn validate_services<'a>(
    ir: &Ir,
    middleware: &'a Middleware,
    resources: &BTreeMap<String, &Resource>,
    refs: &BTreeSet<&str>,
    services: &mut BTreeSet<&'a str>,
) -> Result<()> {
    let mut service_reads = BTreeSet::new();
    for service_id in &middleware.service_reads {
        let service = resources.get(service_id).ok_or_else(|| {
            Error::Invalid("middleware Service read is not a managed resource".into())
        })?;
        require(
            service.kind == "Service"
                && service.api_version == "v1"
                && service.namespace == middleware.target.namespace
                && refs.contains(service_id.as_str())
                && service_reads.insert(service_id.as_str()),
            "middleware Service read is invalid, unreferenced, or duplicated",
        )?;
    }
    for service_id in &middleware.services {
        let service = resources
            .get(service_id)
            .ok_or_else(|| Error::Invalid("middleware Service is not a managed resource".into()))?;
        require(
            service.kind == "Service"
                && service.api_version == "v1"
                && service.middleware_selector_owner.as_deref() == Some(&middleware.id)
                && service_selects_target(service, &middleware.target)
                && service_reads.contains(service_id.as_str())
                && services.insert(service_id.as_str()),
            "middleware Service is invalid, unreferenced, or already controlled",
        )?;
        validate_service_budget(ir, middleware, service)?;
    }
    require(
        !ir.resources.iter().any(|other| {
            other.kind == "Service"
                && other.middleware_selector_owner.as_deref() != Some(&middleware.id)
                && service_selects_target(other, &middleware.target)
        }),
        "a managed Service can route to a middleware variant without its routing owner",
    )
}

pub(crate) fn validate_middlewares(ir: &Ir, resources: &BTreeMap<String, &Resource>) -> Result<()> {
    require(
        ir.middlewares.len() <= MAX_HANDLERS
            && ir.middlewares.len() + ir.handlers.len() <= ir.domain.budgets.max_queue_depth,
        "domain exceeds middleware or queue budget",
    )?;
    let mut ids = BTreeSet::new();
    let mut targets = BTreeSet::new();
    let mut target_ids = BTreeSet::new();
    let mut variants = BTreeSet::new();
    let mut services = BTreeSet::new();
    let mut egress_hosts: BTreeSet<_> = ir
        .handlers
        .iter()
        .flat_map(|handler| handler.egress.iter().map(|row| row.host.as_str()))
        .collect();
    let mut egress_rows: usize = ir.handlers.iter().map(|handler| handler.egress.len()).sum();

    for middleware in &ir.middlewares {
        let target = &middleware.target;
        require(
            dns_label(&middleware.id, 63)
                && ids.insert(middleware.id.as_str())
                && !ir
                    .handlers
                    .iter()
                    .any(|handler| handler.id == middleware.id),
            "invalid or duplicate middleware id",
        )?;
        let refs = validate_shape(ir, middleware, resources)?;
        validate_context_budget(middleware)?;
        require(
            !resources.contains_key(&target.id)
                && target_ids.insert(target.id.as_str())
                && targets.insert((target.namespace.as_str(), target.name.as_str()))
                && !ir.resources.iter().any(|resource| {
                    resource.kind == "Deployment"
                        && resource.namespace == target.namespace
                        && resource.name == target.name
                }),
            "middleware logical target overlaps a managed resource",
        )?;
        validate_variants(ir, middleware, resources, &mut variants)?;
        validate_services(ir, middleware, resources, &refs, &mut services)?;
        for host in &middleware.egress {
            egress_hosts.insert(host.host.as_str());
        }
        egress_rows += middleware.egress.len();
    }
    require(
        egress_hosts.len() <= MAX_EGRESS_HOSTS && egress_rows <= MAX_EGRESS_ROWS,
        "domain exceeds middleware and handler egress budget",
    )?;
    validate_resource_owners(ir, &variants, &services)
}
