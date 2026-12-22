//! Single-use recovery via a resourceVersion-conditional registry metadata update.
//! The authenticated transition, allocation and executor binding never change.
use super::TransitionSession;
use crate::{Result, StoredTransition, invalid, valid_digest};
use deploy::RecoveryPoint;
use k8s_openapi::api::core::v1::ConfigMap;
use kube::{Api, api::PostParams};

const MARKER: &str = "apsides.dev/recovery-ticket";

impl StoredTransition {
    /// Project an interrupted transition into portable, non-secret evidence.
    ///
    /// # Errors
    /// Fails if the complete transition cannot be committed to a digest.
    pub fn recovery_point(&self, resource_version: &str) -> Result<RecoveryPoint> {
        Ok(RecoveryPoint {
            registry_uid: self.allocation().registry_uid.clone(),
            resource_version: resource_version.into(),
            transition: self.allocation().transition_id.clone(),
            generation: self.allocation().generation_id.clone(),
            logical_executor: self.record.executor_id.clone(),
            revision: self.record.revision,
            phase: self.record.phase,
            stored_digest: compiler_core::digest(self)?,
            upgrade: self.inputs.previous.is_some(),
            drain_started: self.upgrade_drain.is_some(),
        })
    }
}

/// A verified registry update to submit only after rechecking live authority.
pub struct RecoveryClaim<'a> {
    session: &'a TransitionSession,
    api: Api<ConfigMap>,
    name: String,
    object: ConfigMap,
    expected: RecoveryPoint,
    ticket_digest: String,
}

impl TransitionSession {
    /// Prepare a conditional claim against a freshly authenticated selection.
    ///
    /// # Errors
    /// Rejects drift, replay, terminal states and other executor bindings.
    pub async fn prepare_recovery(
        &self,
        expected: &RecoveryPoint,
        ticket_digest: &str,
    ) -> Result<RecoveryClaim<'_>> {
        let resolved = self.resolve().await?;
        let registry = resolved.registry();
        if !valid_digest(ticket_digest)
            || !expected.resumable()
            || expected.registry_uid != registry.uid
            || resolved
                .stored()
                .recovery_point(&registry.resource_version)?
                != *expected
        {
            return Err(invalid("interrupted registry evidence no longer matches"));
        }
        let api: Api<ConfigMap> =
            Api::namespaced(self.client.client.clone(), &self.client.control_namespace);
        let name = format!("apsides-registry-{}", self.client.workload_namespace);
        let mut object = api.get(&name).await?;
        if object.metadata.uid.as_ref() != Some(&registry.uid)
            || object.metadata.resource_version.as_ref() != Some(&registry.resource_version)
            || object.metadata.deletion_timestamp.is_some()
        {
            return Err(invalid("registry changed before recovery claim"));
        }
        let prior = object
            .metadata
            .annotations
            .get_or_insert_default()
            .insert(MARKER.into(), ticket_digest.into());
        if prior.as_deref() == Some(ticket_digest) {
            return Err(invalid("recovery ticket already consumed"));
        }
        Ok(RecoveryClaim {
            session: self,
            api,
            name,
            object,
            expected: expected.clone(),
            ticket_digest: ticket_digest.into(),
        })
    }
}

impl RecoveryClaim<'_> {
    /// Consume the reviewed registry revision once. Never retry an ambiguous PUT.
    ///
    /// # Errors
    /// Any concurrent mutation, lost response or failed read-back requires a
    /// new stop and independently approved recovery.
    pub async fn claim(mut self) -> Result<()> {
        let updated = self
            .api
            .replace(&self.name, &PostParams::default(), &self.object)
            .await?;
        let metadata = &updated.metadata;
        let rv = metadata
            .resource_version
            .as_deref()
            .ok_or_else(|| invalid("missing claim version"))?;
        if metadata.uid.as_ref() != Some(&self.expected.registry_uid)
            || metadata.deletion_timestamp.is_some()
            || rv == self.expected.resource_version
            || metadata.annotations.as_ref().and_then(|a| a.get(MARKER))
                != Some(&self.ticket_digest)
            || updated.data != self.object.data
            || updated.binary_data != self.object.binary_data
        {
            return Err(invalid("registry changed while claiming recovery"));
        }
        rv.clone_into(&mut self.expected.resource_version);
        let resolved = self.session.resolve().await?;
        if resolved
            .stored()
            .recovery_point(&resolved.registry().resource_version)?
            != self.expected
        {
            return Err(invalid("recovery claim displaced before read-back"));
        }
        Ok(())
    }
}
