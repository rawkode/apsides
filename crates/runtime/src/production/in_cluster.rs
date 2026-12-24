//! A controller that needs nothing from the cluster but its own identity. The
//! graph it applies is the one compiled into its image, and it writes no record
//! of what it did: an object says itself which program applied it.
//!
//! It never deletes. Its access covers the graph it was built with, so it could
//! not reach an object that a newer graph dropped. `aps deploy` does that.

use super::{
    CycleControl, Pace, ProductionController, ProjectionDeadline, RESOLV_CONF_MAX_BYTES,
    RESOLV_CONF_PATH, RunIdentity, Setup, apply_absent_claimed, apply_existing_claimed, list_exact,
    observe_applied, proxy_resolver_config, run_with_client,
};
use crate::{LockdownState, RuntimeError, manager_main_resource_entries};
use compiler_core::{CompiledPlan, Resource, mark_program_object, program_labels};
use deploy::RuntimeObservation;
use hickory_resolver::config::ResolverConfig;
use kube::{Config, api::DynamicObject};
use platform::RuntimeCondition;
use serde_json::Value;
use std::{
    env,
    net::{Ipv4Addr, SocketAddr},
    path::Path,
    sync::atomic::Ordering,
    time::Duration,
};

/// The digest of the graph the deployment expects in the image.
const IR_DIGEST_ENV: &str = "APSIDES_IR_DIGEST";
/// Kubernetes replaces the token in here before it expires, so this directory
/// stays readable after lockdown.
pub(crate) const SERVICE_ACCOUNT_DIR: &str = "/var/run/secrets/kubernetes.io/serviceaccount";

const PACE: Pace = Pace {
    poll_interval: Duration::from_secs(10),
    base_backoff: Duration::from_millis(500),
    max_backoff: Duration::from_secs(30),
    min_mutation_interval: Duration::from_millis(20),
};
const DIAGNOSTICS_BIND: SocketAddr =
    SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::UNSPECIFIED), 8080);

/// Everything the controller reads before lockdown.
pub(crate) struct InClusterFiles {
    kube_config: Config,
    resolver_config: ResolverConfig,
    ndots: usize,
    resolv_conf_contents: String,
}

/// # Errors
///
/// Returns an error if the image holds another graph than the deployment
/// expects, the graph belongs to a protected deployment, or the pod has no
/// service account.
pub(crate) fn read_in_cluster_files(plan: &CompiledPlan) -> Result<InClusterFiles, RuntimeError> {
    check_graph(plan, env::var(IR_DIGEST_ENV).ok().as_deref())?;
    let kube_config = Config::incluster().map_err(|error| {
        RuntimeError::Configuration(format!("the pod's Kubernetes identity: {error}"))
    })?;
    let resolv_conf = crate::read_bounded_file(
        Path::new(RESOLV_CONF_PATH),
        RESOLV_CONF_MAX_BYTES,
        "resolv.conf",
    )?;
    let resolv_conf_contents = String::from_utf8(resolv_conf)
        .map_err(|_| RuntimeError::Configuration("resolv.conf is not UTF-8".into()))?;
    let (resolver_config, ndots) = proxy_resolver_config(&resolv_conf_contents)?;
    Ok(InClusterFiles {
        kube_config,
        resolver_config,
        ndots,
        resolv_conf_contents,
    })
}

pub(super) fn check_graph(plan: &CompiledPlan, expected: Option<&str>) -> Result<(), RuntimeError> {
    let refuse = |message: &str| Err(RuntimeError::Configuration(message.into()));
    if plan.ir.test_only {
        return refuse("a test-only graph cannot run on a cluster");
    }
    if expected.is_some_and(|expected| expected != plan.ir_digest) {
        return refuse("the image holds another graph than the deployment expects");
    }
    match fleet::target::guard(&plan.ir) {
        Ok(None) => Ok(()),
        _ => refuse("a graph bound to a fleet environment runs only under `aps fleet`"),
    }
}

pub(crate) async fn run_in_cluster(
    plan: &CompiledPlan,
    files: InClusterFiles,
    handlers: &'static [(&'static str, &'static str)],
    lockdown: LockdownState,
) -> Result<(), RuntimeError> {
    crate::install_rustls_provider()?;
    let mut kube_config = files.kube_config;
    kube_config.connect_timeout = Some(Duration::from_secs(5));
    kube_config.read_timeout = Some(Duration::from_secs(15));
    kube_config.write_timeout = Some(Duration::from_secs(15));
    let client =
        crate::kube_connector::build_client(&kube_config, files.resolver_config, files.ndots)?;
    let setup = Setup {
        identity: RunIdentity {
            domain: plan.ir.domain.id.clone(),
            build: plan.ir_digest.clone(),
            // Kubernetes sets this to the pod's name.
            generation: env::var("HOSTNAME").unwrap_or_default(),
        },
        pace: PACE,
        diagnostics_bind: DIAGNOSTICS_BIND,
        protection: None,
    };
    run_with_client(
        plan,
        setup,
        client,
        &files.resolv_conf_contents,
        handlers,
        lockdown,
    )
    .await
}

impl ProductionController {
    pub(super) async fn in_cluster_cycle(
        &self,
    ) -> Result<(Vec<RuntimeCondition>, Option<ProjectionDeadline>), CycleControl> {
        let cycle = self
            .reconcile(None, &mut None)
            .await
            .map_err(|error| match error {
                RuntimeError::Terminating => CycleControl::Terminate,
                _ => CycleControl::Retry("reconciliation-failed"),
            })?;
        self.diagnostics
            .reconciliations
            .fetch_add(1, Ordering::Relaxed);
        Ok((cycle.conditions, None))
    }

    /// Create the object, or update it if this program applied it before.
    pub(super) async fn apply_in_cluster(
        &self,
        resource: &Resource,
        desired: &Value,
    ) -> Result<RuntimeObservation, RuntimeError> {
        let desired = mark_program_object(&self.plan.ir.domain, resource, desired);
        let api = self.kube.resource_api(resource)?;
        let mut listed = list_exact(&api, resource).await?;
        let applied = if let Some(existing) = listed.items.pop() {
            let uid = self.own_uid(resource, &existing)?;
            let manager = &self.kube.field_manager;
            apply_existing_claimed(
                self, &api, resource, &desired, None, &uid, existing, manager,
            )
            .await?
        } else {
            self.mutation_spacing().await;
            let version = listed.metadata.resource_version.as_deref();
            let created =
                apply_absent_claimed(self, &api, resource, &desired, None, version).await?;
            self.diagnostics.mutations.fetch_add(1, Ordering::Relaxed);
            created
        };
        let observation = observe_applied(resource, &applied)?;
        self.remember_successful_apply(resource, &desired, &applied)
            .await?;
        Ok(observation)
    }

    /// The UID of an object this program applied. Kubernetes records who
    /// applied each field, so an object that someone else created is refused
    /// even when nothing in it conflicts.
    fn own_uid(
        &self,
        resource: &Resource,
        existing: &DynamicObject,
    ) -> Result<String, RuntimeError> {
        let applied_here =
            !manager_main_resource_entries(existing, &self.kube.field_manager, "Apply").is_empty();
        let labels = existing.metadata.labels.as_ref();
        let other_program = program_labels(&self.plan.ir.domain)
            .into_iter()
            .any(|(key, value)| {
                labels
                    .and_then(|labels| labels.get(key))
                    .is_some_and(|label| label != value)
            });
        if !applied_here || other_program {
            return Err(RuntimeError::Kubernetes(format!(
                "object-not-ours:{}/{}",
                resource.kind, resource.name
            )));
        }
        existing
            .metadata
            .uid
            .clone()
            .filter(|uid| !uid.is_empty())
            .ok_or_else(|| {
                RuntimeError::Kubernetes(format!(
                    "object-uid-missing:{}/{}",
                    resource.kind, resource.name
                ))
            })
    }
}
