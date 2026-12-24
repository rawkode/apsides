//! Deleting the objects the program no longer declares, as approved in the
//! activation. See `platform::removal` for who decides and who confirms.

use super::{
    ProductionController, RuntimeAuthority, RuntimeCondition, RuntimeError, VerifiedActivation,
    kind_order,
};
use std::sync::atomic::Ordering;

impl ProductionController {
    /// Delete in the reverse of the order objects are applied in. Objects of a
    /// later kind can depend on earlier ones, so each kind waits until the kinds
    /// after it are gone: a custom resource whose finalizer needs its
    /// definition, for example.
    pub(super) async fn remove_approved(
        &self,
        authority: &RuntimeAuthority,
        verified: &VerifiedActivation,
    ) -> Result<Vec<RuntimeCondition>, RuntimeError> {
        let mut removals: Vec<_> = verified.state().approved_removals.iter().collect();
        removals.sort_by_key(|removal| std::cmp::Reverse(kind_order(&removal.kind)));
        let mut conditions = Vec::new();
        for group in
            removals.chunk_by(|left, right| kind_order(&left.kind) == kind_order(&right.kind))
        {
            for removal in group {
                let reason = match self.remove_one(authority, removal).await {
                    Ok(true) => continue,
                    Ok(false) => "removal-pending",
                    Err(error @ RuntimeError::Platform(platform::Error::Inactive)) => {
                        return Err(error);
                    }
                    Err(RuntimeError::Platform(error)) => refusal(&error),
                    Err(error) => return Err(error),
                };
                conditions.push(RuntimeCondition {
                    reason_code: reason.into(),
                    // Kubernetes allows object names that a condition does not.
                    resource_name: Some(removal.claim.identity.name.clone())
                        .filter(|name| platform::valid_condition_name(name)),
                });
            }
            if !conditions.is_empty() {
                break;
            }
        }
        Ok(conditions)
    }

    /// Whether the object is gone.
    async fn remove_one(
        &self,
        authority: &RuntimeAuthority,
        removal: &platform::ApprovedRemoval,
    ) -> Result<bool, RuntimeError> {
        if self.terminating.load(Ordering::Acquire) {
            return Err(RuntimeError::Terminating);
        }
        let Some(live) = authority.removal_target(removal).await? else {
            return Ok(true);
        };
        if live.metadata.deletion_timestamp.is_some() {
            return Ok(false);
        }
        self.mutation_spacing().await;
        self.check_environment().await?;
        if self.terminating.load(Ordering::Acquire) {
            return Err(RuntimeError::Terminating);
        }
        authority.remove(&self.plan, removal, &live).await?;
        Ok(authority.removal_target(removal).await?.is_none())
    }
}

/// API messages may contain observed values, so only the category is kept.
fn refusal(error: &platform::Error) -> &'static str {
    match error {
        platform::Error::Pending(_) => "removal-pending",
        platform::Error::Kubernetes(kube::Error::Api(response)) if response.code == 409 => {
            "removal-pending"
        }
        platform::Error::Kubernetes(kube::Error::Api(response))
            if matches!(response.code, 401 | 403) =>
        {
            "removal-unauthorized"
        }
        platform::Error::Kubernetes(_) => "removal-unavailable",
        platform::Error::Deploy(deploy::Error::CleanupUidMismatch) => "removal-target-replaced",
        _ => "removal-refused",
    }
}
