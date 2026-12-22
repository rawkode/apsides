//! Deleting objects a program no longer declares.
//!
//! The deployment job decides what may go: it names each object, with the UID
//! it protects, in the activation, and grants the controller a separate Role
//! that lasts only until the transition commits. The controller deletes. The
//! job then checks for itself that the objects are gone.

use crate::{
    ActivationState, ApprovedRemoval, PolicyState, Result, RuntimeAuthority, VerifiedActivation,
    invalid,
};
use compiler_core::CompiledPlan;
use deploy::{ClaimState, ResourceIdentity};
use kube::{
    Api,
    api::{ApiResource, DeleteParams, DynamicObject, Preconditions},
    core::GroupVersionKind,
};
use std::collections::BTreeSet;

/// The Role that lets a new generation delete what it no longer declares.
pub(crate) fn removal_role_name(service_account: &str) -> String {
    format!("{service_account}-removals")
}

/// Check the removals the activation approves against this controller's own
/// plan and the separate cleanup ceiling.
pub(crate) fn verify_removals(
    plan: &CompiledPlan,
    activation: &ActivationState,
    policy: &PolicyState,
) -> Result<()> {
    if activation.approved_removals.is_empty() {
        return Ok(());
    }
    let mut kept = plan
        .ir
        .resources
        .iter()
        .map(crate::runtime::resource_identity)
        .collect::<Result<BTreeSet<_>>>()?;
    let ceiling = &policy.cleanup_ceiling;
    let domain = &plan.ir.domain;
    if ceiling.policy_ref != domain.policy_ref
        || ceiling.domain_id != domain.id
        || ceiling.cluster_binding != domain.cluster_binding
        || ceiling.workload_namespace != domain.namespace
        || ceiling.control_namespace != domain.control_namespace
    {
        return Err(invalid("cleanup ceiling belongs to another domain"));
    }
    for removal in &activation.approved_removals {
        let claim = &removal.claim;
        if !kept.insert(claim.identity.clone())
            || claim.domain_id != activation.binding.domain_id
            || claim.state != ClaimState::Releasing
            || claim.generation_id == activation.binding.generation_id
            || claim
                .uid
                .as_ref()
                .is_none_or(|uid| uid.is_empty() || uid.len() > 128)
            || !deploy::removal_allowed(&claim.identity, ceiling)
        {
            return Err(invalid(
                "approved removal is still declared, unprotected or outside the cleanup ceiling",
            ));
        }
    }
    Ok(())
}

impl RuntimeAuthority {
    /// Read the object an approved removal names, or `None` once it is gone.
    /// # Errors
    /// Rejects a replacement object and one this domain does not own.
    pub async fn removal_target(&self, removal: &ApprovedRemoval) -> Result<Option<DynamicObject>> {
        let identity = &removal.claim.identity;
        let api = metadata_api(self.client(), identity, &removal.api_version, &removal.kind)?;
        let Some(live) = api.get_opt(&identity.name).await? else {
            return Ok(None);
        };
        if live.metadata.uid != removal.claim.uid {
            return Err(deploy::Error::CleanupUidMismatch.into());
        }
        owned_metadata_uid(
            &live,
            identity,
            &removal.api_version,
            &removal.claim.domain_id,
        )?;
        Ok(Some(live))
    }

    /// Delete exactly the object `removal_target` returned. Finalizers are
    /// left to their owners, so the object can outlive this call.
    /// # Errors
    /// Rejects a removal the current activation no longer approves, and an
    /// object that changed since it was read.
    pub async fn remove(
        &self,
        plan: &CompiledPlan,
        removal: &ApprovedRemoval,
        live: &DynamicObject,
    ) -> Result<()> {
        let current: VerifiedActivation = self.verify(plan).await?;
        if !current.state().approved_removals.contains(removal)
            || live.metadata.uid != removal.claim.uid
        {
            return Err(invalid("removal is no longer approved"));
        }
        let identity = &removal.claim.identity;
        let api = metadata_api(self.client(), identity, &removal.api_version, &removal.kind)?;
        let params = DeleteParams {
            preconditions: Some(Preconditions {
                uid: live.metadata.uid.clone(),
                resource_version: live.metadata.resource_version.clone(),
            }),
            ..Default::default()
        };
        api.delete(&identity.name, &params).await?;
        Ok(())
    }
}

pub(crate) fn metadata_api(
    client: &kube::Client,
    identity: &ResourceIdentity,
    api_version: &str,
    kind: &str,
) -> Result<Api<DynamicObject>> {
    let resolved = compiler_core::resolve_api(
        api_version,
        kind,
        &identity.api_group,
        &identity.resource,
        compiler_core::ApiResourceScope::of_namespace(&identity.namespace),
    )
    .map_err(|_| invalid("unsupported cleanup API identity"))?;
    let ar = ApiResource::from_gvk_with_plural(
        &GroupVersionKind::gvk(&resolved.api_group, &resolved.version, &resolved.kind),
        &resolved.plural,
    );
    Ok(crate::scoped_api(client, &identity.namespace, &ar))
}

pub(crate) fn owned_metadata_uid(
    object: &DynamicObject,
    identity: &ResourceIdentity,
    api_version: &str,
    domain: &str,
) -> Result<String> {
    let manager = format!("apsides-{domain}");
    let entries: Vec<_> = object
        .metadata
        .managed_fields
        .iter()
        .flatten()
        .filter(|e| {
            e.manager.as_deref() == Some(&manager)
                && e.subresource.as_deref().is_none_or(str::is_empty)
        })
        .collect();
    if object.metadata.name.as_deref() != Some(&identity.name)
        || !crate::in_scope(object.metadata.namespace.as_deref(), &identity.namespace)
        || object
            .metadata
            .resource_version
            .as_deref()
            .is_none_or(|s| s.is_empty() || s == "0")
        || !matches!(entries.as_slice(), [entry]
            if entry.operation.as_deref() == Some("Apply")
            && entry.api_version.as_deref() == Some(api_version)
            && entry.fields_type.as_deref() == Some("FieldsV1")
            && entry.fields_v1.is_some())
    {
        return Err(invalid(
            "live cleanup candidate lacks exact approved Apply ownership",
        ));
    }
    object
        .metadata
        .uid
        .clone()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("cleanup candidate lacks UID"))
}
