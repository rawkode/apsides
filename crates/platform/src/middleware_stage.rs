//! Provisioning and generation handoff for middleware state Secrets.
use crate::middleware_store::{decode, read, replace, secret_object};
use crate::{
    MiddlewareState, NamespaceRegistry, PlatformClient, Result, RuntimeBinding, Versioned, invalid,
};
use k8s_openapi::api::core::v1::Secret;
use kube::{Api, api::PostParams};
use std::collections::BTreeMap;

impl PlatformClient {
    pub(crate) async fn stage_middleware_states(
        &self,
        registry: &mut Versioned<NamespaceRegistry>,
        transition: &str,
        binding: &RuntimeBinding,
    ) -> Result<BTreeMap<String, String>> {
        let stored = self.selected(registry, transition)?;
        if !stored.plan.request.next.compiled.ir.middlewares.is_empty()
            && stored.capacity.middleware_bytes < crate::MAX_MIDDLEWARE_STATE_BYTES as u64
        {
            return Err(invalid("middleware state capacity was not admitted"));
        }
        let previous = if stored.plan.request.previous.is_some() {
            Some(self.previous_writer(&stored)?)
        } else {
            None
        };
        let old_pins =
            previous.map_or_else(BTreeMap::new, |writer| writer.middleware_state_uids.clone());
        let declarations = stored.plan.request.next.compiled.ir.middlewares.clone();
        let api: Api<Secret> = Api::namespaced(self.client.clone(), &self.control_namespace);
        let mut pins = BTreeMap::new();
        for middleware in declarations {
            let name = crate::middleware_state_name(&binding.domain_id, &middleware.id)?;
            let key = format!("v1/Secret/{}/{name}", self.control_namespace);
            let current = self.selected(registry, transition)?;
            let recorded = current
                .staged_identity_uids
                .get(&key)
                .or_else(|| old_pins.get(&middleware.id));
            let actual = api
                .get_opt(&name)
                .await
                .map_err(|_| invalid("middleware state staging lookup failed"))?;
            let uid = match (actual, recorded) {
                (Some(secret), Some(uid)) => {
                    let observed = decode(&secret, &name, &self.control_namespace, uid)?;
                    if let Some(writer) = previous {
                        if old_pins.contains_key(&middleware.id)
                            && observed.value.binding == writer.runtime_binding
                        {
                            // Refuse before stopping the predecessor, then repeat after
                            // qualified quiescence to cover changes during staging.
                            successor_state(&observed.value, binding, &middleware)?;
                        } else if observed.value.binding == *binding {
                            observed.value.validate(binding, &middleware)?;
                        } else {
                            return Err(invalid("middleware staging state has unrelated binding"));
                        }
                    } else {
                        observed.value.validate(binding, &middleware)?;
                    }
                    uid.clone()
                }
                (None, None) => {
                    let state = MiddlewareState::initial(binding.clone(), &middleware)?;
                    state.validate(binding, &middleware)?;
                    let expected = secret_object(&name, &self.control_namespace, &state)?;
                    let actual = api
                        .create(&PostParams::default(), &expected)
                        .await
                        .map_err(|_| {
                            invalid("middleware state creation failed; outcome requires inspection")
                        })?;
                    let uid = actual
                        .metadata
                        .uid
                        .as_deref()
                        .filter(|uid| !uid.is_empty())
                        .ok_or_else(|| invalid("created middleware state UID missing"))?;
                    let observed = decode(&actual, &name, &self.control_namespace, uid)?;
                    if observed.value != state {
                        return Err(invalid("created middleware state was modified"));
                    }
                    observed.uid
                }
                _ => return Err(invalid("middleware state lacks matching recorded identity")),
            };
            if old_pins.get(&middleware.id).is_some_and(|old| old != &uid) {
                return Err(invalid("middleware state predecessor UID changed"));
            }
            if current.staged_identity_uids.get(&key) != Some(&uid) {
                let mut next = registry.value.clone();
                next.transitions
                    .get_mut(transition)
                    .ok_or_else(|| invalid("transition missing"))?
                    .staged_identity_uids
                    .insert(key, uid.clone());
                *registry = self.persist_registry(registry, &next).await?;
            }
            pins.insert(middleware.id.clone(), uid);
        }
        Ok(pins)
    }

    /// Called only from the already-qualified Quiesced upgrade activation path.
    pub(crate) async fn handoff_middleware_states(
        &self,
        registry: &Versioned<NamespaceRegistry>,
        transition: &str,
        binding: &RuntimeBinding,
    ) -> Result<BTreeMap<String, String>> {
        let stored = self.selected(registry, transition)?;
        if stored.record.phase != deploy::Phase::Quiesced {
            return Err(invalid(
                "middleware state handoff requires quiesced transition",
            ));
        }
        let previous = self.previous_writer(&stored)?;
        let mut pins = BTreeMap::new();
        for middleware in &stored.plan.request.next.compiled.ir.middlewares {
            let name = crate::middleware_state_name(&binding.domain_id, &middleware.id)?;
            let key = format!("v1/Secret/{}/{name}", self.control_namespace);
            let uid = stored
                .staged_identity_uids
                .get(&key)
                .ok_or_else(|| invalid("middleware state staged UID missing"))?;
            if previous
                .middleware_state_uids
                .get(&middleware.id)
                .is_some_and(|old| old != uid)
            {
                return Err(invalid("middleware state predecessor UID changed"));
            }
            let state = read(&self.client, &self.control_namespace, &name, uid).await?;
            if state.value.binding == *binding {
                state.value.validate(binding, middleware)?;
                if state.value.journal.is_some() || !state.value.applied.is_empty() {
                    return Err(invalid("new middleware state was used before activation"));
                }
            } else {
                if state.value.binding != previous.runtime_binding
                    || !previous.middleware_state_uids.contains_key(&middleware.id)
                {
                    return Err(invalid("middleware state handoff binding differs"));
                }
                let next = successor_state(&state.value, binding, middleware)?;
                replace(&self.client, &self.control_namespace, &name, &state, &next).await?;
            }
            pins.insert(middleware.id.clone(), uid.clone());
        }
        Ok(pins)
    }
}

/// Prior bundle/input digests remain opaque during handoff. The authenticated
/// Secret pin and predecessor binding supply state provenance; terminal journal
/// status supplies no writer-fencing evidence. Quiescence is established outside.
pub(crate) fn successor_state(
    previous: &MiddlewareState,
    binding: &RuntimeBinding,
    middleware: &compiler_core::Middleware,
) -> Result<MiddlewareState> {
    if previous.schema_version != crate::middleware_state::SCHEMA
        || previous.middleware_id != middleware.id
        || !crate::valid_digest(&previous.generation_desired_revision)
    {
        return Err(invalid("middleware predecessor state identity invalid"));
    }
    if let Some(bytes) = &previous.journal {
        let value =
            compiler_core::parse_bounded(bytes, workflow::MAX_JOURNAL_BYTES, "middleware journal")
                .map_err(|_| invalid("middleware predecessor journal invalid"))?;
        let identity: workflow::RunIdentity = serde_json::from_value(
            value
                .get("identity")
                .cloned()
                .ok_or_else(|| invalid("middleware predecessor journal identity missing"))?,
        )
        .map_err(|_| invalid("middleware predecessor journal identity invalid"))?;
        if identity.cluster_binding != previous.binding.cluster_binding
            || identity.domain_id != previous.binding.domain_id
            || identity.generation_id != previous.binding.generation_id
            || identity.middleware_id != middleware.id
            || identity.target_id != middleware.target.id
            || identity.desired_revision != previous.generation_desired_revision
        {
            return Err(invalid("middleware predecessor journal scope differs"));
        }
        let journal = workflow::Journal::from_bytes(bytes.as_bytes(), &identity)
            .map_err(|_| invalid("middleware predecessor journal invalid"))?;
        if journal.status() == workflow::RunStatus::Succeeded
            && previous.last_successful_revision.as_ref() != Some(&identity.desired_revision)
        {
            return Err(invalid("successful predecessor revision marker missing"));
        }
        if !matches!(
            journal.status(),
            workflow::RunStatus::Succeeded | workflow::RunStatus::Failed
        ) {
            return Err(invalid(
                "unresolved middleware workflow blocks generation handoff",
            ));
        }
    } else if !previous.applied.is_empty()
        || previous.last_successful_revision.as_ref() != Some(&previous.generation_desired_revision)
    {
        return Err(invalid(
            "middleware predecessor has not settled its desired revision",
        ));
    }
    let mut next = previous.clone();
    next.binding = binding.clone();
    next.generation_desired_revision = crate::middleware_desired_revision(middleware)?;
    next.journal = None;
    next.applied.clear();
    next.validate(binding, middleware)?;
    Ok(next)
}
