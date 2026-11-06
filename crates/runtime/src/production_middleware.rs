//! Production adapter for bounded, journaled middleware effects.
#[cfg(test)]
#[path = "production_middleware_tests.rs"]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use compiler_core::{CompiledPlan, Middleware, Resource};
use engine::{MiddlewareContext, MiddlewareEffect, MiddlewareSuccess};
use platform::{MiddlewareApplied, MiddlewareSelector, MiddlewareState, Versioned};
use serde_json::Value;

use super::{
    ProductionController, RuntimeInventory, approved_claim, identity,
    validated_inventory_observations,
};
use crate::RuntimeError;
use crate::middleware::{AppliedVariant, service_desired, variant_desired, variant_ready};
use crate::middleware_driver::{
    DispatchTicket, DriverError, DriverProgress, EffectDelta, EffectResult, MiddlewareDriver,
    MiddlewareHost, SystemMiddlewareClock,
};

pub(super) struct MiddlewareRuntime {
    drivers: Vec<(String, MiddlewareDriver)>,
    clock: SystemMiddlewareClock,
    resolver: Option<Arc<engine::EgressResolver>>,
}

impl MiddlewareRuntime {
    pub(super) fn new(
        plan: &CompiledPlan,
        binding: &platform::RuntimeBinding,
        bundles: &'static [(&'static str, &'static str)],
        resolv_conf: &str,
    ) -> Result<Self, RuntimeError> {
        if !plan.ir.middlewares.is_empty()
            && binding.max_handler_heap_bytes < compiler_core::MAX_HANDLER_HEAP_BYTES
        {
            return Err(RuntimeError::Configuration(
                "middleware runtime memory reservation is insufficient".into(),
            ));
        }
        let resolver = if plan
            .ir
            .middlewares
            .iter()
            .any(|middleware| !middleware.egress.is_empty())
        {
            let config = engine::resolver_config_from_resolv_conf(resolv_conf).map_err(|_| {
                RuntimeError::Configuration("middleware DNS resolver is invalid".into())
            })?;
            Some(Arc::new(engine::EgressResolver::new(config)))
        } else {
            None
        };
        let mut drivers = Vec::new();
        for middleware in &plan.ir.middlewares {
            let source = bundles
                .iter()
                .find(|(id, _)| *id == middleware.id)
                .map(|(_, source)| *source)
                .ok_or_else(|| RuntimeError::Plan("middleware bundle is missing".into()))?;
            let identity = platform::middleware_run_identity(binding, middleware)?;
            let context: MiddlewareContext =
                serde_json::from_value(platform::middleware_context_value(middleware)?)
                    .map_err(|_| RuntimeError::Plan("middleware context is invalid".into()))?;
            if context
                .digest()
                .map_err(|_| RuntimeError::Plan("middleware context is invalid".into()))?
                != identity.config_digest
            {
                return Err(RuntimeError::Plan(
                    "middleware context digest mismatch".into(),
                ));
            }
            let limits = engine::Limits {
                timeout: Duration::from_secs(30),
                max_heap_bytes: 64 * 1024 * 1024,
                max_array_buffer_bytes: 16 * 1024 * 1024,
                max_fetch_bytes_total: workflow::MAX_RESULT_BYTES,
                max_concurrent_fetches: 1,
            };
            drivers.push((
                middleware.id.clone(),
                MiddlewareDriver::new(
                    identity,
                    source.into(),
                    middleware.export.clone(),
                    context,
                    limits,
                ),
            ));
        }
        Ok(Self {
            drivers,
            clock: SystemMiddlewareClock::new(),
            resolver,
        })
    }

    pub(super) async fn advance(
        &mut self,
        controller: &ProductionController,
        inventory: &mut Versioned<RuntimeInventory>,
    ) -> Vec<platform::RuntimeCondition> {
        let mut conditions = Vec::new();
        for (id, driver) in &mut self.drivers {
            let Some(middleware) = controller
                .plan
                .ir
                .middlewares
                .iter()
                .find(|middleware| &middleware.id == id)
            else {
                conditions.push(condition(id, "middleware-plan-invalid"));
                continue;
            };
            let mut host = ProductionHost {
                controller,
                inventory,
                middleware,
                resolver: self.resolver.clone(),
            };
            match driver.advance(&mut host, &self.clock).await {
                Ok(DriverProgress::Advanced | DriverProgress::Waiting) => {
                    conditions.push(condition(id, super::MIDDLEWARE_PENDING));
                }
                Ok(DriverProgress::Succeeded) => {}
                Ok(DriverProgress::Failed) => conditions.push(condition(id, "middleware-failed")),
                Ok(DriverProgress::Blocked) => conditions.push(condition(id, "middleware-blocked")),
                Err(_) => conditions.push(condition(id, "middleware-unavailable")),
            }
        }
        conditions
    }
}

fn condition(id: &str, reason: &str) -> platform::RuntimeCondition {
    platform::RuntimeCondition {
        reason_code: reason.into(),
        resource_name: Some(id.into()),
    }
}

struct ProductionHost<'a> {
    controller: &'a ProductionController,
    inventory: &'a mut Versioned<RuntimeInventory>,
    middleware: &'a Middleware,
    resolver: Option<Arc<engine::EgressResolver>>,
}

impl ProductionHost<'_> {
    fn resource(&self, id: &str) -> Result<Resource, DriverError> {
        self.controller
            .plan
            .ir
            .resources
            .iter()
            .find(|resource| resource.id == id)
            .cloned()
            .ok_or(DriverError::Host)
    }

    async fn live(&self, resource: &Resource) -> Result<kube::api::DynamicObject, DriverError> {
        let authority = self
            .controller
            .authority
            .verify(&self.controller.plan)
            .await
            .map_err(|_| DriverError::Host)?;
        let approved = approved_claim(&authority, resource).map_err(|_| DriverError::Host)?;
        let observed = validated_inventory_observations(self.inventory, &authority)
            .map_err(|_| DriverError::Host)?;
        let id = identity(resource).map_err(|_| DriverError::Host)?;
        let uid = approved
            .claim
            .uid
            .as_deref()
            .or_else(|| observed.get(&id).map(|value| value.uid.as_str()))
            .ok_or(DriverError::Host)?;
        let api = self
            .controller
            .kube
            .resource_api(resource)
            .map_err(|_| DriverError::Host)?;
        let object = api
            .get(&resource.name)
            .await
            .map_err(|_| DriverError::Host)?;
        if object.metadata.uid.as_deref() != Some(uid)
            || object.metadata.deletion_timestamp.is_some()
        {
            return Err(DriverError::Host);
        }
        Ok(object)
    }

    async fn check_routes(&self, state: &MiddlewareState) -> Result<(), DriverError> {
        for selector in &state.selectors {
            let service = self.resource(&selector.service_id)?;
            let desired = service_desired(
                self.middleware,
                &service,
                selector.target_resource_id.as_deref(),
                self.controller.plan.ir.domain.budgets.max_object_bytes,
            )
            .map_err(|_| DriverError::Host)?;
            let expected = desired
                .pointer("/spec/selector")
                .and_then(Value::as_object)
                .ok_or(DriverError::Host)?;
            let live = self.live(&service).await?;
            let matches = match live.data.pointer("/spec/selector") {
                None | Some(Value::Null) => expected.is_empty(),
                Some(actual) => actual.as_object() == Some(expected),
            };
            if !matches {
                return Err(DriverError::Host);
            }
        }
        Ok(())
    }

    async fn is_ready(&self, state: &MiddlewareState, id: &str) -> Result<bool, DriverError> {
        if !self
            .middleware
            .variants
            .iter()
            .any(|variant| variant.resource == id)
        {
            return Err(DriverError::Host);
        }
        let applied = state
            .applied
            .iter()
            .find(|item| item.variant_id == id)
            .ok_or(DriverError::Host)?;
        let resource = self.resource(id)?;
        let object = self.live(&resource).await?;
        if object.metadata.uid.as_deref() != Some(applied.uid.as_str()) {
            return Err(DriverError::Host);
        }
        let generation = u64::try_from(applied.generation).map_err(|_| DriverError::Host)?;
        let live = serde_json::to_value(object).map_err(|_| DriverError::Host)?;
        Ok(variant_ready(
            &live,
            &AppliedVariant {
                uid: &applied.uid,
                generation,
                replicas: applied.replicas,
                revision: &applied.revision,
            },
        ))
    }

    async fn active_target(
        &self,
        state: &MiddlewareState,
        id: &str,
        candidates: &[String],
    ) -> Result<Option<String>, DriverError> {
        let Some(selector) = state
            .selectors
            .iter()
            .find(|selector| selector.service_id == id)
        else {
            if !self
                .middleware
                .service_reads
                .iter()
                .any(|service| service == id)
            {
                return Err(DriverError::Host);
            }
            let service = self.resource(id)?;
            let live = self.live(&service).await?;
            let selector = live
                .data
                .pointer("/spec/selector")
                .and_then(Value::as_object)
                .filter(|selector| !selector.is_empty())
                .ok_or(DriverError::Host)?;
            let mut matched = None;
            for candidate in candidates {
                let variant = self.resource(candidate)?;
                let labels = variant
                    .desired
                    .pointer("/spec/template/metadata/labels")
                    .and_then(Value::as_object)
                    .ok_or(DriverError::Host)?;
                if selector
                    .iter()
                    .all(|(key, value)| labels.get(key) == Some(value))
                {
                    if matched.is_some() {
                        return Err(DriverError::Host);
                    }
                    matched = Some(candidate.clone());
                }
            }
            return matched.map(Some).ok_or(DriverError::Host);
        };
        match &selector.target_resource_id {
            Some(target) if candidates.contains(target) => Ok(Some(target.clone())),
            Some(_) => Err(DriverError::Host),
            None => {
                // An empty selector is bootstrap only while no owned variant
                // exists; otherwise an incomplete previous run needs recovery.
                for variant in &self.middleware.variants {
                    let resource = self.resource(&variant.resource)?;
                    let api = self
                        .controller
                        .kube
                        .resource_api(&resource)
                        .map_err(|_| DriverError::Host)?;
                    if api
                        .get_opt(&resource.name)
                        .await
                        .map_err(|_| DriverError::Host)?
                        .is_some()
                    {
                        return Err(DriverError::Host);
                    }
                }
                Ok(None)
            }
        }
    }

    async fn apply_variant(
        &mut self,
        variant_id: &str,
        replicas: Option<u32>,
    ) -> Result<EffectResult, DriverError> {
        let resource = self.resource(variant_id)?;
        let revision = platform::middleware_desired_revision(self.middleware)
            .map_err(|_| DriverError::Host)?;
        let desired = variant_desired(
            self.middleware,
            &resource,
            replicas,
            &revision,
            self.controller.plan.ir.domain.budgets.max_object_bytes,
        )
        .map_err(|_| DriverError::Host)?;
        let Ok((observed, applied)) = self
            .controller
            .apply_with_object(&resource, &desired, self.inventory)
            .await
        else {
            return Ok(EffectResult::Unknown);
        };
        let generation = applied
            .metadata
            .generation
            .filter(|value| *value > 0)
            .ok_or(DriverError::Host)?;
        let replicas = match replicas {
            Some(replicas) => replicas,
            None => u32::try_from(
                desired
                    .pointer("/spec/replicas")
                    .and_then(Value::as_u64)
                    .unwrap_or(1),
            )
            .map_err(|_| DriverError::Host)?,
        };
        let receipt = MiddlewareApplied {
            variant_id: variant_id.into(),
            uid: observed.uid,
            generation,
            replicas,
            revision,
        };
        Ok(EffectResult::Success {
            value: MiddlewareSuccess::Applied {
                variant_id: receipt.variant_id.clone(),
                uid: receipt.uid.clone(),
                generation: receipt.generation,
                replicas: receipt.replicas,
                revision: receipt.revision.clone(),
            },
            delta: EffectDelta::Applied(receipt),
        })
    }

    async fn route_service(
        &mut self,
        state: &MiddlewareState,
        service_id: &str,
        variant_id: &str,
    ) -> Result<EffectResult, DriverError> {
        if !self
            .middleware
            .services
            .iter()
            .any(|service| service == service_id)
            || state
                .applied
                .iter()
                .find(|item| item.variant_id == variant_id)
                .is_none_or(|item| item.replicas == 0)
            || !self.is_ready(state, variant_id).await?
        {
            return Ok(EffectResult::Failure {
                code: "TARGET_NOT_READY".into(),
            });
        }
        let service = self.resource(service_id)?;
        let old = state
            .selectors
            .iter()
            .find(|selector| selector.service_id == service_id)
            .ok_or(DriverError::Host)?;
        let max = self.controller.plan.ir.domain.budgets.max_object_bytes;
        let before = service_desired(
            self.middleware,
            &service,
            old.target_resource_id.as_deref(),
            max,
        )
        .map_err(|_| DriverError::Host)?;
        let desired = service_desired(self.middleware, &service, Some(variant_id), max)
            .map_err(|_| DriverError::Host)?;
        let expected = before.pointer("/spec/selector").ok_or(DriverError::Host)?;
        if self
            .controller
            .apply_with_selector_guard(&service, &desired, self.inventory, Some(expected))
            .await
            .is_err()
        {
            return Ok(EffectResult::Unknown);
        }
        Ok(EffectResult::Success {
            value: MiddlewareSuccess::Unit,
            delta: EffectDelta::Route(MiddlewareSelector {
                service_id: service_id.into(),
                target_resource_id: Some(variant_id.into()),
            }),
        })
    }

    async fn fetch(&self, url: &str) -> Result<EffectResult, DriverError> {
        let url = url.to_owned();
        let resolver = self.resolver.clone();
        let policy = engine::EgressPolicy {
            allowed: self
                .middleware
                .egress
                .iter()
                .map(|host| (host.host.clone(), host.port))
                .collect(),
            ..Default::default()
        };
        let result = tokio::task::spawn_blocking(move || {
            engine::fetch_middleware_checked(&url, policy, resolver, Duration::from_secs(30))
        })
        .await;
        Ok(match result {
            Ok(Ok(value)) if value.outcome().is_ok() => EffectResult::Success {
                value,
                delta: EffectDelta::None,
            },
            _ => EffectResult::Failure {
                code: "FETCH_FAILED".into(),
            },
        })
    }
}

#[async_trait]
impl MiddlewareHost for ProductionHost<'_> {
    async fn load(&mut self) -> Result<Versioned<MiddlewareState>, DriverError> {
        self.controller
            .authority
            .read_middleware_state(&self.controller.plan, &self.middleware.id)
            .await
            .map_err(|_| DriverError::Host)
    }

    async fn compare_and_set(
        &mut self,
        previous: &Versioned<MiddlewareState>,
        next: MiddlewareState,
    ) -> Result<Versioned<MiddlewareState>, DriverError> {
        let authority = self
            .controller
            .authority
            .verify(&self.controller.plan)
            .await
            .map_err(|_| DriverError::Host)?;
        self.controller
            .authority
            .publish_middleware_state(&self.controller.plan, &authority, previous, next)
            .await
            .map_err(|_| DriverError::Host)
    }

    async fn preflight(&mut self, state: &Versioned<MiddlewareState>) -> Result<(), DriverError> {
        if self.controller.is_terminating() {
            return Err(DriverError::Host);
        }
        let current = self.load().await?;
        if current.uid != state.uid || current.resource_version != state.resource_version {
            return Err(DriverError::Host);
        }
        self.check_routes(&state.value).await
    }

    async fn ready(
        &mut self,
        state: &Versioned<MiddlewareState>,
        effect: &MiddlewareEffect,
    ) -> Result<bool, DriverError> {
        let MiddlewareEffect::Ready { variant_id } = effect else {
            return Err(DriverError::Host);
        };
        self.is_ready(&state.value, variant_id).await
    }

    async fn execute(
        &mut self,
        state: &Versioned<MiddlewareState>,
        effect: &MiddlewareEffect,
        ticket: DispatchTicket,
    ) -> Result<EffectResult, DriverError> {
        if !ticket.authorizes(state, effect) {
            return Err(DriverError::Host);
        }
        if self.controller.is_terminating() {
            return Err(DriverError::Host);
        }
        self.controller
            .authority
            .verify(&self.controller.plan)
            .await
            .map_err(|_| DriverError::Host)?;
        self.check_routes(&state.value).await?;
        match effect {
            MiddlewareEffect::Apply {
                variant_id,
                replicas,
            } => self.apply_variant(variant_id, *replicas).await,
            MiddlewareEffect::ServiceTarget {
                service_id,
                candidates,
            } => Ok(self
                .active_target(&state.value, service_id, candidates)
                .await
                .map_or_else(
                    |_| EffectResult::Failure {
                        code: "TARGET_UNAVAILABLE".into(),
                    },
                    |target| EffectResult::Success {
                        value: MiddlewareSuccess::Target { variant_id: target },
                        delta: EffectDelta::None,
                    },
                )),
            MiddlewareEffect::ServiceRoute {
                service_id,
                variant_id,
            } => {
                self.route_service(&state.value, service_id, variant_id)
                    .await
            }
            MiddlewareEffect::Fetch { url } => self.fetch(url).await,
            MiddlewareEffect::Ready { .. } | MiddlewareEffect::Sleep { .. } => {
                Err(DriverError::Host)
            }
        }
    }
}
