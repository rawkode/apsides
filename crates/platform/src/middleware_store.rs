use crate::{
    MiddlewareState, Result, RuntimeAuthority, RuntimeBinding, VerifiedActivation, Versioned,
    invalid,
};
use compiler_core::{CompiledPlan, Middleware, canonical_bytes};
use k8s_openapi::{ByteString, api::core::v1::Secret};
use kube::{Api, Client, api::PostParams};
use std::collections::BTreeMap;

pub(crate) const DATA_KEY: &str = "state.json";

pub(crate) fn middleware<'a>(plan: &'a CompiledPlan, id: &str) -> Result<&'a Middleware> {
    plan.ir
        .middlewares
        .iter()
        .find(|middleware| middleware.id == id)
        .ok_or_else(|| invalid("undeclared middleware state access"))
}

pub(crate) fn secret_object(
    name: &str,
    namespace: &str,
    state: &MiddlewareState,
) -> Result<Secret> {
    let bytes = canonical_bytes(state)?;
    if bytes.len() > crate::MAX_MIDDLEWARE_STATE_BYTES {
        return Err(invalid("middleware state byte limit exceeded"));
    }
    Ok(Secret {
        metadata: kube::api::ObjectMeta {
            name: Some(name.into()),
            namespace: Some(namespace.into()),
            ..Default::default()
        },
        type_: Some("Opaque".into()),
        data: Some(BTreeMap::from([(DATA_KEY.into(), ByteString(bytes))])),
        ..Default::default()
    })
}

pub(crate) fn decode(
    secret: &Secret,
    name: &str,
    namespace: &str,
    expected_uid: &str,
) -> Result<Versioned<MiddlewareState>> {
    let uid = secret
        .metadata
        .uid
        .as_deref()
        .filter(|uid| !uid.is_empty())
        .ok_or_else(|| invalid("middleware state UID missing"))?;
    let version = secret
        .metadata
        .resource_version
        .as_deref()
        .filter(|version| !version.is_empty() && *version != "0")
        .ok_or_else(|| invalid("middleware state version missing"))?;
    crate::control_capacity::validate_runtime_control_metadata(uid, version)?;
    if uid != expected_uid
        || secret.metadata.name.as_deref() != Some(name)
        || secret.metadata.namespace.as_deref() != Some(namespace)
        || secret.metadata.deletion_timestamp.is_some()
        || secret.immutable == Some(true)
        || secret.type_.as_deref() != Some("Opaque")
    {
        return Err(invalid("middleware state Secret identity invalid"));
    }
    let data = secret
        .data
        .as_ref()
        .filter(|data| data.len() == 1)
        .and_then(|data| data.get(DATA_KEY))
        .ok_or_else(|| invalid("middleware state Secret data invalid"))?;
    if data.0.len() > crate::MAX_MIDDLEWARE_STATE_BYTES {
        return Err(invalid("middleware state byte limit exceeded"));
    }
    let text =
        std::str::from_utf8(&data.0).map_err(|_| invalid("middleware state encoding invalid"))?;
    let value =
        compiler_core::parse_bounded(text, crate::MAX_MIDDLEWARE_STATE_BYTES, "middleware state")
            .map_err(|_| invalid("middleware state encoding invalid"))?;
    let state =
        serde_json::from_value(value).map_err(|_| invalid("middleware state schema invalid"))?;
    Ok(Versioned {
        value: state,
        uid: uid.into(),
        resource_version: version.into(),
    })
}

pub(crate) async fn read(
    client: &Client,
    namespace: &str,
    name: &str,
    uid: &str,
) -> Result<Versioned<MiddlewareState>> {
    let api: Api<Secret> = Api::namespaced(client.clone(), namespace);
    let secret = api
        .get(name)
        .await
        .map_err(|_| invalid("middleware state read failed"))?;
    decode(&secret, name, namespace, uid)
}

pub(crate) async fn replace(
    client: &Client,
    namespace: &str,
    name: &str,
    previous: &Versioned<MiddlewareState>,
    next: &MiddlewareState,
) -> Result<Versioned<MiddlewareState>> {
    let api: Api<Secret> = Api::namespaced(client.clone(), namespace);
    let mut secret = secret_object(name, namespace, next)?;
    secret.metadata.uid = Some(previous.uid.clone());
    secret.metadata.resource_version = Some(previous.resource_version.clone());
    let updated = api
        .replace(name, &PostParams::default(), &secret)
        .await
        .map_err(|_| invalid("middleware state CAS failed; outcome requires reread"))?;
    let state = decode(&updated, name, namespace, &previous.uid)?;
    if state.value != *next {
        return Err(invalid("middleware state CAS response differs"));
    }
    Ok(state)
}

pub(crate) fn validate_pins(plan: &CompiledPlan, pins: &BTreeMap<String, String>) -> Result<()> {
    if pins.len() != plan.ir.middlewares.len()
        || plan.ir.middlewares.iter().any(|middleware| {
            pins.get(&middleware.id)
                .is_none_or(|uid| uid.is_empty() || uid.len() > 128)
        })
    {
        return Err(invalid(
            "activation middleware state UID catalog differs from the plan",
        ));
    }
    Ok(())
}

impl RuntimeAuthority {
    /// Read only the preprovisioned Secret pinned by current verified activation.
    /// # Errors
    /// Rejects unavailable authority, undeclared access, UID replacement and invalid state.
    pub async fn read_middleware_state(
        &self,
        plan: &CompiledPlan,
        id: &str,
    ) -> Result<Versioned<MiddlewareState>> {
        let declared = middleware(plan, id)?;
        let authority = self.verify(plan).await?;
        validate_pins(plan, &authority.state().middleware_state_uids)?;
        let uid = authority
            .state()
            .middleware_state_uids
            .get(id)
            .ok_or_else(|| invalid("middleware state UID missing from activation"))?;
        let name = crate::middleware_state_name(&self.binding.domain_id, id)?;
        let state = read(&self.client, &self.control_namespace, &name, uid).await?;
        state.value.validate(&self.binding, declared)?;
        Ok(state)
    }

    /// Atomically checkpoint the journal, selector overlays, apply receipts and success revision.
    /// # Errors
    /// Rejects stale activation, journal rollback, invalid scope and UID/version CAS races.
    pub async fn publish_middleware_state(
        &self,
        plan: &CompiledPlan,
        authority: &VerifiedActivation,
        previous: &Versioned<MiddlewareState>,
        next: MiddlewareState,
    ) -> Result<Versioned<MiddlewareState>> {
        let declared = middleware(plan, &next.middleware_id)?;
        previous.value.validate(&self.binding, declared)?;
        next.validate(&self.binding, declared)?;
        next.validate_success_change(&previous.value, declared)?;
        validate_journal_progress(&self.binding, declared, &previous.value, &next)?;
        let current = self.verify(plan).await?;
        validate_pins(plan, &current.state().middleware_state_uids)?;
        if current.uid() != authority.uid()
            || current.resource_version() != authority.resource_version()
            || current
                .state()
                .middleware_state_uids
                .get(&next.middleware_id)
                != Some(&previous.uid)
        {
            return Err(invalid("middleware checkpoint activation or UID changed"));
        }
        let name = crate::middleware_state_name(&self.binding.domain_id, &next.middleware_id)?;
        replace(
            &self.client,
            &self.control_namespace,
            &name,
            previous,
            &next,
        )
        .await
    }
}

pub(crate) fn validate_journal_progress(
    binding: &RuntimeBinding,
    middleware: &Middleware,
    previous: &MiddlewareState,
    next: &MiddlewareState,
) -> Result<()> {
    let identity = crate::middleware_run_identity(binding, middleware)?;
    let parse = |value: &str| {
        workflow::Journal::from_bytes(value.as_bytes(), &identity)
            .map_err(|_| invalid("middleware workflow journal is invalid"))
    };
    match (&previous.journal, &next.journal) {
        (None, None) if previous == next => Ok(()),
        (None, Some(journal))
            if parse(journal)?.revision() == 0
                && previous.selectors == next.selectors
                && next.applied.is_empty() =>
        {
            Ok(())
        }
        (Some(before), Some(after)) => {
            let old = parse(before)?;
            let new = parse(after)?;
            new.validate_successor(&old)
                .map_err(|_| invalid("middleware journal checkpoint is not a valid successor"))?;
            validate_effect_deltas(
                middleware,
                previous,
                next,
                new.completed_call_from(&old)
                    .map_err(|_| invalid("middleware journal completion is invalid"))?,
            )?;
            Ok(())
        }
        _ => Err(invalid("middleware journal cannot be reset or dropped")),
    }
}

fn validate_effect_deltas(
    middleware: &Middleware,
    previous: &MiddlewareState,
    next: &MiddlewareState,
    completion: Option<workflow::CompletedCall>,
) -> Result<()> {
    validate_completion_receipt(middleware, next, completion.as_ref())?;
    if previous.selectors == next.selectors && previous.applied == next.applied {
        return Ok(());
    }
    let completed = completion
        .filter(|call| matches!(call.outcome, workflow::EffectOutcome::Success(_)))
        .ok_or_else(|| {
            invalid("middleware evidence mutation requires a successful completed call")
        })?;
    let matches = |name: &str, args: serde_json::Value| -> Result<bool> {
        completed
            .matches(name, &canonical_bytes(&args)?)
            .map_err(|_| invalid("middleware completion arguments invalid"))
    };
    if previous.selectors != next.selectors {
        if previous.applied != next.applied {
            return Err(invalid("route completion cannot change apply evidence"));
        }
        let changed: Vec<_> = next
            .selectors
            .iter()
            .filter(|selector| {
                previous
                    .selectors
                    .iter()
                    .find(|old| old.service_id == selector.service_id)
                    != Some(*selector)
            })
            .collect();
        let [selector] = changed.as_slice() else {
            return Err(invalid("route completion must change exactly one Service"));
        };
        let target = selector
            .target_resource_id
            .as_ref()
            .ok_or_else(|| invalid("route completion cannot restore bootstrap"))?;
        if !matches(
            "service.route",
            serde_json::json!({"op":"serviceRoute","serviceId":selector.service_id,"variantId":target}),
        )? {
            return Err(invalid("route overlay differs from completed operation"));
        }
        return Ok(());
    }
    let changed: Vec<_> = next
        .applied
        .iter()
        .filter(|item| {
            previous
                .applied
                .iter()
                .find(|old| old.variant_id == item.variant_id)
                != Some(*item)
        })
        .collect();
    let [applied] = changed.as_slice() else {
        return Err(invalid(
            "apply completion must change exactly one variant receipt",
        ));
    };
    if previous.applied.iter().any(|old| {
        !next
            .applied
            .iter()
            .any(|item| item.variant_id == old.variant_id)
    }) {
        return Err(invalid(
            "apply completion cannot discard other variant receipts",
        ));
    }
    if !matches_apply(&completed, middleware, applied)? {
        return Err(invalid("apply receipt differs from completed operation"));
    }
    Ok(())
}

fn validate_completion_receipt(
    middleware: &Middleware,
    next: &MiddlewareState,
    completion: Option<&workflow::CompletedCall>,
) -> Result<()> {
    if let Some(call) = completion
        && call.name == "variant.apply"
        && let workflow::EffectOutcome::Success(bytes) = &call.outcome
    {
        let text =
            std::str::from_utf8(bytes).map_err(|_| invalid("apply receipt encoding invalid"))?;
        let mut value =
            compiler_core::parse_bounded(text, workflow::MAX_RESULT_BYTES, "apply receipt")
                .map_err(|_| invalid("apply receipt encoding invalid"))?;
        let object = value
            .as_object_mut()
            .ok_or_else(|| invalid("apply receipt shape invalid"))?;
        if object.remove("type") != Some(serde_json::Value::String("applied".into())) {
            return Err(invalid("apply completion requires an applied receipt"));
        }
        let receipt: crate::MiddlewareApplied =
            serde_json::from_value(value).map_err(|_| invalid("apply receipt shape invalid"))?;
        if next
            .applied
            .iter()
            .find(|item| item.variant_id == receipt.variant_id)
            != Some(&receipt)
        {
            return Err(invalid("applied state differs from journaled receipt"));
        }
        if !matches_apply(call, middleware, &receipt)? {
            return Err(invalid(
                "journaled apply receipt differs from operation arguments",
            ));
        }
    }
    if let Some(call) = completion
        && call.name == "service.route"
        && let workflow::EffectOutcome::Success(bytes) = &call.outcome
    {
        if *bytes != canonical_bytes(&serde_json::json!({"type":"unit"}))? {
            return Err(invalid("route completion result invalid"));
        }
        let mut matched = false;
        for selector in &next.selectors {
            if let Some(target) = &selector.target_resource_id {
                matched |= call.matches("service.route", &canonical_bytes(&serde_json::json!({"op":"serviceRoute","serviceId":selector.service_id,"variantId":target}))?)
                    .map_err(|_| invalid("route completion arguments invalid"))?;
            }
        }
        if !matched {
            return Err(invalid("route completion has no matching overlay"));
        }
    }
    Ok(())
}

fn matches_apply(
    call: &workflow::CompletedCall,
    middleware: &Middleware,
    applied: &crate::MiddlewareApplied,
) -> Result<bool> {
    let explicit = serde_json::json!({"op":"apply","variantId":applied.variant_id,"replicas":applied.replicas});
    let default = middleware
        .target
        .desired
        .pointer("/spec/replicas")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(1);
    let inherited =
        serde_json::json!({"op":"apply","variantId":applied.variant_id,"replicas":null});
    let matches = |args: serde_json::Value| {
        call.matches("variant.apply", &canonical_bytes(&args)?)
            .map_err(|_| invalid("apply completion arguments invalid"))
    };
    Ok(matches(explicit)? || (u64::from(applied.replicas) == default && matches(inherited)?))
}
