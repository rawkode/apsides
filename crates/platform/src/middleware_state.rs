//! Bounded workflow data. Stored in a separate Secret, never runtime inventory.
use crate::{Result, RuntimeBinding, invalid};
use compiler_core::{Middleware, canonical_bytes, digest};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const MAX_MIDDLEWARE_STATE_BYTES: usize = 512 * 1024;
pub(crate) const SCHEMA: &str = "apsides.dev/middleware-state/v1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MiddlewareSelector {
    pub service_id: String,
    /// None disables automatic Pod selection; platform policy must control `EndpointSlice` writers.
    pub target_resource_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MiddlewareApplied {
    pub variant_id: String,
    pub uid: String,
    pub generation: i64,
    pub replicas: u32,
    pub revision: String,
}

/// Journal values may be sensitive. This type intentionally has no Debug impl.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MiddlewareState {
    pub schema_version: String,
    pub binding: RuntimeBinding,
    pub middleware_id: String,
    pub generation_desired_revision: String,
    pub journal: Option<String>,
    pub selectors: Vec<MiddlewareSelector>,
    pub applied: Vec<MiddlewareApplied>,
    pub last_successful_revision: Option<String>,
}

/// Exact preprovisioned object name; no runtime create authority is needed.
/// # Errors
/// Rejects malformed domain or middleware IDs.
pub fn middleware_state_name(domain: &str, middleware: &str) -> Result<String> {
    if !crate::valid_name(domain)
        || domain.len() > 63
        || !crate::valid_name(middleware)
        || middleware.len() > 63
    {
        return Err(invalid("invalid middleware state identity"));
    }
    Ok(compiler_core::middleware_state_name(domain, middleware))
}

/// Content revision excludes controller generation and source locations.
/// # Errors
/// Rejects a canonical serialization failure.
pub fn middleware_desired_revision(middleware: &Middleware) -> Result<String> {
    let mut variants: Vec<_> = middleware
        .variants
        .iter()
        .map(|variant| (&variant.key, &variant.resource))
        .collect();
    variants.sort();
    let mut services = middleware.services.clone();
    services.sort();
    let mut service_reads = middleware.service_reads.clone();
    service_reads.sort();
    let mut fields = middleware.apply_fields.clone();
    fields.sort();
    let mut egress = middleware.egress.clone();
    egress.sort();
    Ok(digest(&(
        "apsides.dev/middleware-revision/v1",
        &middleware.id,
        &middleware.target.id,
        &middleware.target.desired,
        middleware.target.force,
        &middleware.bundle_sha256,
        &middleware.export,
        &middleware.config,
        variants,
        services,
        service_reads,
        fields,
        egress,
    ))?)
}

/// Derive the independently expected journal identity from approved inputs.
/// # Errors
/// Rejects canonical serialization failures.
pub fn middleware_run_identity(
    binding: &RuntimeBinding,
    middleware: &Middleware,
) -> Result<workflow::RunIdentity> {
    let desired_revision = middleware_desired_revision(middleware)?;
    let run = digest(&(&binding.generation_id, &middleware.id, &desired_revision))?;
    Ok(workflow::RunIdentity {
        cluster_binding: binding.cluster_binding.clone(),
        domain_id: binding.domain_id.clone(),
        middleware_id: middleware.id.clone(),
        target_id: middleware.target.id.clone(),
        run_id: run.trim_start_matches("sha256:").into(),
        generation_id: binding.generation_id.clone(),
        bundle_sha256: middleware.bundle_sha256.clone(),
        config_digest: digest(&middleware_context_value(middleware)?)?,
        desired_revision,
    })
}

/// Canonical context shared with the sandbox engine, without depending on V8.
/// # Errors
/// Rejects invalid replica counts or serialization failures.
pub fn middleware_context_value(middleware: &Middleware) -> Result<serde_json::Value> {
    let revision = middleware_desired_revision(middleware)?;
    let replicas = middleware
        .target
        .desired
        .pointer("/spec/replicas")
        .map_or(Some(1), serde_json::Value::as_u64)
        .filter(|replicas| *replicas <= 10_000)
        .ok_or_else(|| invalid("middleware target replica count invalid"))?;
    let variants: Vec<_> = middleware.variants.iter().map(|variant| serde_json::json!({
        "key":variant.key,"id":variant.resource,"name":format!("{}-{}",middleware.target.name,variant.key),"revision":revision,
    })).collect();
    Ok(
        serde_json::json!({"targetReplicas":replicas,"variants":variants,
        "serviceReads":middleware.service_reads,"services":middleware.services,
        "config":middleware.config,"egress":middleware.egress}),
    )
}

impl MiddlewareState {
    /// Construct a safe initial record without issuing any workload operation.
    /// # Errors
    /// Rejects a desired-revision serialization failure.
    pub fn initial(binding: RuntimeBinding, middleware: &Middleware) -> Result<Self> {
        let mut services = middleware.services.clone();
        services.sort();
        Ok(Self {
            schema_version: SCHEMA.into(),
            binding,
            middleware_id: middleware.id.clone(),
            generation_desired_revision: middleware_desired_revision(middleware)?,
            journal: None,
            selectors: services
                .into_iter()
                .map(|service_id| MiddlewareSelector {
                    service_id,
                    target_resource_id: None,
                })
                .collect(),
            applied: vec![],
            last_successful_revision: None,
        })
    }

    /// Check identity, complete routing scope, apply receipts and journal bounds.
    /// # Errors
    /// Rejects any data outside the current approved middleware contract.
    pub fn validate(&self, binding: &RuntimeBinding, middleware: &Middleware) -> Result<()> {
        if self.schema_version != SCHEMA
            || &self.binding != binding
            || self.middleware_id != middleware.id
            || self.generation_desired_revision != middleware_desired_revision(middleware)?
            || self
                .last_successful_revision
                .as_ref()
                .is_some_and(|revision| !crate::valid_digest(revision))
            || canonical_bytes(self)?.len() > MAX_MIDDLEWARE_STATE_BYTES
        {
            return Err(invalid("middleware state identity or byte limit invalid"));
        }
        let expected_services: BTreeSet<_> = middleware.services.iter().collect();
        let actual_services: BTreeSet<_> = self
            .selectors
            .iter()
            .map(|selector| &selector.service_id)
            .collect();
        let variants: BTreeSet<_> = middleware
            .variants
            .iter()
            .map(|variant| &variant.resource)
            .collect();
        if self.selectors.len() != expected_services.len()
            || actual_services != expected_services
            || self.selectors.iter().any(|selector| {
                selector
                    .target_resource_id
                    .as_ref()
                    .is_some_and(|target| !variants.contains(target))
            })
        {
            return Err(invalid("middleware selector overlay scope is invalid"));
        }
        let identity = middleware_run_identity(binding, middleware)?;
        let mut applied = BTreeSet::new();
        for item in &self.applied {
            if !variants.contains(&item.variant_id)
                || !applied.insert(&item.variant_id)
                || item.uid.is_empty()
                || item.uid.len() > 128
                || item.generation < 1
                || item.replicas > 10_000
                || item.revision != identity.desired_revision
            {
                return Err(invalid("middleware applied evidence scope is invalid"));
            }
        }
        if let Some(journal) = &self.journal {
            workflow::Journal::from_bytes(journal.as_bytes(), &identity)
                .map_err(|_| invalid("middleware workflow journal is invalid"))?;
        } else if !self.applied.is_empty() {
            return Err(invalid("middleware applied evidence requires a journal"));
        }
        Ok(())
    }

    pub(crate) fn validate_success_change(
        &self,
        previous: &Self,
        middleware: &Middleware,
    ) -> Result<()> {
        let identity = middleware_run_identity(&self.binding, middleware)?;
        let succeeded = self
            .journal
            .as_ref()
            .map(|text| {
                workflow::Journal::from_bytes(text.as_bytes(), &identity)
                    .map(|journal| journal.status() == workflow::RunStatus::Succeeded)
                    .map_err(|_| invalid("middleware workflow journal is invalid"))
            })
            .transpose()?
            .unwrap_or(false);
        if succeeded && self.last_successful_revision.as_ref() != Some(&identity.desired_revision) {
            return Err(invalid(
                "succeeded journal requires its successful revision marker",
            ));
        }
        if self.last_successful_revision != previous.last_successful_revision && !succeeded {
            return Err(invalid(
                "successful revision requires a matching succeeded journal",
            ));
        }
        Ok(())
    }
}
