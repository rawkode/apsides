use crate::{NamespaceRegistry, PlatformClient, Result, Versioned, invalid};
#[cfg(test)]
use compiler_core::Resource;
use deploy::{ClaimState, Phase, ResourceIdentity};
use kube::{
    Api,
    api::{ApiResource, DynamicObject},
    core::GroupVersionKind,
};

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

fn metadata_api(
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

#[cfg(test)]
fn owned_uid(object: &DynamicObject, resource: &Resource, domain: &str) -> Result<String> {
    owned_metadata_uid(
        object,
        &resource_identity(resource)?,
        &resource.api_version,
        domain,
    )
}

fn owned_metadata_uid(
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

/// One bounded cleanup pass. Pending objects retain their protected claims.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupProgress {
    pub completed: Vec<deploy::CleanupReceipt>,
    pub pending: Vec<ResourceIdentity>,
}

impl PlatformClient {
    /// Perform only removals authorized by the protected Cleaning transition.
    /// This never strips finalizers and never deletes a replacement object.
    /// # Errors
    /// Fails closed on ownership, policy, identity or transition changes.
    pub async fn execute_cleanup(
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
                deploy::CleanupDecision::AlreadyAbsent => {
                    Some(deploy::CleanupOutcome::AlreadyAbsent)
                }
                deploy::CleanupDecision::WaitForFinalizers => None,
                deploy::CleanupDecision::DeleteWithUidPrecondition { .. } => {
                    self.delete_cleanup_object(
                        &registry,
                        &policy,
                        &api,
                        live.as_ref()
                            .ok_or_else(|| invalid("delete lacks live identity"))?,
                    )
                    .await?
                }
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

impl PlatformClient {
    async fn delete_cleanup_object(
        &self,
        registry: &Versioned<NamespaceRegistry>,
        policy: &Versioned<crate::PolicyState>,
        api: &Api<DynamicObject>,
        live: &DynamicObject,
    ) -> Result<Option<deploy::CleanupOutcome>> {
        let fresh = self.load_registry().await?;
        if fresh.uid != registry.uid || fresh.resource_version != registry.resource_version {
            return Err(invalid("cleanup transition changed before deletion"));
        }
        let current_policy = self
            .load_policy(&policy.value.cleanup_ceiling.domain_id)
            .await?;
        if current_policy.uid != policy.uid
            || current_policy.resource_version != policy.resource_version
        {
            return Err(invalid("cleanup policy changed before deletion"));
        }
        let name = live
            .metadata
            .name
            .as_deref()
            .ok_or_else(|| invalid("cleanup name absent"))?;
        let params = kube::api::DeleteParams {
            preconditions: Some(kube::api::Preconditions {
                uid: live.metadata.uid.clone(),
                resource_version: live.metadata.resource_version.clone(),
            }),
            ..Default::default()
        };
        api.delete(name, &params).await?;
        match api.get_opt(name).await? {
            None => Ok(Some(deploy::CleanupOutcome::Deleted)),
            Some(after) if after.metadata.uid != live.metadata.uid => Err(invalid(
                "replacement appeared during cleanup; claim retained",
            )),
            Some(_) => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
    use super::*;
    use coordination::{ClaimRef, ClaimSnapshotV1, ClaimStore};
    use serde_json::json;

    struct FixtureClaims(ClaimSnapshotV1);

    #[async_trait::async_trait]
    impl ClaimStore for FixtureClaims {
        async fn put_claims(&self, snapshot: &ClaimSnapshotV1) -> coordination::Result<ClaimRef> {
            if snapshot != &self.0 {
                return Err(coordination::Error::Invalid("unexpected fixture write"));
            }
            snapshot.reference()
        }

        async fn read_claims(
            &self,
            reference: &ClaimRef,
        ) -> coordination::Result<Option<ClaimSnapshotV1>> {
            Ok((self.0.reference()? == *reference).then(|| self.0.clone()))
        }
    }

    struct EmptyAuditStore;

    #[async_trait::async_trait]
    impl coordination::AuditStore for EmptyAuditStore {
        async fn put_audit(
            &self,
            _: &coordination::TransitionAuditV1,
        ) -> coordination::Result<coordination::AuditRef> {
            Err(coordination::Error::Invalid(
                "unexpected cleanup audit publication",
            ))
        }

        async fn read_audit(
            &self,
            _: &coordination::AuditRef,
        ) -> coordination::Result<Option<coordination::TransitionAuditV1>> {
            Err(coordination::Error::Invalid(
                "unexpected cleanup audit read",
            ))
        }
    }

    fn cleanup_registry_fixture() -> crate::Versioned<NamespaceRegistry> {
        crate::Versioned {
            value: NamespaceRegistry {
                captured_claim_scope: coordination::ClaimScope {
                    registry_uid: "11111111-1111-4111-8111-111111111111".into(),
                    cluster_binding: "cluster-a".into(),
                    control_namespace: "control".into(),
                    workload_namespace: "workload".into(),
                },
                active_writer_checkpoints: std::collections::BTreeMap::default(),
                audit_heads: std::collections::BTreeMap::default(),
                registry_uid: "11111111-1111-4111-8111-111111111111".into(),
                next_sequence: 1,
                schema_version: crate::REGISTRY_SCHEMA_VERSION.into(),
                cluster_binding: "cluster-a".into(),
                workload_namespace: "workload".into(),
                claims: vec![],
                histories: std::collections::BTreeMap::default(),
                transitions: std::collections::BTreeMap::default(),
            },
            uid: "11111111-1111-4111-8111-111111111111".into(),
            resource_version: "7".into(),
        }
    }

    use http::{Request, Response};
    use http_body_util::BodyExt as _;
    use kube::client::Body;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    /// A fixture problem inside the mock transport, which itself cannot fail.
    type FixtureError = Box<dyn std::error::Error + Send + Sync>;

    /// The transport signature is infallible, so a fixture problem becomes a
    /// 500 naming it; the assertions then report that rather than a panic.
    fn fixture_failure(error: &FixtureError) -> Response<Body> {
        Response::builder()
            .status(500)
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::json!({ "fixtureError": error.to_string() })
                    .to_string()
                    .into_bytes(),
            ))
            .unwrap_or_else(|_| Response::new(Body::from(Vec::new())))
    }

    async fn reply(
        request: Request<Body>,
        replies: &Mutex<VecDeque<serde_json::Value>>,
        captured: &Mutex<Vec<(String, serde_json::Value)>>,
    ) -> std::result::Result<Response<Body>, FixtureError> {
        let (parts, body) = request.into_parts();
        let bytes = body.collect().await?.to_bytes();
        captured
            .lock()
            .map_err(|_| "captured mutex is poisoned")?
            .push((
                parts.method.to_string(),
                if bytes.is_empty() {
                    serde_json::Value::Null
                } else {
                    serde_json::from_slice(&bytes)?
                },
            ));
        let reply = replies
            .lock()
            .map_err(|_| "replies mutex is poisoned")?
            .pop_front()
            .ok_or("fixture ran out of queued replies")?;
        Ok(Response::builder()
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&reply)?))?)
    }

    #[tokio::test]
    async fn delete_preserves_finalizers_and_sends_both_preconditions()
    -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>> {
        use std::{convert::Infallible, sync::Arc};
        let registry = cleanup_registry_fixture();
        let snapshot = registry.value.claim_snapshot()?;
        let state = registry.value.state(&snapshot.reference()?)?;
        let ceiling: compiler_core::PermissionCeiling = serde_json::from_value(
            json!({"policyRef":"platform","domainId":"example","clusterBinding":"cluster-a","workloadNamespace":"workload","controlNamespace":"control","capabilities":[],"acceptedEnforcementGaps":[],"acceptedIndirectRisks":[]}),
        )?;
        let policy = crate::Versioned {
            value: crate::PolicyState {
                image_pull_secrets: vec![],
                schema_version: crate::SCHEMA_VERSION.into(),
                runtime_ceiling: ceiling.clone(),
                cleanup_ceiling: ceiling,
            },
            uid: "policy-uid".into(),
            resource_version: "9".into(),
        };
        let live: DynamicObject = serde_json::from_value(
            json!({"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"settings","namespace":"workload","uid":"target-uid","resourceVersion":"42","finalizers":["example.test/hold"]}}),
        )?;
        let replies = Arc::new(Mutex::new(VecDeque::from([
            json!({"metadata":{"uid":registry.uid,"resourceVersion":registry.resource_version},"data":{"state.json":serde_json::to_string(&state)?}}),
            json!({"metadata":{"uid":"authority-uid","resourceVersion":"1"},"data":{"state.json":json!({
                "schemaVersion":crate::REGISTRY_AUTHORITY_SCHEMA_VERSION,
                "registryUid":registry.uid,"clusterBinding":"cluster-a",
                "controlNamespace":"control","workloadNamespace":"workload"
            }).to_string()}}),
            json!({"metadata":{"uid":policy.uid,"resourceVersion":policy.resource_version},"data":{"state.json":serde_json::to_string(&policy.value)?}}),
            serde_json::to_value(&live)?,
            serde_json::to_value(&live)?,
        ])));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let captured = requests.clone();
        let service = tower::service_fn(move |request: Request<Body>| {
            let replies = replies.clone();
            let captured = captured.clone();
            async move {
                Ok::<_, Infallible>(match reply(request, &replies, &captured).await {
                    Ok(response) => response,
                    Err(error) => fixture_failure(&error),
                })
            }
        });
        let client = kube::Client::new(service, "control");
        let identity = ResourceIdentity {
            api_group: String::new(),
            resource: "configmaps".into(),
            namespace: "workload".into(),
            name: "settings".into(),
        };
        assert!(metadata_api(&client, &identity, "apps/v1", "ConfigMap").is_err());
        assert!(metadata_api(&client, &identity, "v1", "Secret").is_err());
        let platform = PlatformClient::new(client.clone(), "control", "workload", "cluster-a")?
            .with_claim_store(Arc::new(FixtureClaims(snapshot)))
            .with_audit_store(Arc::new(EmptyAuditStore));
        let ar = ApiResource::from_gvk_with_plural(
            &GroupVersionKind::gvk("", "v1", "ConfigMap"),
            "configmaps",
        );
        let api = Api::namespaced_with(client, "workload", &ar);
        assert!(
            platform
                .delete_cleanup_object(&registry, &policy, &api, &live)
                .await?
                .is_none()
        );
        let requests = requests.lock().map_err(|_| "requests mutex is poisoned")?;
        assert_eq!(
            requests.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
            ["GET", "GET", "GET", "DELETE", "GET"]
        );
        let deletion = requests
            .iter()
            .find(|request| request.0 == "DELETE")
            .ok_or("cleanup did not issue DELETE")?;
        assert_eq!(
            deletion.1.get("preconditions"),
            Some(&json!({"uid":"target-uid","resourceVersion":"42"}))
        );
        assert!(deletion.1.get("finalizers").is_none());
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
