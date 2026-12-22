use crate::{
    NamespaceRegistry, PlatformClient, Result, Versioned, invalid, removal::removal_role_name,
};
use deploy::{Phase, plan_transition};
use kube::{
    Api,
    api::{ApiResource, DeleteParams, DynamicObject, PostParams, Preconditions},
    core::GroupVersionKind,
};
use serde_json::{Value, json};

impl PlatformClient {
    #[cfg(feature = "deployer")]
    pub(crate) async fn verify_runtime_identity(
        &self,
        stored: &crate::transition_session::ResolvedStoredTransition,
    ) -> Result<()> {
        let name = &stored.plan.generation_reservation.service_account_name;
        for (api_version, kind, namespace, desired) in
            identity_resources(stored, &self.control_namespace)?
        {
            let (group, version) = api_version.split_once('/').unwrap_or(("", api_version));
            let ar = ApiResource::from_gvk(&GroupVersionKind::gvk(group, version, kind));
            let api: Api<DynamicObject> = crate::scoped_api(&self.client, &namespace, &ar);
            let actual = api.get(name).await?;
            let expected: DynamicObject = serde_json::from_value(desired)?;
            let key = format!("{api_version}/{kind}/{namespace}/{name}");
            if stored.staged_identity_uids.get(&key) != actual.metadata.uid.as_ref()
                || actual.metadata.uid.is_none()
                || actual.metadata.deletion_timestamp.is_some()
                || actual.data != expected.data
                || actual.metadata.annotations != expected.metadata.annotations
            {
                return Err(invalid(
                    "staged credential identity or exact capability content changed",
                ));
            }
        }
        Ok(())
    }
    /// Provision a generation's distinct `ServiceAccount` and exact derived Role/
    /// `RoleBindings`. This starts no controller or proxy process. Each created UID
    /// is persisted before the next object; retries recognize only recorded UIDs.
    /// # Errors
    /// Rejects stale executor authority, policy drift and unrecorded existing
    /// control objects. A crash between create and UID persistence needs explicit
    /// platform recovery of that object; there is no blind adoption.
    pub async fn stage_runtime_identity(
        &self,
        transition_id: &str,
        executor_id: &str,
    ) -> Result<Versioned<NamespaceRegistry>> {
        let mut registry = self.load_registry().await?;
        let stored = self.selected(&registry, transition_id)?;
        if stored.record.executor_id != executor_id
            || stored.record.phase != Phase::Planned
            || plan_transition(&stored.plan.request)? != *stored.plan
        {
            return Err(invalid(
                "identity staging requires the owning Planned transition",
            ));
        }
        deploy::require_event_capacity(&stored.plan, &stored.record)?;
        let domain = &stored.plan.request.next.compiled.ir.domain;
        let policy = self.load_policy(&domain.id).await?;
        if policy.value.runtime_ceiling != stored.plan.request.runtime_ceiling
            || policy.value.cleanup_ceiling != stored.plan.request.cleanup_ceiling
        {
            return Err(invalid(
                "platform ceiling changed since transition reservation",
            ));
        }
        let name = &stored.plan.generation_reservation.service_account_name;
        let resources = identity_resources(&stored, &self.control_namespace)?;
        for (api_version, kind, namespace, desired) in resources {
            let (group, version) = api_version.split_once('/').unwrap_or(("", api_version));
            let ar = ApiResource::from_gvk(&GroupVersionKind::gvk(group, version, kind));
            let api: Api<DynamicObject> = crate::scoped_api(&self.client, &namespace, &ar);
            let key = format!("{api_version}/{kind}/{namespace}/{name}");
            let expected: DynamicObject = serde_json::from_value(desired)?;
            let known_uid = registry
                .value
                .transition(transition_id)?
                .staged_identity_uids
                .get(&key);
            let existing = api.get_opt(name).await?;
            let actual = match (existing, known_uid) {
                (Some(object), Some(uid))
                    if object.metadata.uid.as_ref() == Some(uid)
                        && object.metadata.deletion_timestamp.is_none()
                        && object.data == expected.data
                        && object.metadata.annotations == expected.metadata.annotations =>
                {
                    object
                }
                (None, None) => api.create(&PostParams::default(), &expected).await?,
                _ => {
                    return Err(invalid(
                        "staged identity exists without matching recorded UID/content; platform recovery required",
                    ));
                }
            };
            let uid = actual
                .metadata
                .uid
                .filter(|uid| !uid.is_empty())
                .ok_or_else(|| invalid("created identity omitted UID"))?;
            if known_uid.is_some() {
                continue;
            }
            let mut next = registry.value.clone();
            next.transitions
                .get_mut(transition_id)
                .ok_or_else(|| invalid("transition disappeared"))?
                .staged_identity_uids
                .insert(key, uid);
            registry = self.persist_registry(&registry, &next).await?;
        }
        Ok(registry)
    }
}

impl PlatformClient {
    /// Let the new generation's controller delete the objects this transition
    /// removes, and nothing else. The names belong to this generation alone, so
    /// an object already there must be this one exactly.
    pub(crate) async fn grant_removal_access(
        &self,
        stored: &crate::transition_session::ResolvedStoredTransition,
    ) -> Result<()> {
        for (kind, namespace, desired) in removal_roles(stored, &self.control_namespace) {
            let (api, name) = self.removal_role_api(stored, kind, &namespace);
            let expected: DynamicObject = serde_json::from_value(desired)?;
            let actual = match api.get_opt(&name).await? {
                Some(object) => object,
                None => api.create(&PostParams::default(), &expected).await?,
            };
            if actual.data != expected.data
                || actual.metadata.annotations != expected.metadata.annotations
                || actual.metadata.deletion_timestamp.is_some()
            {
                return Err(invalid("removal access differs from the approved plan"));
            }
        }
        Ok(())
    }

    /// Unbind the removal Role. The Role itself stays, like the runtime Roles
    /// of a retired generation, and grants nothing without its binding.
    pub(crate) async fn revoke_removal_access(
        &self,
        stored: &crate::transition_session::ResolvedStoredTransition,
    ) -> Result<()> {
        for (kind, namespace, desired) in removal_roles(stored, &self.control_namespace) {
            if !kind.ends_with("Binding") {
                continue;
            }
            let (api, name) = self.removal_role_api(stored, kind, &namespace);
            let expected: DynamicObject = serde_json::from_value(desired)?;
            let Some(object) = api.get_opt(&name).await? else {
                continue;
            };
            if object.data != expected.data
                || object.metadata.annotations != expected.metadata.annotations
            {
                return Err(invalid("removal access differs from the approved plan"));
            }
            let params = DeleteParams {
                preconditions: Some(Preconditions {
                    uid: object.metadata.uid,
                    resource_version: object.metadata.resource_version,
                }),
                ..Default::default()
            };
            api.delete(&name, &params).await?;
            if api.get_opt(&name).await?.is_some() {
                return Err(crate::pending("removal access withdrawal pending"));
            }
        }
        Ok(())
    }

    fn removal_role_api(
        &self,
        stored: &crate::transition_session::ResolvedStoredTransition,
        kind: &str,
        namespace: &str,
    ) -> (Api<DynamicObject>, String) {
        let ar = ApiResource::from_gvk(&GroupVersionKind::gvk(
            "rbac.authorization.k8s.io",
            "v1",
            kind,
        ));
        (
            crate::scoped_api(&self.client, namespace, &ar),
            removal_role_name(&stored.plan.generation_reservation.service_account_name),
        )
    }
}

fn removal_roles(
    stored: &crate::transition_session::ResolvedStoredTransition,
    control_namespace: &str,
) -> Vec<(&'static str, String, Value)> {
    let account = &stored.plan.generation_reservation.service_account_name;
    role_objects(
        &removal_role_name(account),
        account,
        control_namespace,
        &transition_annotations(stored),
        &stored.plan.cleanup_capabilities,
    )
    .into_iter()
    .map(|(_, kind, namespace, desired)| (kind, namespace, desired))
    .collect()
}

fn transition_annotations(stored: &crate::transition_session::ResolvedStoredTransition) -> Value {
    json!({"apsides.dev/transition": stored.plan.request.transition_id,
        "apsides.dev/generation": stored.plan.request.next.generation_id,
        "apsides.dev/plan-digest": stored.plan.plan_digest})
}

fn identity_resources(
    stored: &crate::transition_session::ResolvedStoredTransition,
    control_namespace: &str,
) -> Result<Vec<(&'static str, &'static str, String, Value)>> {
    let name = &stored.plan.generation_reservation.service_account_name;
    let annotations = transition_annotations(stored);
    let mut resources = vec![(
        "v1",
        "ServiceAccount",
        control_namespace.to_owned(),
        json!({
            "apiVersion":"v1","kind":"ServiceAccount","metadata":{"name":name,"namespace":control_namespace,"annotations":annotations},
            "automountServiceAccountToken":false
        }),
    )];
    for capability in &stored.plan.request.next.compiled.capabilities {
        if crate::platform_authority_namespace(&capability.namespace) {
            return Err(invalid(
                "a controller may not hold access in a platform authority namespace",
            ));
        }
    }
    resources.extend(role_objects(
        name,
        name,
        control_namespace,
        &annotations,
        &stored.plan.request.next.compiled.capabilities,
    ));
    Ok(resources)
}

/// A Role and its binding to `account` in every namespace `capabilities` reach,
/// or a `ClusterRole` and binding for cluster-wide access.
fn role_objects(
    name: &str,
    account: &str,
    control_namespace: &str,
    annotations: &Value,
    capabilities: &[compiler_core::Capability],
) -> Vec<(&'static str, &'static str, String, Value)> {
    let mut resources = Vec::new();
    for (namespace, rules) in compiler_core::rbac_rules(capabilities) {
        let mut metadata = json!({"name":name,"annotations":annotations});
        let (role, binding) = if namespace.is_empty() {
            ("ClusterRole", "ClusterRoleBinding")
        } else {
            metadata["namespace"] = json!(namespace);
            ("Role", "RoleBinding")
        };
        resources.push(("rbac.authorization.k8s.io/v1", role, namespace.into(), json!({
            "apiVersion":"rbac.authorization.k8s.io/v1","kind":role,"metadata":metadata,"rules":rules
        })));
        resources.push((
            "rbac.authorization.k8s.io/v1",
            binding,
            namespace.into(),
            json!({
                "apiVersion":"rbac.authorization.k8s.io/v1","kind":binding,"metadata":metadata,
                "roleRef":{"apiGroup":"rbac.authorization.k8s.io","kind":role,"name":name},
                "subjects":[{"kind":"ServiceAccount","name":account,"namespace":control_namespace}]
            }),
        ));
    }
    resources
}
