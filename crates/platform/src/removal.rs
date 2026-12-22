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
        let live = read_removed(self.client(), identity, &removal.api_version, &removal.kind);
        let Some(live) = live.await? else {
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

/// Read an object that may be gone together with the definition of its type.
///
/// Without the definition the API server has no such path, and answers with a
/// plain 404 rather than "not found". It does the same when the type is still
/// served in another version. The object can then exist, so that is pending.
pub(crate) async fn read_removed(
    client: &kube::Client,
    identity: &ResourceIdentity,
    api_version: &str,
    kind: &str,
) -> Result<Option<DynamicObject>> {
    let api = metadata_api(client, identity, api_version, kind)?;
    match api.get_opt(&identity.name).await {
        Err(kube::Error::Api(response)) if response.code == 404 => {
            if type_is_served(client, identity).await? {
                return Err(crate::pending(
                    "a removed object's type is still served in another version",
                ));
            }
            Ok(None)
        }
        result => Ok(result?),
    }
}

/// Whether any version of the API group serves the resource type.
async fn type_is_served(client: &kube::Client, identity: &ResourceIdentity) -> Result<bool> {
    let groups = client.list_api_groups().await?.groups;
    for group in groups.iter().filter(|g| g.name == identity.api_group) {
        for version in &group.versions {
            let served = client.list_api_group_resources(&version.group_version);
            if served
                .await?
                .resources
                .iter()
                .any(|resource| resource.name == identity.resource)
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

    fn groups(names: &[&str]) -> Value {
        let groups: Vec<_> = names
            .iter()
            .map(|name| {
                let version = json!({"groupVersion": format!("{name}/v2"), "version": "v2"});
                json!({"name": name, "versions": [version], "preferredVersion": version})
            })
            .collect();
        json!({"kind": "APIGroupList", "apiVersion": "v1", "groups": groups})
    }

    fn resources(plural: &str) -> Value {
        json!({"kind": "APIResourceList", "apiVersion": "v1", "groupVersion": "example.test/v2",
            "resources": [{"name": plural, "singularName": "", "namespaced": true,
                "kind": "Widget", "verbs": ["get"]}]})
    }

    #[tokio::test]
    async fn an_object_is_gone_only_once_no_version_serves_its_type() -> TestResult {
        let identity = ResourceIdentity {
            api_group: "example.test".into(),
            resource: "widgets".into(),
            namespace: "workload".into(),
            name: "old".into(),
        };
        let unserved = json!({"wireHttpStatus": 404, "body": "404 page not found"});
        for (replies, gone) in [
            (vec![groups(&["other.test"])], true),
            (vec![groups(&["example.test"]), resources("gadgets")], true),
            (vec![groups(&["example.test"]), resources("widgets")], false),
        ] {
            let responses = [vec![unserved.clone()], replies].concat();
            let (client, _) = crate::tests::wire(responses)?;
            let read = read_removed(&client, &identity, "example.test/v1", "Widget").await;
            assert_eq!(matches!(read, Ok(None)), gone, "{read:?}");
            assert_eq!(matches!(read, Err(crate::Error::Pending(_))), !gone);
        }
        Ok(())
    }
}
