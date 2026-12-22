use crate::removal::{metadata_api, owned_metadata_uid};
use crate::{NamespaceRegistry, PlatformClient, Result, Versioned, invalid};
#[cfg(test)]
use compiler_core::Resource;
use deploy::{ClaimState, Phase, ResourceIdentity};
#[cfg(test)]
use kube::api::DynamicObject;

impl PlatformClient {
    /// Narrow existing protected claims to independently observed object UIDs,
    /// persisting them only once `admit` accepts the plan they produce.
    ///
    /// `admit` receives the registry as the capture would persist it, at the
    /// observed resourceVersion, and the active inventory with the same UIDs
    /// completed. Everything before persistence only reads, so a policy
    /// rejection from `admit` leaves the registry, claim and audit stores and
    /// the inventory unchanged.
    ///
    /// This is a planning snapshot, not writer termination or deletion proof.
    /// Runtime-written inventory never supplies a UID to this operation.
    /// # Errors
    /// Rejects incomplete ownership, replacements, concurrent transitions, CAS
    /// changes, or whatever `admit` rejects.
    pub async fn capture_active_claim_uids<E, F, Fut>(
        &self,
        domain_id: &str,
        inventory: &inventory::InventorySnapshot,
        admit: F,
    ) -> std::result::Result<Versioned<NamespaceRegistry>, E>
    where
        E: From<crate::Error>,
        F: FnOnce(Versioned<NamespaceRegistry>, inventory::InventorySnapshot) -> Fut + Send,
        Fut: Future<Output = std::result::Result<(), E>> + Send,
    {
        let (current, captured, transition_id) =
            self.observe_active_claim_uids(domain_id, inventory).await?;
        let scope = inventory::InventoryScope {
            cluster: self.cluster_binding.clone(),
            namespace: self.workload_namespace.clone(),
            controller: domain_id.into(),
        };
        let planned_inventory = crate::inventory_capture::complete_uids(
            &scope,
            inventory,
            &captured.claims,
            &transition_id,
        )?;
        let planned = Versioned {
            value: captured.clone(),
            uid: current.uid.clone(),
            resource_version: current.resource_version.clone(),
        };
        admit(planned, planned_inventory).await?;
        Ok(self.persist_registry(&current, &captured).await?)
    }

    /// Read the active claims' live UIDs without writing anything. Returns the
    /// loaded registry, the registry with those UIDs, and the active transition.
    async fn observe_active_claim_uids(
        &self,
        domain_id: &str,
        inventory: &inventory::InventorySnapshot,
    ) -> Result<(Versioned<NamespaceRegistry>, NamespaceRegistry, String)> {
        let current = self.load_registry().await?;
        if current
            .value
            .transitions
            .values()
            .any(|s| s.domain_id() == domain_id && s.record.phase != Phase::Committed)
        {
            return Err(invalid(
                "cannot capture active claims during an unfinished transition",
            ));
        }
        let generation = current
            .value
            .histories
            .get(domain_id)
            .and_then(|h| h.active_allocation.as_ref().map(|a| &a.generation_id))
            .ok_or_else(|| invalid("domain has no active generation"))?;
        let scope = inventory::InventoryScope {
            cluster: self.cluster_binding.clone(),
            namespace: self.workload_namespace.clone(),
            controller: domain_id.into(),
        };
        let allocation = crate::inventory_capture::active_inventory_allocation(
            &current.value,
            domain_id,
            generation,
        )?;
        deploy::validate_inventory_checkpoint(&scope, inventory, allocation)?;
        validate_active_inventory(&scope, inventory, generation, &current.value.claims)?;
        let mut next = current.value.clone();
        for resource in &inventory.resources {
            let identity = ResourceIdentity {
                api_group: resource.identity.api_group.clone(),
                resource: resource.identity.resource.clone(),
                namespace: resource.identity.namespace.clone(),
                name: resource.identity.name.clone(),
            };
            let matching: Vec<_> = next
                .claims
                .iter_mut()
                .filter(|c| c.identity == identity)
                .collect();
            if matching.len() != 1 {
                return Err(invalid(
                    "active resource must have exactly one protected claim",
                ));
            }
            let claim = matching
                .into_iter()
                .next()
                .ok_or_else(|| invalid("claim absent"))?;
            if claim.domain_id != domain_id
                || claim.generation_id != *generation
                || claim.transition_id != allocation.transition_id
                || claim.state != ClaimState::Active
                || resource
                    .uid
                    .as_ref()
                    .is_some_and(|uid| claim.uid.as_ref() != Some(uid))
            {
                return Err(invalid("active resource claim belongs to another owner"));
            }
            let api = metadata_api(
                &self.client,
                &identity,
                &resource.api_version,
                &resource.kind,
            )?;
            if let Some(object) = api.get_opt(&resource.identity.name).await? {
                if object.metadata.deletion_timestamp.is_some() {
                    return Err(invalid("active UID capture refuses a deleting object"));
                }
                let uid = owned_metadata_uid(&object, &identity, &resource.api_version, domain_id)?;
                if claim.uid.as_ref().is_some_and(|expected| expected != &uid) {
                    return Err(invalid(
                        "live resource is a replacement of the protected UID",
                    ));
                }
                claim.uid = Some(uid);
            }
        }
        let transition_id = allocation.transition_id.clone();
        Ok((current, next, transition_id))
    }
}

fn validate_active_inventory(
    scope: &inventory::InventoryScope,
    inventory: &inventory::InventorySnapshot,
    generation: &str,
    claims: &[deploy::ProtectedClaim],
) -> Result<()> {
    inventory
        .encode(scope)
        .map_err(|_| invalid("invalid active inventory metadata"))?;
    if inventory.generation != generation {
        return Err(invalid(
            "active inventory generation differs from protected history",
        ));
    }
    let identities: std::collections::BTreeSet<_> = inventory
        .resources
        .iter()
        .map(|resource| ResourceIdentity {
            api_group: resource.identity.api_group.clone(),
            resource: resource.identity.resource.clone(),
            namespace: resource.identity.namespace.clone(),
            name: resource.identity.name.clone(),
        })
        .collect();
    if claims.iter().any(|claim| {
        claim.domain_id == scope.controller
            && claim.generation_id == generation
            && !identities.contains(&claim.identity)
    }) {
        return Err(invalid("active inventory omits a protected resource"));
    }
    Ok(())
}

#[cfg(test)]
fn resource_identity(resource: &Resource) -> Result<ResourceIdentity> {
    deploy::resource_identity(resource).map_err(|_| invalid("unsupported cleanup resource"))
}

#[cfg(test)]
fn owned_uid(object: &DynamicObject, resource: &Resource, domain: &str) -> Result<String> {
    owned_metadata_uid(
        object,
        &resource_identity(resource)?,
        &resource.api_version,
        domain,
    )
}

/// One bounded cleanup pass. Pending objects retain their protected claims.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupProgress {
    pub completed: Vec<deploy::CleanupReceipt>,
    pub pending: Vec<ResourceIdentity>,
}

impl PlatformClient {
    /// Settle the removals the protected Cleaning transition authorizes: release
    /// orphaned claims and confirm that the controller's deletions are complete.
    /// This deletes nothing, and refuses a replacement object.
    /// # Errors
    /// Fails closed on ownership, policy, identity or transition changes.
    pub async fn settle_cleanup(
        &self,
        transition_id: &str,
        executor_id: &str,
    ) -> Result<CleanupProgress> {
        let registry = self.load_registry().await?;
        let stored = self.selected(&registry, transition_id)?;
        if stored.record.executor_id != executor_id || stored.record.phase != Phase::Cleaning {
            return Err(invalid("cleanup requires the owning executor in Cleaning"));
        }
        if stored.plan.request.previous.is_none() {
            return Err(invalid("cleanup requires an approved previous generation"));
        }
        deploy::require_event_capacity(&stored.plan, &stored.record)?;
        let domain_id = &stored.plan.request.next.compiled.ir.domain.id;
        let policy = self.load_policy(domain_id).await?;
        if policy.value.cleanup_ceiling != stored.plan.request.cleanup_ceiling {
            return Err(invalid("cleanup ceiling changed since transition approval"));
        }
        let mut progress = CleanupProgress {
            completed: vec![],
            pending: vec![],
        };
        for item in &stored.plan.cleanup {
            let claims: Vec<_> = registry
                .value
                .claims
                .iter()
                .filter(|c| c.identity == item.identity)
                .collect();
            let [claim] = claims.as_slice() else {
                return Err(invalid("cleanup requires one exact protected claim"));
            };
            let api = metadata_api(&self.client, &item.identity, &item.api_version, &item.kind)?;
            let live = if item.policy == compiler_core::DeletionPolicy::Orphan {
                None // Orphaning releases a claim without reading or mutating the object.
            } else {
                api.get_opt(&item.identity.name).await?
            };
            let observation = match &live {
                None => deploy::LiveCleanupObject::Absent,
                Some(object) => deploy::LiveCleanupObject::Present {
                    uid: owned_metadata_uid(object, &item.identity, &item.api_version, domain_id)?,
                    finalizers: object.metadata.finalizers.clone().unwrap_or_default(),
                    deletion_started: object.metadata.deletion_timestamp.is_some(),
                },
            };
            let decision = deploy::cleanup_decision(
                &stored.plan,
                &stored.record,
                &item.identity,
                claim,
                &observation,
            )?;
            let outcome = match decision {
                deploy::CleanupDecision::ReleaseOrphanClaim => {
                    Some(deploy::CleanupOutcome::OrphanReleased)
                }
                // Only a removal with a protected UID was given to the
                // controller, and that object is gone.
                deploy::CleanupDecision::AlreadyAbsent if item.expected_uid.is_some() => {
                    Some(deploy::CleanupOutcome::Deleted)
                }
                deploy::CleanupDecision::AlreadyAbsent => {
                    Some(deploy::CleanupOutcome::AlreadyAbsent)
                }
                deploy::CleanupDecision::WaitForFinalizers
                | deploy::CleanupDecision::DeleteWithUidPrecondition { .. } => None,
            };
            if let Some(outcome) = outcome {
                let evidence_digest = compiler_core::digest(&(
                    &stored.plan.plan_digest,
                    &registry.uid,
                    &registry.resource_version,
                    item,
                    &outcome,
                ))?;
                progress.completed.push(deploy::CleanupReceipt {
                    identity: item.identity.clone(),
                    expected_uid: item.expected_uid.clone(),
                    outcome,
                    evidence_digest,
                });
            } else {
                progress.pending.push(item.identity.clone());
            }
        }
        Ok(progress)
    }
}

#[cfg(test)]
mod tests {
    type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn metadata_api_requires_the_kind_and_version_of_the_claim() -> TestResult {
        let (client, _) = crate::tests::wire(vec![])?;
        let identity = ResourceIdentity {
            api_group: String::new(),
            resource: "configmaps".into(),
            namespace: "workload".into(),
            name: "settings".into(),
        };
        assert!(metadata_api(&client, &identity, "v1", "ConfigMap").is_ok());
        assert!(metadata_api(&client, &identity, "apps/v1", "ConfigMap").is_err());
        assert!(metadata_api(&client, &identity, "v1", "Secret").is_err());
        Ok(())
    }

    #[test]
    fn trusted_capture_requires_exact_main_resource_apply_owner() -> TestResult {
        let resource: Resource = serde_json::from_value(
            json!({"id":"settings","apiVersion":"v1","kind":"ConfigMap","name":"settings","namespace":"workload","desired":{},"lifecycle":{"deletionPolicy":"delete"},"source":{"file":"test.ts","line":1,"column":1}}),
        )?;
        let value = json!({"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"settings","namespace":"workload","uid":"created-uid","resourceVersion":"19","managedFields":[{"manager":"apsides-example","operation":"Apply","apiVersion":"v1","fieldsType":"FieldsV1","fieldsV1":{"f:data":{}}}]}});
        let object: DynamicObject = serde_json::from_value(value.clone())?;
        assert_eq!(owned_uid(&object, &resource, "example")?, "created-uid");
        for (field, replacement) in [
            ("operation", json!("Update")),
            ("manager", json!("other")),
            ("apiVersion", json!("v2")),
            ("subresource", json!("status")),
        ] {
            let mut changed = value.clone();
            changed["metadata"]["managedFields"][0][field] = replacement;
            assert!(owned_uid(&serde_json::from_value(changed)?, &resource, "example").is_err());
        }
        let mut duplicate = value;
        let entry = duplicate["metadata"]["managedFields"][0].clone();
        duplicate["metadata"]["managedFields"]
            .as_array_mut()
            .ok_or("expected a JSON array")?
            .push(entry);
        assert!(owned_uid(&serde_json::from_value(duplicate)?, &resource, "example").is_err());
        Ok(())
    }
}
