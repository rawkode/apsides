//! Production mode: a long-running controller inside the cluster, using
//! the Pod's automounted service account identity.
//!
//! Each cycle applies the plan's `ConfigMap`s, runs any ready event
//! handler, evaluates rollouts, and applies the remaining resources, then
//! waits for a watched input to change (or the poll interval to elapse).
//! The controller creates absent objects and updates only objects its own
//! field manager already owns; it never adopts an object some other writer
//! created.

use std::{
    collections::{BTreeMap, BTreeSet},
    convert::Infallible,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use compiler_core::{
    CompiledPlan, InputMode, InputSnapshot, Resource, RolloutKey, RolloutOutcome, evaluate_rollout,
};
use http_body_util::Full;
use hyper::{Request, Response, StatusCode, body::Bytes, service::service_fn};
use hyper_util::rt::TokioIo;
use k8s_openapi::api::core::v1::Secret;
use kube::{
    Api, Client, Config,
    api::{DynamicObject, ListParams, Patch},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Write as _;
use tokio::sync::{Mutex, RwLock, watch};

use crate::{
    KubeRuntimeClient, Observation, RuntimeClient, RuntimeCondition, RuntimeError, block_reason,
    insert_revision, manager_main_resource_entries, normalized_object,
    ssa_request::{ApplyPrecondition, conditional_apply_request},
    validate_exact_apply_owner, validate_existing_owner,
};

const MAX_DIAGNOSTIC_CONDITIONS: usize = 256;
const MAX_POLL_MILLIS: u64 = 30_000;
const MAX_BACKOFF_MILLIS: u64 = 60_000;
const MAX_MUTATION_INTERVAL_MILLIS: u64 = 60_000;

/// Read at startup, only when some declared handler has egress hosts: the
/// handler egress resolver takes its nameservers from it (see
/// `engine::resolver_config_from_resolv_conf`).
const RESOLV_CONF_PATH: &str = "/etc/resolv.conf";
const RESOLV_CONF_MAX_BYTES: u64 = 64 * 1024;

/// Exact byte length of the rollout key held in
/// `apsides-rollout-key-<domainId>`.
const ROLLOUT_KEY_BYTES: usize = 32;
const MAX_ROLLOUT_KEY_ID_BYTES: usize = 253;

/// Production startup configuration, read from the file named by
/// [`crate::CONFIG_PATH_ENV`]. None of these values grants authority: the
/// controller's permissions are exactly its service account's RBAC.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProductionConfig {
    /// Must equal the embedded IR's digest, so an image/config mismatch
    /// fails at startup instead of reconciling the wrong plan.
    pub ir_digest: String,
    pub poll_interval_millis: u64,
    pub base_backoff_millis: u64,
    pub max_backoff_millis: u64,
    pub min_mutation_interval_millis: u64,
    pub diagnostics_bind: SocketAddr,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DiagnosticSnapshot {
    schema_version: &'static str,
    domain: String,
    ir_digest: String,
    phase: DiagnosticPhase,
    cache: CacheState,
    blocked_targets: usize,
    conditions: Vec<DiagnosticCondition>,
    handlers: Vec<HandlerDiagnostic>,
    field_or_version_conflicts: usize,
    last_reason_code: Option<String>,
    reconciliations: u64,
    watch_recoveries: u64,
    mutations: u64,
    errors: u64,
    apply_cache_entries: u64,
    apply_cache_serialized_bytes: u64,
    pending_coalesced_triggers: u64,
    trigger_to_cycle_micros_count: u64,
    trigger_to_cycle_micros_sum: u64,
    trigger_to_cycle_micros_max: u64,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DiagnosticCondition {
    reason_code: String,
    resource_id: Option<String>,
}

/// One declared handler's dispatch status. `queue_depth` is 0 or 1: the
/// queue coalesces per handler (see `handlers::HandlerRuntime::enqueue`),
/// so at most one event is ever pending for a given handler at once.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct HandlerDiagnostic {
    id: String,
    last_run_millis_ago: Option<u64>,
    last_error_code: Option<String>,
    queue_depth: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum DiagnosticPhase {
    Starting,
    Ready,
    Degraded,
    Draining,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "kebab-case")]
enum CacheState {
    Pending,
    Synchronized,
}

struct Diagnostics {
    snapshot: RwLock<DiagnosticSnapshot>,
    reconciliations: AtomicU64,
    watch_recoveries: AtomicU64,
    mutations: AtomicU64,
    errors: AtomicU64,
    apply_cache_entries: AtomicU64,
    apply_cache_serialized_bytes: AtomicU64,
    pending_coalesced_triggers: AtomicU64,
    trigger_to_cycle_micros_count: AtomicU64,
    trigger_to_cycle_micros_sum: AtomicU64,
    trigger_to_cycle_micros_max: AtomicU64,
}

impl Diagnostics {
    fn new(domain: &str, ir_digest: &str) -> Self {
        Self {
            snapshot: RwLock::new(DiagnosticSnapshot {
                schema_version: "apsides.dev/runtime-status/v1",
                domain: domain.to_owned(),
                ir_digest: ir_digest.to_owned(),
                phase: DiagnosticPhase::Starting,
                cache: CacheState::Pending,
                blocked_targets: 0,
                conditions: Vec::new(),
                handlers: Vec::new(),
                field_or_version_conflicts: 0,
                last_reason_code: None,
                reconciliations: 0,
                watch_recoveries: 0,
                mutations: 0,
                errors: 0,
                apply_cache_entries: 0,
                apply_cache_serialized_bytes: 0,
                pending_coalesced_triggers: 0,
                trigger_to_cycle_micros_count: 0,
                trigger_to_cycle_micros_sum: 0,
                trigger_to_cycle_micros_max: 0,
            }),
            reconciliations: AtomicU64::new(0),
            watch_recoveries: AtomicU64::new(0),
            mutations: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            apply_cache_entries: AtomicU64::new(0),
            apply_cache_serialized_bytes: AtomicU64::new(0),
            pending_coalesced_triggers: AtomicU64::new(0),
            trigger_to_cycle_micros_count: AtomicU64::new(0),
            trigger_to_cycle_micros_sum: AtomicU64::new(0),
            trigger_to_cycle_micros_max: AtomicU64::new(0),
        }
    }

    async fn update(
        &self,
        phase: DiagnosticPhase,
        cache: CacheState,
        conditions: &[RuntimeCondition],
        reason: Option<&str>,
    ) {
        let mut snapshot = self.snapshot.write().await;
        snapshot.phase = if conditions.is_empty() {
            phase
        } else {
            DiagnosticPhase::Degraded
        };
        snapshot.cache = cache;
        snapshot.conditions = conditions
            .iter()
            .take(MAX_DIAGNOSTIC_CONDITIONS)
            .map(|condition| DiagnosticCondition {
                reason_code: condition.reason_code.clone(),
                resource_id: condition.resource_name.clone(),
            })
            .collect();
        snapshot.blocked_targets = snapshot.conditions.len();
        snapshot.field_or_version_conflicts = snapshot
            .conditions
            .iter()
            .filter(|condition| condition.reason_code == "field-or-version-conflict")
            .count();
        snapshot.last_reason_code = reason.map(str::to_owned);
        self.copy_counters(&mut snapshot);
    }

    fn copy_counters(&self, snapshot: &mut DiagnosticSnapshot) {
        snapshot.reconciliations = self.reconciliations.load(Ordering::Relaxed);
        snapshot.watch_recoveries = self.watch_recoveries.load(Ordering::Relaxed);
        snapshot.mutations = self.mutations.load(Ordering::Relaxed);
        snapshot.errors = self.errors.load(Ordering::Relaxed);
        snapshot.apply_cache_entries = self.apply_cache_entries.load(Ordering::Relaxed);
        snapshot.apply_cache_serialized_bytes =
            self.apply_cache_serialized_bytes.load(Ordering::Relaxed);
        snapshot.pending_coalesced_triggers =
            self.pending_coalesced_triggers.load(Ordering::Relaxed);
        snapshot.trigger_to_cycle_micros_count =
            self.trigger_to_cycle_micros_count.load(Ordering::Relaxed);
        snapshot.trigger_to_cycle_micros_sum =
            self.trigger_to_cycle_micros_sum.load(Ordering::Relaxed);
        snapshot.trigger_to_cycle_micros_max =
            self.trigger_to_cycle_micros_max.load(Ordering::Relaxed);
    }

    async fn set_handlers(&self, handlers: Vec<HandlerDiagnostic>) {
        self.snapshot.write().await.handlers = handlers;
    }

    async fn current_snapshot(&self) -> DiagnosticSnapshot {
        let mut snapshot = self.snapshot.read().await.clone();
        self.copy_counters(&mut snapshot);
        snapshot
    }

    fn trigger_pending(&self) {
        self.pending_coalesced_triggers.store(1, Ordering::Relaxed);
    }

    fn trigger_consumed(&self, elapsed: Duration) {
        let micros = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        self.pending_coalesced_triggers.store(0, Ordering::Relaxed);
        let _ = self.trigger_to_cycle_micros_count.fetch_update(
            Ordering::Relaxed,
            Ordering::Relaxed,
            |value| Some(value.saturating_add(1)),
        );
        let _ = self.trigger_to_cycle_micros_sum.fetch_update(
            Ordering::Relaxed,
            Ordering::Relaxed,
            |value| Some(value.saturating_add(micros)),
        );
        self.trigger_to_cycle_micros_max
            .fetch_max(micros, Ordering::Relaxed);
    }

    fn clear_pending_trigger(&self) {
        self.pending_coalesced_triggers.store(0, Ordering::Relaxed);
    }

    fn apply_cache_shape(&self, entries: usize, serialized_bytes: usize) {
        self.apply_cache_entries.store(
            u64::try_from(entries).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
        self.apply_cache_serialized_bytes.store(
            u64::try_from(serialized_bytes).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
    }
}

pub(crate) struct ProductionController {
    plan: CompiledPlan,
    config: ProductionConfig,
    kube: KubeRuntimeClient,
    diagnostics: Arc<Diagnostics>,
    terminating: Arc<AtomicBool>,
    last_mutation: Mutex<Option<Instant>>,
    /// The live `resourceVersion` and desired-state digest of each
    /// resource's last successful apply, keyed by resource id. An existing
    /// object whose version and desired state both still match is skipped
    /// without even a dry-run.
    last_successful_apply: Mutex<BTreeMap<String, (String, String)>>,
    /// `None` for a domain with no declared handlers (no isolate, no
    /// background writer task, no DNS resolver ever built). `Some` is
    /// behind a `Mutex` for interior mutability -- every `&self` reconcile
    /// method needs `&mut` access to run one dispatch cycle, and handler
    /// dispatch is itself serialized to global concurrency 1, so the lock
    /// is never contended.
    handler_runtime: Option<Mutex<crate::handlers::HandlerRuntime>>,
}

enum CycleControl {
    Terminate,
    Retry(&'static str),
}

/// Runs production mode until termination is requested.
///
/// # Errors
///
/// Returns an error if the configuration does not match the embedded IR,
/// the in-cluster Kubernetes configuration is unavailable, a required
/// startup file cannot be read, or the diagnostics listener cannot bind.
pub(crate) async fn run_production(
    plan: &CompiledPlan,
    config: ProductionConfig,
    handlers: &'static [(&'static str, &'static str)],
) -> Result<(), RuntimeError> {
    validate_production_config(plan, &config)?;
    let resolv_conf_contents = if plan
        .ir
        .handlers
        .iter()
        .any(|handler| !handler.egress.is_empty())
    {
        let bytes = crate::read_bounded_file(
            std::path::Path::new(RESOLV_CONF_PATH),
            RESOLV_CONF_MAX_BYTES,
            "resolv.conf",
        )?;
        Some(
            String::from_utf8(bytes)
                .map_err(|_| RuntimeError::Configuration("resolv.conf is not UTF-8".into()))?,
        )
    } else {
        None
    };
    crate::install_rustls_provider()?;
    let mut kube_config = Config::incluster().map_err(|error| {
        RuntimeError::Configuration(format!("in-cluster Kubernetes configuration: {error}"))
    })?;
    kube_config.connect_timeout = Some(Duration::from_secs(5));
    kube_config.read_timeout = Some(Duration::from_secs(15));
    kube_config.write_timeout = Some(Duration::from_secs(15));
    kube_config.default_retry = false;
    let client = Client::try_from(kube_config)
        .map_err(|error| RuntimeError::Configuration(error.to_string()))?;
    run_production_with_client(
        plan,
        config,
        client,
        resolv_conf_contents.as_deref(),
        handlers,
    )
    .await
}

async fn run_production_with_client(
    plan: &CompiledPlan,
    config: ProductionConfig,
    client: Client,
    resolv_conf_contents: Option<&str>,
    handlers: &'static [(&'static str, &'static str)],
) -> Result<(), RuntimeError> {
    let diagnostics = Arc::new(Diagnostics::new(&plan.ir.domain.id, &plan.ir_digest));
    let listener = tokio::net::TcpListener::bind(config.diagnostics_bind)
        .await
        .map_err(|error| RuntimeError::Configuration(format!("diagnostics listener: {error}")))?;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    spawn_diagnostics(listener, diagnostics.clone(), shutdown_rx.clone());
    let terminating = Arc::new(AtomicBool::new(false));
    spawn_shutdown_listener(shutdown_tx.clone(), terminating.clone());

    let handler_runtime = if plan.ir.handlers.is_empty() {
        None
    } else {
        let mut runtime = crate::handlers::HandlerRuntime::new(
            plan,
            handlers,
            crate::handlers::handler_field_manager(&plan.ir.domain.id),
            Duration::from_millis(config.base_backoff_millis),
            Duration::from_millis(config.max_backoff_millis),
            resolv_conf_contents,
        )?;
        runtime.seed_from_annotations(plan, &client).await;
        Some(Mutex::new(runtime))
    };

    let controller = ProductionController {
        plan: plan.clone(),
        kube: KubeRuntimeClient::from_client(
            client,
            plan.ir.domain.budgets.max_concurrent_requests,
            &plan.ir.domain.id,
        ),
        diagnostics,
        terminating,
        last_mutation: Mutex::new(None),
        last_successful_apply: Mutex::new(BTreeMap::new()),
        handler_runtime,
        config,
    };
    let result = controller.run(shutdown_rx).await;
    let _ = shutdown_tx.send(true);
    result
}

fn validate_production_config(
    plan: &CompiledPlan,
    config: &ProductionConfig,
) -> Result<(), RuntimeError> {
    if plan.ir.test_only {
        return Err(RuntimeError::Configuration(
            "test-only IR cannot run in production mode".into(),
        ));
    }
    if config.ir_digest != plan.ir_digest {
        return Err(RuntimeError::Configuration(
            "production IR digest does not match the validated embedded IR".into(),
        ));
    }
    if !(100..=MAX_POLL_MILLIS).contains(&config.poll_interval_millis)
        || !(100..=10_000).contains(&config.base_backoff_millis)
        || config.max_backoff_millis < config.base_backoff_millis
        || config.max_backoff_millis > MAX_BACKOFF_MILLIS
        || !(10..=MAX_MUTATION_INTERVAL_MILLIS).contains(&config.min_mutation_interval_millis)
    {
        return Err(RuntimeError::Configuration(
            "production polling, retry, or mutation-rate bounds are invalid".into(),
        ));
    }
    Ok(())
}

/// Whether the plan needs the domain's rollout key: only an observed
/// sensitive input contributes keyed (HMAC) material to a rollout revision.
fn requires_rollout_key(plan: &CompiledPlan) -> bool {
    plan.ir
        .inputs
        .iter()
        .any(|input| matches!(input.mode, InputMode::Observed) && input.sensitive)
}

/// The control-namespace Secret holding the domain's rollout key.
fn rollout_key_secret_name(domain_id: &str) -> String {
    format!("apsides-rollout-key-{domain_id}")
}

/// Validates the rollout-key Secret's data: exactly the keys `keyId` (a
/// DNS-name-shaped UTF-8 identifier) and `key` (exactly
/// [`ROLLOUT_KEY_BYTES`] bytes). Errors never include Secret content.
fn rollout_key_from_secret(secret: &Secret) -> Result<RolloutKey, RuntimeError> {
    let malformed = || RuntimeError::Kubernetes("rollout-key-malformed".into());
    let data = secret.data.as_ref().ok_or_else(malformed)?;
    let id = data
        .get("keyId")
        .and_then(|value| std::str::from_utf8(&value.0).ok())
        .filter(|id| valid_rollout_key_id(id))
        .ok_or_else(malformed)?;
    let key = data.get("key").ok_or_else(malformed)?;
    if key.0.len() != ROLLOUT_KEY_BYTES || data.len() != 2 {
        return Err(malformed());
    }
    Ok(RolloutKey {
        id: id.to_owned(),
        bytes: key.0.clone(),
    })
}

fn valid_rollout_key_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_ROLLOUT_KEY_ID_BYTES
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'.')
        })
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
}

impl ProductionController {
    /// Whether shutdown has been requested -- checked by
    /// `handlers::HandlerRuntime` (which does not otherwise touch this
    /// struct's fields) immediately before dispatching a handler
    /// invocation, so a shutdown in progress never starts a new one.
    pub(crate) fn is_terminating(&self) -> bool {
        self.terminating.load(Ordering::Acquire)
    }

    async fn run(&self, mut shutdown: watch::Receiver<bool>) -> Result<(), RuntimeError> {
        let mut attempt = 0_u32;
        let mut last_reason: Option<String> = None;
        let mut pending_trigger: Option<Instant> = None;
        loop {
            if *shutdown.borrow() {
                self.diagnostics.clear_pending_trigger();
                self.diagnostics
                    .update(
                        DiagnosticPhase::Draining,
                        CacheState::Pending,
                        &[],
                        Some("termination-requested"),
                    )
                    .await;
                return Ok(());
            }

            if let Some(enqueued) = pending_trigger.take() {
                self.diagnostics.trigger_consumed(enqueued.elapsed());
            }

            let conditions = match self.cycle().await {
                Ok(conditions) => conditions,
                Err(CycleControl::Terminate) => return Ok(()),
                Err(CycleControl::Retry(reason)) => {
                    self.retry(&mut attempt, reason, &mut shutdown).await?;
                    continue;
                }
            };
            self.record_cycle(&conditions, &mut last_reason).await;
            if !conditions.is_empty() {
                self.wait_to_retry(&mut attempt, &mut shutdown).await?;
                continue;
            }
            attempt = 0;

            let timeout = Duration::from_millis(self.config.poll_interval_millis);
            tokio::select! {
                _ = shutdown.changed() => {}
                watched = self.kube.wait_for_named_change(&self.plan.ir.inputs, timeout) => {
                    if watched.is_err() {
                        self.diagnostics.watch_recoveries.fetch_add(1, Ordering::Relaxed);
                        self.retry(&mut attempt, "watch-recovery", &mut shutdown).await?;
                    } else {
                        pending_trigger = Some(Instant::now());
                        self.diagnostics.trigger_pending();
                    }
                }
            }
        }
    }

    async fn cycle(&self) -> Result<Vec<RuntimeCondition>, CycleControl> {
        let key = self
            .rollout_key()
            .await
            .map_err(|_| CycleControl::Retry("rollout-key-unavailable"))?;
        let conditions = self
            .reconcile(key.as_ref())
            .await
            .map_err(|error| match error {
                RuntimeError::Terminating => CycleControl::Terminate,
                _ => CycleControl::Retry("reconciliation-failed"),
            })?;
        self.diagnostics
            .reconciliations
            .fetch_add(1, Ordering::Relaxed);
        Ok(conditions)
    }

    async fn record_cycle(
        &self,
        conditions: &[RuntimeCondition],
        last_reason: &mut Option<String>,
    ) {
        let reason = conditions
            .first()
            .map(|condition| condition.reason_code.clone());
        self.diagnostics
            .update(
                DiagnosticPhase::Ready,
                CacheState::Synchronized,
                conditions,
                reason.as_deref(),
            )
            .await;
        if let Some(handler_runtime) = &self.handler_runtime {
            let statuses = handler_runtime.lock().await.statuses();
            self.diagnostics
                .set_handlers(
                    statuses
                        .into_iter()
                        .map(|status| HandlerDiagnostic {
                            id: status.id,
                            last_run_millis_ago: status.last_run_millis_ago,
                            last_error_code: status.last_error_code,
                            queue_depth: status.queue_depth,
                        })
                        .collect(),
                )
                .await;
        }
        if reason != *last_reason {
            let _ = writeln!(
                std::io::stderr().lock(),
                "{}",
                serde_json::json!({
                    "domain": self.plan.ir.domain.id,
                    "irDigest": self.plan.ir_digest,
                    "status": if reason.is_some() { "degraded" } else { "ready" },
                    "reasonCode": reason.as_deref(),
                })
            );
            *last_reason = reason;
        }
    }

    async fn retry(
        &self,
        attempt: &mut u32,
        reason: &'static str,
        shutdown: &mut watch::Receiver<bool>,
    ) -> Result<(), RuntimeError> {
        self.diagnostics
            .update(
                DiagnosticPhase::Degraded,
                CacheState::Pending,
                &[],
                Some(reason),
            )
            .await;
        self.wait_to_retry(attempt, shutdown).await
    }

    // A completed degraded cycle already recorded its synchronized cache and
    // specific conditions. Waiting must not replace those with an API failure.
    async fn wait_to_retry(
        &self,
        attempt: &mut u32,
        shutdown: &mut watch::Receiver<bool>,
    ) -> Result<(), RuntimeError> {
        self.diagnostics.errors.fetch_add(1, Ordering::Relaxed);
        let shift = (*attempt).min(16);
        let exponential = self
            .config
            .base_backoff_millis
            .saturating_mul(1_u64 << shift);
        let capped = exponential.min(self.config.max_backoff_millis);
        let jitter_bound = capped / 4 + 1;
        let jitter = (u64::from(*attempt).wrapping_mul(2_654_435_761)
            ^ self.plan.ir.domain.id.len() as u64)
            % jitter_bound;
        *attempt = attempt.saturating_add(1);
        tokio::select! {
            () = tokio::time::sleep(Duration::from_millis(capped.saturating_add(jitter))) => Ok(()),
            _ = shutdown.changed() => Ok(()),
        }
    }

    /// Reads the domain's rollout key from its control-namespace Secret,
    /// fresh every cycle so a rotated key takes effect without a restart.
    /// `None` (and no API call) when the plan has no observed sensitive
    /// input.
    async fn rollout_key(&self) -> Result<Option<RolloutKey>, RuntimeError> {
        if !requires_rollout_key(&self.plan) {
            return Ok(None);
        }
        let domain = &self.plan.ir.domain;
        let api: Api<Secret> = Api::namespaced(self.kube.client.clone(), &domain.control_namespace);
        // The API error is discarded, not interpolated: its body could
        // reflect Secret material.
        let secret = api
            .get(&rollout_key_secret_name(&domain.id))
            .await
            .map_err(|_| RuntimeError::Kubernetes("rollout-key-lookup-failed".into()))?;
        rollout_key_from_secret(&secret).map(Some)
    }

    async fn reconcile(
        &self,
        key: Option<&RolloutKey>,
    ) -> Result<Vec<RuntimeCondition>, RuntimeError> {
        let mut applied = BTreeSet::new();
        let mut conditions = Vec::new();
        // The uid this very cycle's reconciler apply observed for each
        // handler output, keyed by the output's resource id -- NOT
        // re-derived from a later, separate GET. `commit_handler_outputs`
        // binds its commit to this value so a handler output replaced
        // (deleted and recreated under the same name) while the handler
        // ran can never receive that handler's data.
        let mut output_uids = BTreeMap::new();

        for resource in self
            .plan
            .ir
            .resources
            .iter()
            .filter(|resource| resource.kind == "ConfigMap")
        {
            match self.apply(resource, &resource.desired).await {
                Ok(uid) => {
                    if resource.handler_output {
                        output_uids.insert(resource.id.clone(), uid);
                    }
                    applied.insert(resource.id.clone());
                }
                Err(RuntimeError::Terminating) => return Err(RuntimeError::Terminating),
                Err(error) => conditions.push(condition_for(resource, &error)),
            }
        }

        let current = crate::collect_observations(&self.plan, &applied, &self.kube).await?;
        if let Some(handler_runtime) = &self.handler_runtime {
            let mut handler_runtime = handler_runtime.lock().await;
            let new_conditions = handler_runtime
                .run_cycle(
                    &self.plan,
                    &current,
                    &applied,
                    &output_uids,
                    &self.kube.client,
                    self,
                )
                .await?;
            conditions.extend(new_conditions);
        }
        for resource in self
            .plan
            .ir
            .resources
            .iter()
            .filter(|resource| resource.kind != "ConfigMap")
        {
            let reacts = self
                .plan
                .ir
                .reactions
                .iter()
                .any(|reaction| reaction.target == resource.id);
            let mut desired = resource.desired.clone();
            if reacts {
                let snapshots = snapshots(&self.plan, &current, &applied);
                match evaluate_rollout(&self.plan, &resource.id, &snapshots, key)
                    .map_err(|error| RuntimeError::Plan(error.to_string()))?
                {
                    RolloutOutcome::Ready { revision } => insert_revision(&mut desired, &revision)?,
                    RolloutOutcome::Blocked {
                        input_id: _,
                        reason,
                    } => {
                        conditions.push(RuntimeCondition {
                            reason_code: format!("input-{}", block_reason(&reason)),
                            resource_name: Some(resource.id.clone()),
                        });
                        continue;
                    }
                }
            }
            match self.apply(resource, &desired).await {
                Ok(_uid) => {}
                Err(RuntimeError::Terminating) => return Err(RuntimeError::Terminating),
                Err(error) => conditions.push(condition_for(resource, &error)),
            }
        }
        conditions.truncate(MAX_DIAGNOSTIC_CONDITIONS);
        Ok(conditions)
    }

    /// Applies `desired` for `resource` and returns the live object's uid.
    ///
    /// An exact-name list decides the path: an absent object is created
    /// with a create-only apply bound to the list's `resourceVersion`; an
    /// existing object is updated only when the reconciler's field manager
    /// already holds exact `Apply` ownership of it, and is otherwise left
    /// untouched with an `ownership-conflict` error.
    async fn apply(&self, resource: &Resource, desired: &Value) -> Result<String, RuntimeError> {
        if self.is_terminating() {
            return Err(RuntimeError::Terminating);
        }
        let api = self.kube.resource_api(resource)?;
        let selector = format!("metadata.name={}", resource.name);
        let mut listed = api
            .list(&ListParams::default().fields(&selector))
            .await
            .map_err(|_| {
                RuntimeError::Kubernetes(format!(
                    "ownership-preflight:{}/{}",
                    resource.kind, resource.name
                ))
            })?;
        if listed
            .metadata
            .continue_
            .as_deref()
            .is_some_and(|value| !value.is_empty())
            || listed.items.len() > 1
        {
            return Err(RuntimeError::Kubernetes(format!(
                "ownership-preflight-invalid:{}/{}",
                resource.kind, resource.name
            )));
        }
        let manager = &self.kube.field_manager;
        let applied = if let Some(existing) = listed.items.pop() {
            let (uid, _version) =
                validate_existing_owner(&existing, resource, manager).map_err(|_| {
                    RuntimeError::Kubernetes(format!(
                        "ownership-conflict:{}/{}",
                        resource.kind, resource.name
                    ))
                })?;
            apply_existing_bound(self, &api, resource, desired, &uid, existing, manager).await?
        } else {
            self.mutation_spacing().await;
            let created = apply_absent(
                self,
                &api,
                resource,
                desired,
                listed.metadata.resource_version.as_deref(),
            )
            .await?;
            self.diagnostics.mutations.fetch_add(1, Ordering::Relaxed);
            created
        };
        let uid = applied
            .metadata
            .uid
            .clone()
            .filter(|uid| !uid.is_empty())
            .ok_or_else(|| {
                RuntimeError::Kubernetes(format!(
                    "applied-object-missing-uid:{}/{}",
                    resource.kind, resource.name
                ))
            })?;
        self.remember_successful_apply(resource, desired, &applied)
            .await?;
        Ok(uid)
    }

    async fn mutation_spacing(&self) {
        let mut last = self.last_mutation.lock().await;
        if let Some(previous) = *last {
            let minimum = Duration::from_millis(self.config.min_mutation_interval_millis);
            if let Some(remaining) = minimum.checked_sub(previous.elapsed()) {
                tokio::time::sleep(remaining).await;
            }
        }
        *last = Some(Instant::now());
    }

    async fn successful_apply_is_current(
        &self,
        resource: &Resource,
        desired: &Value,
        existing: &DynamicObject,
    ) -> Result<bool, RuntimeError> {
        let version = existing
            .metadata
            .resource_version
            .as_deref()
            .filter(|version| !version.is_empty() && *version != "0")
            .ok_or_else(|| RuntimeError::Plan("live target resourceVersion is missing".into()))?;
        let desired_digest = compiler_core::digest(desired)
            .map_err(|error| RuntimeError::Plan(error.to_string()))?;
        Ok(self
            .last_successful_apply
            .lock()
            .await
            .get(&resource.id)
            .is_some_and(|(cached_version, cached_digest)| {
                cached_version == version && cached_digest == &desired_digest
            }))
    }

    async fn remember_successful_apply(
        &self,
        resource: &Resource,
        desired: &Value,
        applied: &DynamicObject,
    ) -> Result<(), RuntimeError> {
        let version = applied
            .metadata
            .resource_version
            .clone()
            .filter(|version| !version.is_empty() && version != "0")
            .ok_or_else(|| {
                RuntimeError::Plan("applied target resourceVersion is missing".into())
            })?;
        let desired_digest = compiler_core::digest(desired)
            .map_err(|error| RuntimeError::Plan(error.to_string()))?;
        let mut cache = self.last_successful_apply.lock().await;
        cache.insert(resource.id.clone(), (version, desired_digest));
        let retained = cache
            .iter()
            .map(|(resource_id, (resource_version, desired_digest))| {
                serde_json::json!({
                    "resourceId": resource_id,
                    "resourceVersion": resource_version,
                    "desiredDigest": desired_digest,
                })
            })
            .collect::<Vec<_>>();
        let serialized_bytes = serde_json::to_vec(&retained)
            .map_err(|error| RuntimeError::Plan(error.to_string()))?
            .len();
        self.diagnostics
            .apply_cache_shape(cache.len(), serialized_bytes);
        Ok(())
    }
}

/// Creates an absent object with a strict, create-only server-side apply:
/// carrying the empty exact-name list's own nonzero `resourceVersion`
/// makes the apply conflict if any object of this identity appears before
/// either the dry-run or the real request.
async fn apply_absent(
    controller: &ProductionController,
    api: &Api<DynamicObject>,
    resource: &Resource,
    desired: &Value,
    list_version: Option<&str>,
) -> Result<DynamicObject, RuntimeError> {
    let list_version = list_version
        .filter(|value| !value.is_empty() && *value != "0")
        .ok_or_else(|| {
            RuntimeError::Kubernetes(format!(
                "empty-list-version-invalid:{}/{}",
                resource.kind, resource.name
            ))
        })?;
    let request = conditional_apply_request(
        desired,
        &resource.name,
        &resource.namespace,
        &controller.kube.field_manager,
        resource.force,
        ApplyPrecondition::Absent {
            list_resource_version: list_version,
        },
    )?;
    api.patch(
        &resource.name,
        &request.dry_run_params(),
        &Patch::Apply(request.payload()),
    )
    .await
    .map_err(|error| write_api_error("conditional-create-dry-run", resource, &error))?;
    if controller.is_terminating() {
        return Err(RuntimeError::Terminating);
    }
    let created = api
        .patch(
            &resource.name,
            request.params(),
            &Patch::Apply(request.payload()),
        )
        .await
        .map_err(|error| write_api_error("conditional-create-apply", resource, &error))?;
    validate_exact_apply_owner(
        &created,
        resource,
        &controller.kube.field_manager,
        "conditional create",
    )?;
    Ok(created)
}

/// Updates an existing object, already known to be the controller's own,
/// with a strict server-side apply preconditioned on `expected_uid` and
/// the object's current `resourceVersion`, so a replacement or concurrent
/// update between the read and the write makes the write conflict instead
/// of landing on the wrong object.
///
/// Callers establish that the object is the controller's own before
/// calling: the reconciler by its field manager's exact `Apply` ownership
/// (`validate_existing_owner`), a handler commit by the uid this cycle's
/// reconciler apply observed. `field_manager` is the manager this write is
/// made under -- the reconciler's own, or `apsides-handler-<domainId>` for
/// a handler commit.
///
/// `last_successful_apply`'s cache-skip is keyed only by resource id, not
/// by `field_manager`, so a resource written by two different managers
/// (a handler output: metadata by the reconciler, `data` by the handler)
/// shares one cache slot -- interleaving between the two managers just
/// occasionally misses the early-exit and falls through to an extra
/// dry-run round-trip; `already_owned`/the dry-run-vs-existing comparison
/// below are both scoped to `field_manager` and stay correct regardless.
async fn apply_existing_bound(
    controller: &ProductionController,
    api: &Api<DynamicObject>,
    resource: &Resource,
    desired: &Value,
    expected_uid: &str,
    existing: DynamicObject,
    field_manager: &str,
) -> Result<DynamicObject, RuntimeError> {
    if existing.metadata.name.as_deref() != Some(resource.name.as_str())
        || existing.metadata.namespace.as_deref() != Some(resource.namespace.as_str())
        || existing.metadata.uid.as_deref() != Some(expected_uid)
    {
        return Err(RuntimeError::Kubernetes(format!(
            "object-uid-mismatch:{}/{}",
            resource.kind, resource.name
        )));
    }
    let version = existing
        .metadata
        .resource_version
        .as_deref()
        .filter(|version| !version.is_empty() && *version != "0")
        .ok_or_else(|| {
            RuntimeError::Kubernetes(format!(
                "object-version-missing:{}/{}",
                resource.kind, resource.name
            ))
        })?;
    let already_owned =
        validate_exact_apply_owner(&existing, resource, field_manager, "ownership preflight")
            .is_ok();
    if already_owned
        && controller
            .successful_apply_is_current(resource, desired, &existing)
            .await?
    {
        return Ok(existing);
    }
    let request = conditional_apply_request(
        desired,
        &resource.name,
        &resource.namespace,
        field_manager,
        resource.force,
        ApplyPrecondition::Existing {
            uid: expected_uid,
            resource_version: version,
        },
    )?;
    let projected = api
        .patch(
            &resource.name,
            &request.dry_run_params(),
            &Patch::Apply(request.payload()),
        )
        .await
        .map_err(|error| write_api_error("conditional-dry-run", resource, &error))?;
    if already_owned && normalized_object(&existing)? == normalized_object(&projected)? {
        return Ok(existing);
    }
    controller.mutation_spacing().await;
    if controller.is_terminating() {
        return Err(RuntimeError::Terminating);
    }
    let applied = api
        .patch(
            &resource.name,
            request.params(),
            &Patch::Apply(request.payload()),
        )
        .await
        .map_err(|error| write_api_error("conditional-apply", resource, &error))?;
    if applied.metadata.uid.as_deref() != Some(expected_uid) {
        return Err(RuntimeError::Kubernetes(format!(
            "conditional-apply-uid-mismatch:{}/{}",
            resource.kind, resource.name
        )));
    }
    validate_exact_apply_owner(&applied, resource, field_manager, "conditional apply")?;
    controller
        .diagnostics
        .mutations
        .fetch_add(1, Ordering::Relaxed);
    Ok(applied)
}

/// Commits one successful handler invocation's buffered output writes.
///
/// One server-side apply per output the handler *declared*
/// (`handler_outputs`, not just the ones it actually wrote this
/// invocation), each containing that output's *complete* `data` map plus
/// the `apsides.dev/handler-input-revision` annotation. An output the
/// handler wrote this invocation gets exactly the keys `written` holds for
/// it; an output it did **not** write is re-applied with the handler's own
/// previously-written live `data` unchanged, so the annotation stamp never
/// drops data a previous invocation already wrote there.
///
/// Every commit goes through [`apply_existing_bound`] -- the same
/// uid/resourceVersion-preconditioned write reconciler updates use -- under
/// `field_manager` (`apsides-handler-<domainId>`, distinct from the
/// reconciler's own manager). `controller.is_terminating()` is checked
/// before each output's commit, not just once for the whole batch, so a
/// shutdown mid-commit stops as early as possible.
///
/// If any output's commit fails, the whole invocation counts as failed
/// (the caller does not advance `known_revision` or clear backoff) --
/// outputs already committed earlier in this same call keep whatever they
/// were just given, rather than being rolled back. That does not leave a
/// silently-inconsistent "done" state: every declared output must record
/// the *same* revision for the handler to ever be treated as up to date
/// again (`HandlerRuntime::seed_from_annotations`/`outputs_still_agree`),
/// so a partial commit here always shows up as "must re-run", not as
/// success.
///
/// Returns the committed `uid` of every output actually committed, keyed
/// by output id, for the caller to refresh `HandlerState::output_uids`.
///
/// `output_uids` binds each output to the uid *this reconcile cycle's own
/// reconciler apply* observed for it (see `reconcile`'s `output_uids`
/// map) -- never a uid re-derived from this function's own GET of the
/// live object, which would make the uid precondition trivially true
/// against itself. That binding is also what establishes the object as
/// the controller's own: the reconciler only returns a uid for an object
/// it created or already owned. If the live object's uid no longer
/// matches, the output was deleted and recreated (or otherwise replaced)
/// while the handler ran, and the commit is refused with a
/// `handler-output-replaced` error instead of silently writing the
/// handler's data into the replacement object; the caller retries the
/// same event next cycle, once the reconciler has observed the
/// replacement afresh.
///
/// # Errors
///
/// Returns `Err` if an output id is undeclared, has no backing resource or
/// no bound uid from this cycle, if the live object's uid no longer
/// matches that bound uid (`handler-output-replaced`), or if any step of
/// its commit fails -- including `RuntimeError::Terminating` if shutdown
/// was requested.
pub(crate) async fn commit_handler_outputs(
    controller: &ProductionController,
    handler_outputs: &[String],
    outputs_by_id: &BTreeMap<String, compiler_core::Output>,
    field_manager: &str,
    written: &crate::handlers::BufferedWrites,
    revision: &str,
    output_uids: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, RuntimeError> {
    let mut committed_uids = BTreeMap::new();
    for output_id in handler_outputs {
        if controller.is_terminating() {
            return Err(RuntimeError::Terminating);
        }
        let output = outputs_by_id.get(output_id).ok_or_else(|| {
            RuntimeError::Plan(format!("undeclared handler output id {output_id:?}"))
        })?;
        let resource = controller
            .plan
            .ir
            .resources
            .iter()
            .find(|resource| resource.id == *output_id)
            .ok_or_else(|| {
                RuntimeError::Plan(format!(
                    "no backing resource for handler output {output_id:?}"
                ))
            })?;
        let bound_uid = output_uids
            .get(output_id)
            .filter(|uid| !uid.is_empty())
            .ok_or_else(|| {
                RuntimeError::Kubernetes(format!(
                    "handler-output-uid-unbound:{}/{}",
                    resource.kind, resource.name
                ))
            })?;
        let api = controller.kube.resource_api(resource)?;
        // The raw `kube::Error` is discarded, not interpolated: an API
        // error body can echo back request/response content, and this
        // reason ends up in the diagnostics conditions list -- the same
        // discipline `write_api_error` and the reconciler's own
        // ownership-preflight LIST apply to every other Kubernetes error
        // this module surfaces.
        let existing = api.get(&output.name).await.map_err(|_error| {
            RuntimeError::Kubernetes(format!(
                "handler-output-read-failed:{}/{}",
                resource.kind, resource.name
            ))
        })?;
        if existing.metadata.uid.as_deref() != Some(bound_uid.as_str()) {
            return Err(RuntimeError::Kubernetes(format!(
                "handler-output-replaced:{}/{}",
                resource.kind, resource.name
            )));
        }
        let data: serde_json::Map<String, Value> = written.get(output_id).map_or_else(
            || handler_owned_data_keys(&existing, field_manager),
            |keys| {
                keys.iter()
                    .map(|(key, value)| (key.clone(), Value::String(value.clone())))
                    .collect()
            },
        );
        let desired = serde_json::json!({
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "metadata": {
                "name": output.name,
                "namespace": output.namespace,
                "annotations": {
                    crate::handlers::HANDLER_INPUT_REVISION_ANNOTATION: revision,
                },
            },
            "data": Value::Object(data),
        });
        let applied = apply_existing_bound(
            controller,
            &api,
            resource,
            &desired,
            bound_uid,
            existing,
            field_manager,
        )
        .await?;
        controller
            .remember_successful_apply(resource, &desired, &applied)
            .await?;
        let applied_uid = applied
            .metadata
            .uid
            .clone()
            .filter(|uid| !uid.is_empty())
            .unwrap_or_else(|| bound_uid.clone());
        committed_uids.insert(output_id.clone(), applied_uid);
    }
    Ok(committed_uids)
}

/// The subset of `existing`'s live `data` map that `field_manager`
/// currently owns, read from `existing`'s own `managedFields` rather than
/// assumed -- the actual writeOutput contract (see
/// `docs/reference/IR-CONTRACT.md`): re-applying an output a handler did
/// not write this invocation re-asserts only the handler's own
/// previously-written keys, never a foreign field manager's keys, so the
/// handler never becomes a co-owner of data another writer put there.
///
/// Empty (no keys, or no matching `Apply` entry) when the handler has
/// never written this output before -- there is nothing yet for it to
/// own.
fn handler_owned_data_keys(
    existing: &DynamicObject,
    field_manager: &str,
) -> serde_json::Map<String, Value> {
    let owned_keys: BTreeSet<String> =
        manager_main_resource_entries(existing, field_manager, "Apply")
            .into_iter()
            .filter_map(|entry| entry.fields_v1.as_ref())
            .filter_map(|fields| fields.0.get("f:data"))
            .filter_map(Value::as_object)
            .flat_map(serde_json::Map::keys)
            .filter_map(|key| key.strip_prefix("f:"))
            .map(str::to_owned)
            .collect();
    let live_data = existing.data.get("data").and_then(Value::as_object);
    owned_keys
        .into_iter()
        .filter_map(|key| {
            let value = live_data?.get(&key)?.clone();
            Some((key, value))
        })
        .collect()
}

fn snapshots(
    plan: &CompiledPlan,
    observations: &BTreeMap<String, Observation>,
    applied: &BTreeSet<String>,
) -> BTreeMap<String, InputSnapshot> {
    observations
        .iter()
        .map(|(id, observation)| {
            let snapshot = match observation {
                Observation::Available { data, .. } => InputSnapshot::Available {
                    data: Value::Object(
                        data.iter()
                            .map(|(key, value)| (key.clone(), Value::String(value.clone())))
                            .collect(),
                    ),
                    authoritative_applied: plan
                        .ir
                        .inputs
                        .iter()
                        .find(|input| input.id == *id)
                        .is_none_or(|input| {
                            matches!(input.mode, InputMode::Observed | InputMode::Output)
                                || input
                                    .managed_resource_id
                                    .as_ref()
                                    .is_some_and(|resource| applied.contains(resource))
                        }),
                },
                Observation::Missing => InputSnapshot::Missing,
                Observation::Unauthorized => InputSnapshot::Unauthorized,
                Observation::Unavailable(_) => InputSnapshot::Unavailable,
                Observation::Invalid(_) => InputSnapshot::Invalid,
            };
            (id.clone(), snapshot)
        })
        .collect()
}

fn write_api_error(operation: &str, resource: &Resource, error: &kube::Error) -> RuntimeError {
    // API messages may contain desired or observed values. Preserve only the status category.
    let category = match error {
        kube::Error::Api(response) if response.code == 409 => "field-or-version-conflict",
        kube::Error::Api(response) if response.code == 401 || response.code == 403 => {
            "write-unauthorized"
        }
        kube::Error::Api(response) if response.code == 422 => "write-invalid",
        _ => "write-unavailable",
    };
    RuntimeError::Kubernetes(format!(
        "{operation}:{category}:{}/{}",
        resource.kind, resource.name
    ))
}

fn condition_for(resource: &Resource, error: &RuntimeError) -> RuntimeCondition {
    let reason = match error {
        RuntimeError::Kubernetes(message) if message.starts_with("ownership-conflict:") => {
            "ownership-conflict"
        }
        RuntimeError::Kubernetes(message) if message.contains("conflict") => {
            "field-or-version-conflict"
        }
        RuntimeError::Kubernetes(message) if message.contains("write-unauthorized") => {
            "kubernetes-write-unauthorized"
        }
        RuntimeError::Kubernetes(message) if message.contains("write-invalid") => {
            "kubernetes-write-invalid"
        }
        RuntimeError::Kubernetes(_) => "kubernetes-write-unavailable",
        RuntimeError::Configuration(_) => "runtime-configuration-invalid",
        RuntimeError::Plan(_) => "runtime-plan-invalid",
        RuntimeError::Terminating => "termination-requested",
        RuntimeError::Output(_) => "runtime-output-unavailable",
    };
    RuntimeCondition {
        reason_code: reason.into(),
        resource_name: Some(resource.id.clone()),
    }
}

fn spawn_shutdown_listener(shutdown: watch::Sender<bool>, terminating: Arc<AtomicBool>) {
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            if let Ok(mut terminate) =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            {
                tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = terminate.recv() => {} }
            } else {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
        #[cfg(not(unix))]
        let _ = tokio::signal::ctrl_c().await;
        terminating.store(true, Ordering::Release);
        let _ = shutdown.send(true);
    });
}

fn spawn_diagnostics(
    listener: tokio::net::TcpListener,
    diagnostics: Arc<Diagnostics>,
    mut shutdown: watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() { return; }
                }
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else {
                        diagnostics.errors.fetch_add(1, Ordering::Relaxed);
                        continue;
                    };
                    let state = diagnostics.clone();
                    tokio::spawn(async move {
                        let service = service_fn(move |request| diagnostics_response(request, state.clone()));
                        let _ = hyper::server::conn::http1::Builder::new()
                            .serve_connection(TokioIo::new(stream), service).await;
                    });
                }
            }
        }
    });
}

async fn diagnostics_response<B>(
    request: Request<B>,
    diagnostics: Arc<Diagnostics>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let snapshot = diagnostics.current_snapshot().await;
    let (status, body) = match request.uri().path() {
        "/livez" => (StatusCode::OK, serde_json::json!({"live": true})),
        "/readyz" if snapshot.phase == DiagnosticPhase::Ready => {
            (StatusCode::OK, serde_json::json!({"ready": true}))
        }
        "/readyz" => (
            StatusCode::SERVICE_UNAVAILABLE,
            serde_json::json!({"ready": false}),
        ),
        "/status" => (
            StatusCode::OK,
            serde_json::to_value(snapshot)
                .unwrap_or_else(|_| serde_json::json!({"status":"unavailable"})),
        ),
        _ => (
            StatusCode::NOT_FOUND,
            serde_json::json!({"status":"not-found"}),
        ),
    };
    let mut response = Response::new(Full::new(Bytes::from(body.to_string())));
    *response.status_mut() = status;
    response.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        hyper::header::HeaderValue::from_static("application/json"),
    );
    Ok(response)
}

#[cfg(test)]
mod tests {
    type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
    use super::*;
    use compiler_core::{CompiledPlan, parse_and_validate};
    use http::{Method, Response};
    use http_body_util::BodyExt;
    use k8s_openapi::ByteString;
    use kube::client::Body;
    use serde_json::json;
    use std::{collections::VecDeque, sync::Mutex as StdMutex};
    use tower::service_fn;

    #[test]
    fn write_diagnostics_preserve_status_categories_without_api_values() -> TestResult {
        let plan = plan()?;
        let resource = &plan.ir.resources[0];
        for (code, expected) in [
            (409, "field-or-version-conflict"),
            (401, "kubernetes-write-unauthorized"),
            (403, "kubernetes-write-unauthorized"),
            (422, "kubernetes-write-invalid"),
            (500, "kubernetes-write-unavailable"),
        ] {
            let api_error = kube::Error::Api(
                kube::core::Status::failure("secret-canary-value", "secret-canary-value")
                    .with_code(code)
                    .boxed(),
            );
            let error = write_api_error("conditional-dry-run", resource, &api_error);
            assert_eq!(condition_for(resource, &error).reason_code, expected);
            assert!(!error.to_string().contains("secret-canary-value"));
        }
        Ok(())
    }

    type Calls = Arc<StdMutex<Vec<(Method, String, Value)>>>;

    fn plan_with_inputs(inputs: &Value) -> TestResult<CompiledPlan> {
        Ok(parse_and_validate(&json!({
            "schemaVersion":"apsides.dev/ir/v2", "testOnly":false,
            "domain":{"id":"example","namespace":"workload","controlNamespace":"control","clusterBinding":"cluster-a","policyRef":"platform/example","enforcement":"api-bound","minKubernetesVersion":"1.34","budgets":{"maxResources":8,"maxInputs":8,"maxReactions":8,"maxObjectBytes":262_144,"maxQueueDepth":8,"maxConcurrentRequests":2}},
            "resources":[{"id":"config","apiVersion":"v1","kind":"ConfigMap","name":"config","namespace":"workload","desired":{"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"config","namespace":"workload"},"data":{"value":"approved"}},"lifecycle":{"deletionPolicy":"orphan"},"source":{"file":"program.ts","line":1,"column":1}}],
            "inputs":inputs,"reactions":[],"handlers":[],"outputs":[],"provenance":{"compiler":"apsides/0.1","inputs":[{"path":"program.ts","sha256":"0000000000000000000000000000000000000000000000000000000000000000"}]}
        }).to_string())?)
    }

    fn plan() -> TestResult<CompiledPlan> {
        plan_with_inputs(&json!([]))
    }

    fn sensitive_plan() -> TestResult<CompiledPlan> {
        plan_with_inputs(&json!([
            {"id":"credentials","apiVersion":"v1","kind":"Secret","name":"credentials","namespace":"workload","mode":"observed","projection":["data"],"sensitive":true,"missing":"block-dependent-mutations","source":{"file":"program.ts","line":1,"column":1}}
        ]))
    }

    fn production_config(plan: &CompiledPlan) -> TestResult<ProductionConfig> {
        Ok(ProductionConfig {
            ir_digest: plan.ir_digest.clone(),
            poll_interval_millis: 100,
            base_backoff_millis: 100,
            max_backoff_millis: 1_000,
            min_mutation_interval_millis: 10,
            diagnostics_bind: "127.0.0.1:0".parse()?,
        })
    }

    fn owned_by(manager: &str) -> Value {
        json!([{"apiVersion":"v1","fieldsType":"FieldsV1","fieldsV1":{"f:data":{"f:value":{}}},"manager":manager,"operation":"Apply"}])
    }

    fn target_object(value: &str, uid: &str, rv: &str) -> Value {
        json!({"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"config","namespace":"workload","uid":uid,"resourceVersion":rv,
            "managedFields":owned_by("apsides-example")},"data":{"value":value}})
    }

    fn target_list(items: &[Value], rv: &str) -> Value {
        json!({"apiVersion":"v1","kind":"ConfigMapList","metadata":{"resourceVersion":rv},"items":items})
    }

    /// A fixture problem inside the mock transport, which itself cannot fail.
    type FixtureError = Box<dyn std::error::Error + Send + Sync>;

    /// The transport signature is infallible, so a fixture problem becomes a
    /// 500 naming it, which the assertions then report.
    fn fixture_failure(error: &FixtureError) -> Response<Body> {
        Response::builder()
            .status(500)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "fixtureError": error.to_string() })
                    .to_string()
                    .into_bytes(),
            ))
            .unwrap_or_else(|_| Response::new(Body::from(Vec::new())))
    }

    async fn wire_response(
        request: Request<Body>,
        responses: &StdMutex<VecDeque<Value>>,
        calls: &Calls,
    ) -> std::result::Result<Response<Body>, FixtureError> {
        let (parts, body) = request.into_parts();
        let bytes = body.collect().await?.to_bytes();
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        calls
            .lock()
            .map_err(|_| "wire call log is poisoned")?
            .push((parts.method, parts.uri.to_string(), value));
        let response = responses
            .lock()
            .map_err(|_| "queued responses are poisoned")?
            .pop_front()
            .ok_or("fixture ran out of queued responses")?;
        Ok(Response::builder()
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&response)?))?)
    }

    fn wire(responses: Vec<Value>) -> (Client, Calls) {
        let responses = Arc::new(StdMutex::new(VecDeque::from(responses)));
        let calls: Calls = Arc::default();
        let service = service_fn({
            let calls = calls.clone();
            move |request: Request<Body>| {
                let responses = responses.clone();
                let calls = calls.clone();
                async move {
                    Ok::<_, Infallible>(match wire_response(request, &responses, &calls).await {
                        Ok(response) => response,
                        Err(error) => fixture_failure(&error),
                    })
                }
            }
        });
        (Client::new(service, "control"), calls)
    }

    fn controller(plan: &CompiledPlan, client: Client) -> TestResult<ProductionController> {
        Ok(ProductionController {
            plan: plan.clone(),
            kube: KubeRuntimeClient::from_client(client, 2, "example"),
            diagnostics: Arc::new(Diagnostics::new(&plan.ir.domain.id, &plan.ir_digest)),
            terminating: Arc::new(AtomicBool::new(false)),
            last_mutation: Mutex::new(None),
            last_successful_apply: Mutex::new(BTreeMap::new()),
            handler_runtime: None,
            config: production_config(plan)?,
        })
    }

    #[test]
    fn backoff_and_poll_bounds_are_finite() {
        assert_eq!(MAX_POLL_MILLIS, 30_000);
        assert_eq!(MAX_BACKOFF_MILLIS, 60_000);
        assert_eq!(MAX_MUTATION_INTERVAL_MILLIS, 60_000);
    }

    #[test]
    fn production_config_must_match_the_embedded_ir_and_bounds() -> TestResult {
        let plan = plan()?;
        let config = production_config(&plan)?;
        validate_production_config(&plan, &config)?;

        let mut mismatched = config.clone();
        mismatched.ir_digest = format!("sha256:{}", "f".repeat(64));
        let error = validate_production_config(&plan, &mismatched)
            .err()
            .ok_or("a mismatched IR digest must be rejected")?;
        assert!(error.to_string().contains("IR digest"), "{error}");

        let mut unbounded = config.clone();
        unbounded.poll_interval_millis = MAX_POLL_MILLIS + 1;
        assert!(validate_production_config(&plan, &unbounded).is_err());
        let mut inverted = config;
        inverted.max_backoff_millis = inverted.base_backoff_millis - 1;
        assert!(validate_production_config(&plan, &inverted).is_err());
        Ok(())
    }

    fn rollout_secret(entries: &[(&str, &[u8])]) -> Secret {
        Secret {
            data: Some(
                entries
                    .iter()
                    .map(|(key, value)| ((*key).to_owned(), ByteString(value.to_vec())))
                    .collect(),
            ),
            ..Secret::default()
        }
    }

    #[test]
    fn rollout_key_secret_requires_exactly_a_key_id_and_32_byte_key() -> TestResult {
        let key = [7_u8; ROLLOUT_KEY_BYTES];
        let parsed =
            rollout_key_from_secret(&rollout_secret(&[("keyId", b"example"), ("key", &key)]))?;
        assert_eq!(parsed.id, "example");
        assert_eq!(parsed.bytes, key.to_vec());

        let short = [7_u8; ROLLOUT_KEY_BYTES - 1];
        let long = [7_u8; ROLLOUT_KEY_BYTES + 1];
        for entries in [
            vec![("keyId", b"example".as_slice()), ("key", short.as_slice())],
            vec![("keyId", b"example".as_slice()), ("key", long.as_slice())],
            vec![("key", key.as_slice())],
            vec![("keyId", b"example".as_slice())],
            vec![
                ("keyId", b"example".as_slice()),
                ("key", key.as_slice()),
                ("extra", b"x".as_slice()),
            ],
            vec![("keyId", b"".as_slice()), ("key", key.as_slice())],
            vec![("keyId", b"Not Valid".as_slice()), ("key", key.as_slice())],
            vec![("keyId", [0xff_u8].as_slice()), ("key", key.as_slice())],
        ] {
            let error = rollout_key_from_secret(&rollout_secret(&entries))
                .err()
                .ok_or("a malformed rollout key Secret must be rejected")?;
            assert!(!error.to_string().contains("example"), "{error}");
        }
        assert!(rollout_key_from_secret(&Secret::default()).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn rollout_key_is_not_read_without_an_observed_sensitive_input() -> TestResult {
        let plan = plan()?;
        let (client, calls) = wire(vec![]);
        let runtime = controller(&plan, client)?;
        assert!(runtime.rollout_key().await?.is_none());
        assert!(
            calls
                .lock()
                .map_err(|_| "calls mutex is poisoned")?
                .is_empty()
        );
        Ok(())
    }

    #[tokio::test]
    async fn rollout_key_is_read_from_the_domain_secret_in_the_control_namespace() -> TestResult {
        let plan = sensitive_plan()?;
        let key = [9_u8; ROLLOUT_KEY_BYTES];
        let secret = serde_json::to_value(Secret {
            metadata: kube::api::ObjectMeta {
                name: Some("apsides-rollout-key-example".into()),
                namespace: Some("control".into()),
                ..kube::api::ObjectMeta::default()
            },
            ..rollout_secret(&[("keyId", b"example"), ("key", &key)])
        })?;
        let (client, calls) = wire(vec![secret]);
        let runtime = controller(&plan, client)?;
        let loaded = runtime
            .rollout_key()
            .await?
            .ok_or("an observed sensitive input requires the rollout key")?;
        assert_eq!(loaded.id, "example");
        assert_eq!(loaded.bytes, key.to_vec());
        let calls = calls.lock().map_err(|_| "calls mutex is poisoned")?;
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, Method::GET);
        assert!(
            calls[0]
                .1
                .ends_with("/api/v1/namespaces/control/secrets/apsides-rollout-key-example"),
            "{}",
            calls[0].1
        );
        Ok(())
    }

    #[tokio::test]
    async fn diagnostics_never_include_input_values_or_key_material() -> TestResult {
        let diagnostics = Arc::new(Diagnostics::new(
            "domain",
            &format!("sha256:{}", "2".repeat(64)),
        ));
        diagnostics
            .update(
                DiagnosticPhase::Ready,
                CacheState::Synchronized,
                &[RuntimeCondition {
                    reason_code: "input-unavailable".into(),
                    resource_name: Some("target".into()),
                }],
                Some("input-unavailable"),
            )
            .await;
        diagnostics.apply_cache_shape(2, 123);
        diagnostics.trigger_pending();
        assert_eq!(
            diagnostics
                .current_snapshot()
                .await
                .pending_coalesced_triggers,
            1
        );
        diagnostics.trigger_consumed(Duration::from_micros(7));
        diagnostics
            .update(
                DiagnosticPhase::Ready,
                CacheState::Synchronized,
                &[RuntimeCondition {
                    reason_code: "input-unavailable".into(),
                    resource_name: Some("target".into()),
                }],
                Some("input-unavailable"),
            )
            .await;
        let request = Request::builder().uri("/status").body(())?;
        let response = diagnostics_response(request, diagnostics).await?;
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await?.to_bytes();
        let body = std::str::from_utf8(&body)?;
        assert!(!body.contains("secret-value"));
        assert!(!body.contains("rollout-key"));
        let body: Value = serde_json::from_str(body)?;
        assert_eq!(body["domain"], "domain");
        assert_eq!(body["irDigest"], format!("sha256:{}", "2".repeat(64)));
        assert_eq!(body["applyCacheEntries"], 2);
        assert_eq!(body["applyCacheSerializedBytes"], 123);
        assert_eq!(body["pendingCoalescedTriggers"], 0);
        assert_eq!(body["triggerToCycleMicrosCount"], 1);
        assert_eq!(body["triggerToCycleMicrosSum"], 7);
        assert_eq!(body["triggerToCycleMicrosMax"], 7);
        Ok(())
    }

    async fn diagnostic_json(
        diagnostics: &Arc<Diagnostics>,
        path: &str,
    ) -> Result<(StatusCode, Value), Box<dyn std::error::Error + Send + Sync>> {
        let request = Request::builder().uri(path).body(())?;
        let response = diagnostics_response(request, diagnostics.clone()).await?;
        let status = response.status();
        let body = response.into_body().collect().await?.to_bytes();
        Ok((status, serde_json::from_slice(&body)?))
    }

    #[tokio::test]
    async fn completed_cycle_conditions_remain_visible_during_backoff()
    -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let plan = plan()?;
        let runtime = controller(&plan, wire(vec![]).0)?;
        let mut last_reason = None;
        let mut attempt = 0;
        for (index, reason) in ["input-missing", "field-or-version-conflict"]
            .into_iter()
            .enumerate()
        {
            runtime
                .record_cycle(
                    &[
                        RuntimeCondition {
                            reason_code: reason.into(),
                            resource_name: Some("target-a".into()),
                        },
                        RuntimeCondition {
                            reason_code: "input-unavailable".into(),
                            resource_name: Some("target-b".into()),
                        },
                    ],
                    &mut last_reason,
                )
                .await;
            let (shutdown, mut receiver) = watch::channel(false);
            let waiting = runtime.wait_to_retry(&mut attempt, &mut receiver);
            tokio::pin!(waiting);
            if !matches!(
                futures_util::poll!(waiting.as_mut()),
                std::task::Poll::Pending
            ) {
                return Err("degraded cycle did not enter retry wait".into());
            }
            let (status, body) = diagnostic_json(&runtime.diagnostics, "/status").await?;
            if status != StatusCode::OK
                || body["phase"] != "degraded"
                || body["cache"] != "synchronized"
                || body["blockedTargets"] != 2
                || body["lastReasonCode"] != reason
                || body["conditions"]
                    != json!([
                        {"reasonCode": reason, "resourceId": "target-a"},
                        {"reasonCode": "input-unavailable", "resourceId": "target-b"},
                    ])
                || body["fieldOrVersionConflicts"] != json!(index)
                || body["errors"] != json!(index + 1)
            {
                return Err("retry wait erased completed cycle diagnostics".into());
            }
            if diagnostic_json(&runtime.diagnostics, "/readyz").await?.0
                != StatusCode::SERVICE_UNAVAILABLE
                || diagnostic_json(&runtime.diagnostics, "/livez").await?.0 != StatusCode::OK
            {
                return Err("degraded cycle probe status differs".into());
            }
            shutdown.send(true)?;
            waiting.await?;
        }
        runtime.record_cycle(&[], &mut last_reason).await;
        let (_, body) = diagnostic_json(&runtime.diagnostics, "/status").await?;
        if body["phase"] != "ready"
            || body["cache"] != "synchronized"
            || body["blockedTargets"] != 0
            || body["conditions"] != json!([])
            || body["fieldOrVersionConflicts"] != 0
            || !body["lastReasonCode"].is_null()
            || diagnostic_json(&runtime.diagnostics, "/readyz").await?.0 != StatusCode::OK
        {
            return Err("successful cycle did not clear degraded diagnostics".into());
        }
        Ok(())
    }

    #[tokio::test]
    async fn operational_retry_replaces_stale_completed_cycle_diagnostics()
    -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let plan = plan()?;
        let runtime = controller(&plan, wire(vec![]).0)?;
        runtime
            .record_cycle(
                &[RuntimeCondition {
                    reason_code: "field-or-version-conflict".into(),
                    resource_name: Some("target".into()),
                }],
                &mut None,
            )
            .await;
        let (shutdown, mut receiver) = watch::channel(false);
        let mut attempt = 0;
        let waiting = runtime.retry(&mut attempt, "rollout-key-unavailable", &mut receiver);
        tokio::pin!(waiting);
        if !matches!(
            futures_util::poll!(waiting.as_mut()),
            std::task::Poll::Pending
        ) {
            return Err("operational failure did not enter retry wait".into());
        }
        let (_, body) = diagnostic_json(&runtime.diagnostics, "/status").await?;
        if body["phase"] != "degraded"
            || body["cache"] != "pending"
            || body["blockedTargets"] != 0
            || body["conditions"] != json!([])
            || body["fieldOrVersionConflicts"] != 0
            || body["lastReasonCode"] != "rollout-key-unavailable"
            || body["errors"] != 1
            || diagnostic_json(&runtime.diagnostics, "/readyz").await?.0
                != StatusCode::SERVICE_UNAVAILABLE
        {
            return Err("operational failure retained stale cycle diagnostics".into());
        }
        shutdown.send(true)?;
        waiting.await?;
        Ok(())
    }

    #[tokio::test]
    async fn diagnostic_conditions_are_bounded_and_exclude_api_values()
    -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let plan = plan()?;
        let runtime = controller(&plan, wire(vec![]).0)?;
        let resource = plan.ir.resources.first().ok_or("test resource missing")?;
        let api_error = kube::Error::Api(
            kube::core::Status::failure("private-api-value", "private-api-value")
                .with_code(409)
                .boxed(),
        );
        let error = write_api_error("conditional-apply", resource, &api_error);
        let mut conditions = vec![condition_for(resource, &error); MAX_DIAGNOSTIC_CONDITIONS + 1];
        let first = conditions.first_mut().ok_or("test condition missing")?;
        first.reason_code = "input-missing".into();
        runtime.record_cycle(&conditions, &mut None).await;
        let (_, body) = diagnostic_json(&runtime.diagnostics, "/status").await?;
        let retained = body["conditions"].as_array().ok_or("conditions missing")?;
        if retained.len() != MAX_DIAGNOSTIC_CONDITIONS
            || body["blockedTargets"] != MAX_DIAGNOSTIC_CONDITIONS
            || body["fieldOrVersionConflicts"] != MAX_DIAGNOSTIC_CONDITIONS - 1
            || retained
                .first()
                .and_then(|entry| entry["reasonCode"].as_str())
                != Some("input-missing")
            || retained
                .iter()
                .any(|entry| entry["resourceId"] != resource.id)
            || body.to_string().contains("private-api-value")
        {
            return Err("diagnostic conditions lost bounds or disclosed API values".into());
        }
        runtime
            .diagnostics
            .update(
                DiagnosticPhase::Draining,
                CacheState::Pending,
                &[],
                Some("termination-requested"),
            )
            .await;
        let (_, body) = diagnostic_json(&runtime.diagnostics, "/status").await?;
        if body["conditions"] != json!([])
            || body["blockedTargets"] != 0
            || body["fieldOrVersionConflicts"] != 0
            || body["phase"] != "draining"
        {
            return Err("draining diagnostic state retained old conditions".into());
        }
        Ok(())
    }

    fn handler_output_plan() -> TestResult<CompiledPlan> {
        Ok(parse_and_validate(&json!({
            "schemaVersion": compiler_core::IR_SCHEMA, "testOnly": false,
            "domain": {"id":"example","namespace":"workload","controlNamespace":"control","clusterBinding":"cluster-a","policyRef":"platform/example","enforcement":"api-bound","minKubernetesVersion":"1.34","budgets":{"maxResources":8,"maxInputs":8,"maxReactions":8,"maxObjectBytes":262_144,"maxQueueDepth":8,"maxConcurrentRequests":2}},
            "resources":[{"id":"flags","apiVersion":"v1","kind":"ConfigMap","name":"flags","namespace":"workload","handlerOutput":true,"desired":{"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"flags","namespace":"workload","labels":{"apsides.dev/handler-output":"flags"}}},"lifecycle":{"deletionPolicy":"orphan"},"source":{"file":"program.ts","line":1,"column":1}}],
            "inputs":[{"id":"flags","apiVersion":"v1","kind":"ConfigMap","name":"flags","namespace":"workload","mode":"output","managedResourceId":"flags","projection":["data"],"sensitive":false,"missing":"block-dependent-mutations","source":{"file":"program.ts","line":1,"column":1}}],
            "reactions":[],"handlers":[],"outputs":[{"id":"flags","name":"flags","namespace":"workload"}],
            "provenance":{"compiler":"apsides/0.1","inputs":[{"path":"program.ts","sha256":"0".repeat(64)}]},
        }).to_string())?)
    }

    fn handler_output_object(uid: &str, rv: &str) -> Value {
        json!({"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"flags","namespace":"workload","uid":uid,"resourceVersion":rv,
            "labels":{"apsides.dev/handler-output":"flags"},
            "managedFields":[{"apiVersion":"v1","fieldsType":"FieldsV1","fieldsV1":{"f:metadata":{"f:labels":{}}},"manager":"apsides-example","operation":"Apply"}]}})
    }

    /// "The reconciler's own SSA of outputs must never claim `data`."
    /// Drives `apply()` -- the reconciler's real apply path, the same one
    /// `reconcile()`'s `ConfigMap` loop uses for every handler-output
    /// resource -- against a handler-output resource whose `desired`
    /// carries only `metadata` (as the compiler always emits for one; see
    /// `validate.rs`'s `validate_handler_output_label`), and asserts every
    /// request body this crate ever sends for it lacks a `data` key, using
    /// field manager `apsides-<domainId>` (the reconciler's own), never
    /// `apsides-handler-<domainId>`.
    #[tokio::test]
    async fn reconcilers_own_apply_of_a_handler_output_never_claims_data() -> TestResult {
        let plan = handler_output_plan()?;
        let responses = vec![
            target_list(&[], "30"),
            handler_output_object("flags-uid", "31"),
            handler_output_object("flags-uid", "32"),
        ];
        let (client, calls) = wire(responses);
        let controller = controller(&plan, client)?;
        let uid = controller
            .apply(&plan.ir.resources[0], &plan.ir.resources[0].desired)
            .await?;
        assert_eq!(uid, "flags-uid");
        let calls = calls.lock().map_err(|_| "calls mutex is poisoned")?;
        let patches: Vec<_> = calls
            .iter()
            .filter(|call| call.0 == Method::PATCH)
            .collect();
        assert_eq!(
            patches.len(),
            2,
            "expected exactly the dry-run and real create PATCH"
        );
        for (_method, query, body) in &patches {
            assert!(
                query.contains("fieldManager=apsides-example"),
                "handler-output resources are still owned by the reconciler's own field manager, query={query}"
            );
            assert!(
                !query.contains("apsides-handler"),
                "the reconciler's own apply must never use the handler field manager, query={query}"
            );
            assert!(
                body.get("data").is_none(),
                "the reconciler's own SSA of a handler output must never claim data, body={body}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn absent_create_is_bound_to_the_list_resource_version() -> TestResult {
        let plan = plan()?;
        let (client, calls) = wire(vec![
            target_list(&[], "30"),
            target_object("approved", "target-uid", "31"),
            target_object("approved", "target-uid", "32"),
        ]);
        let controller = controller(&plan, client)?;
        let uid = controller
            .apply(&plan.ir.resources[0], &plan.ir.resources[0].desired)
            .await?;
        assert_eq!(uid, "target-uid");
        let calls = calls.lock().map_err(|_| "calls mutex is poisoned")?;
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].0, Method::GET);
        assert!(calls[0].1.contains("fieldSelector=metadata.name%3Dconfig"));
        assert_eq!(calls[1].0, Method::PATCH);
        assert!(calls[1].1.contains("dryRun=All"));
        assert!(calls[1].1.contains("fieldValidation=Strict"));
        assert_eq!(calls[2].0, Method::PATCH);
        assert!(!calls[2].1.contains("dryRun=All"));
        assert!(calls[2].1.contains("fieldValidation=Strict"));
        assert!(!calls[2].1.contains("force=true"));
        for call in &calls[1..] {
            assert_eq!(
                call.2
                    .pointer("/metadata/resourceVersion")
                    .and_then(Value::as_str),
                Some("30"),
                "both create requests carry the empty list's resourceVersion"
            );
            assert!(call.2.pointer("/metadata/uid").is_none());
        }
        assert!(calls.iter().all(|call| call.0 != Method::POST));
        Ok(())
    }

    #[tokio::test]
    async fn an_object_not_owned_by_the_controller_is_never_adopted() -> TestResult {
        let plan = plan()?;
        for foreign in [
            // Owned by another writer.
            json!({"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"config","namespace":"workload","uid":"foreign-uid","resourceVersion":"30",
                "managedFields":owned_by("kubectl")},"data":{"value":"foreign"}}),
            // No managed fields at all.
            json!({"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"config","namespace":"workload","uid":"foreign-uid","resourceVersion":"30"},"data":{"value":"foreign"}}),
            // Touched by the controller's manager through a non-apply update.
            json!({"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"config","namespace":"workload","uid":"foreign-uid","resourceVersion":"30",
                "managedFields":[{"apiVersion":"v1","fieldsType":"FieldsV1","fieldsV1":{"f:data":{"f:value":{}}},"manager":"apsides-example","operation":"Update"}]},"data":{"value":"foreign"}}),
        ] {
            let (client, calls) = wire(vec![target_list(&[foreign], "30")]);
            let controller = controller(&plan, client)?;
            let resource = &plan.ir.resources[0];
            let error = controller
                .apply(resource, &resource.desired)
                .await
                .err()
                .ok_or("a foreign object must not be adopted")?;
            assert_eq!(
                condition_for(resource, &error).reason_code,
                "ownership-conflict"
            );
            let calls = calls.lock().map_err(|_| "calls mutex is poisoned")?;
            assert_eq!(calls.len(), 1);
            assert!(calls.iter().all(|call| call.0 != Method::PATCH));
        }
        Ok(())
    }

    #[tokio::test]
    async fn an_owned_object_is_updated_with_uid_and_version_preconditions() -> TestResult {
        let plan = plan()?;
        let existing = target_object("stale", "target-uid", "30");
        let (client, calls) = wire(vec![
            target_list(std::slice::from_ref(&existing), "30"),
            target_object("approved", "target-uid", "30"),
            target_object("approved", "target-uid", "31"),
        ]);
        let controller = controller(&plan, client)?;
        let uid = controller
            .apply(&plan.ir.resources[0], &plan.ir.resources[0].desired)
            .await?;
        assert_eq!(uid, "target-uid");
        let calls = calls.lock().map_err(|_| "calls mutex is poisoned")?;
        assert_eq!(calls.len(), 3);
        assert!(calls[1].1.contains("dryRun=All"));
        assert!(!calls[2].1.contains("dryRun=All"));
        for call in &calls[1..] {
            assert_eq!(call.0, Method::PATCH);
            assert_eq!(
                call.2.pointer("/metadata/uid").and_then(Value::as_str),
                Some("target-uid")
            );
            assert_eq!(
                call.2
                    .pointer("/metadata/resourceVersion")
                    .and_then(Value::as_str),
                Some("30")
            );
        }
        assert_eq!(controller.diagnostics.mutations.load(Ordering::Relaxed), 1);
        Ok(())
    }

    #[tokio::test]
    async fn successful_apply_cache_skips_only_same_version_and_desired_state() -> TestResult {
        let plan = plan()?;
        let existing = target_object("approved", "target-uid", "30");
        let (client, calls) = wire(vec![
            target_list(std::slice::from_ref(&existing), "30"),
            existing.clone(),
            target_list(std::slice::from_ref(&existing), "30"),
        ]);
        let controller = controller(&plan, client)?;
        for _ in 0..2 {
            controller
                .apply(&plan.ir.resources[0], &plan.ir.resources[0].desired)
                .await?;
        }
        let calls = calls.lock().map_err(|_| "calls mutex is poisoned")?;
        assert_eq!(calls.len(), 3);
        assert_eq!(
            calls
                .iter()
                .filter(|call| call.1.contains("dryRun=All"))
                .count(),
            1
        );
        assert_eq!(controller.diagnostics.mutations.load(Ordering::Relaxed), 0);
        Ok(())
    }

    #[tokio::test]
    async fn successful_apply_cache_invalidates_on_live_version_change() -> TestResult {
        let plan = plan()?;
        let existing = target_object("approved", "target-uid", "30");
        let drifted = target_object("approved", "target-uid", "31");
        let (client, calls) = wire(vec![
            target_list(std::slice::from_ref(&existing), "30"),
            existing,
            target_list(std::slice::from_ref(&drifted), "31"),
            drifted,
        ]);
        let controller = controller(&plan, client)?;
        for _ in 0..2 {
            controller
                .apply(&plan.ir.resources[0], &plan.ir.resources[0].desired)
                .await?;
        }
        let calls = calls.lock().map_err(|_| "calls mutex is poisoned")?;
        assert_eq!(calls.len(), 4);
        assert_eq!(
            calls
                .iter()
                .filter(|call| call.1.contains("dryRun=All"))
                .count(),
            2
        );
        Ok(())
    }

    /// `commit_handler_outputs` gives each declared output exactly one
    /// server-side apply carrying its complete `data` map (separate SSAs
    /// under one field manager would delete each other's fields), through
    /// the same uid/resourceVersion-preconditioned write
    /// (`apply_existing_bound`) reconciler updates use.
    mod handler_commit {
        use super::*;

        fn handler_plan() -> TestResult<CompiledPlan> {
            Ok(parse_and_validate(&json!({
                "schemaVersion":"apsides.dev/ir/v2", "testOnly":false,
                "domain":{"id":"example","namespace":"workload","controlNamespace":"control","clusterBinding":"cluster-a","policyRef":"platform/example","enforcement":"api-bound","minKubernetesVersion":"1.34","budgets":{"maxResources":8,"maxInputs":8,"maxReactions":8,"maxObjectBytes":262_144,"maxQueueDepth":8,"maxConcurrentRequests":2}},
                "resources":[{
                    "id":"flags","apiVersion":"v1","kind":"ConfigMap","name":"flags","namespace":"workload",
                    "handlerOutput":true,
                    "desired":{"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"flags","namespace":"workload","labels":{"apsides.dev/handler-output":"flags"}}},
                    "lifecycle":{"deletionPolicy":"orphan"},"source":{"file":"program.ts","line":1,"column":1}
                }],
                "inputs":[
                    {"id":"settings","apiVersion":"v1","kind":"ConfigMap","name":"settings","namespace":"workload","mode":"observed","projection":["data"],"sensitive":false,"missing":"block-dependent-mutations","source":{"file":"program.ts","line":1,"column":1}},
                    {"id":"flags","apiVersion":"v1","kind":"ConfigMap","name":"flags","namespace":"workload","mode":"output","managedResourceId":"flags","projection":["data"],"sensitive":false,"missing":"block-dependent-mutations","source":{"file":"program.ts","line":1,"column":1}}
                ],
                "reactions":[],
                "handlers":[{
                    "id":"sync-flags","module":"handlers/sync-flags.ts","export":"syncFlags",
                    "trigger":{"kind":"input-changed","input":"settings"},
                    "inputs":["settings"],"egress":[],"outputs":["flags"],
                    "timeoutMillis":5_000,"maxHeapBytes":8_388_608,
                    "bundleSha256": "0".repeat(64),"source":{"file":"program.ts","line":1,"column":1}
                }],
                "outputs":[{"id":"flags","name":"flags","namespace":"workload"}],
                "provenance":{"compiler":"apsides/0.1","inputs":[{"path":"program.ts","sha256":"0".repeat(64)},{"path":"handlers/sync-flags.ts","sha256":"1".repeat(64)}]}
            }).to_string())?)
        }

        /// Two declared outputs, `flags-a`/`flags-b`, on the same handler --
        /// for the "untouched output keeps its own data" test.
        fn handler_plan_two_outputs() -> TestResult<CompiledPlan> {
            Ok(parse_and_validate(&json!({
                "schemaVersion":"apsides.dev/ir/v2", "testOnly":false,
                "domain":{"id":"example","namespace":"workload","controlNamespace":"control","clusterBinding":"cluster-a","policyRef":"platform/example","enforcement":"api-bound","minKubernetesVersion":"1.34","budgets":{"maxResources":8,"maxInputs":8,"maxReactions":8,"maxObjectBytes":262_144,"maxQueueDepth":8,"maxConcurrentRequests":2}},
                "resources":[
                    {"id":"flags-a","apiVersion":"v1","kind":"ConfigMap","name":"flags-a","namespace":"workload","handlerOutput":true,
                     "desired":{"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"flags-a","namespace":"workload","labels":{"apsides.dev/handler-output":"flags-a"}}},
                     "lifecycle":{"deletionPolicy":"orphan"},"source":{"file":"program.ts","line":1,"column":1}},
                    {"id":"flags-b","apiVersion":"v1","kind":"ConfigMap","name":"flags-b","namespace":"workload","handlerOutput":true,
                     "desired":{"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"flags-b","namespace":"workload","labels":{"apsides.dev/handler-output":"flags-b"}}},
                     "lifecycle":{"deletionPolicy":"orphan"},"source":{"file":"program.ts","line":1,"column":1}}
                ],
                "inputs":[
                    {"id":"settings","apiVersion":"v1","kind":"ConfigMap","name":"settings","namespace":"workload","mode":"observed","projection":["data"],"sensitive":false,"missing":"block-dependent-mutations","source":{"file":"program.ts","line":1,"column":1}},
                    {"id":"flags-a","apiVersion":"v1","kind":"ConfigMap","name":"flags-a","namespace":"workload","mode":"output","managedResourceId":"flags-a","projection":["data"],"sensitive":false,"missing":"block-dependent-mutations","source":{"file":"program.ts","line":1,"column":1}},
                    {"id":"flags-b","apiVersion":"v1","kind":"ConfigMap","name":"flags-b","namespace":"workload","mode":"output","managedResourceId":"flags-b","projection":["data"],"sensitive":false,"missing":"block-dependent-mutations","source":{"file":"program.ts","line":1,"column":1}}
                ],
                "reactions":[],
                "handlers":[{
                    "id":"sync-flags","module":"handlers/sync-flags.ts","export":"syncFlags",
                    "trigger":{"kind":"input-changed","input":"settings"},
                    "inputs":["settings"],"egress":[],"outputs":["flags-a","flags-b"],
                    "timeoutMillis":5_000,"maxHeapBytes":8_388_608,
                    "bundleSha256": "0".repeat(64),"source":{"file":"program.ts","line":1,"column":1}
                }],
                "outputs":[{"id":"flags-a","name":"flags-a","namespace":"workload"},{"id":"flags-b","name":"flags-b","namespace":"workload"}],
                "provenance":{"compiler":"apsides/0.1","inputs":[{"path":"program.ts","sha256":"0".repeat(64)},{"path":"handlers/sync-flags.ts","sha256":"1".repeat(64)}]}
            }).to_string())?)
        }

        fn outputs_by_id(plan: &CompiledPlan) -> BTreeMap<String, compiler_core::Output> {
            plan.ir
                .outputs
                .iter()
                .map(|output| (output.id.clone(), output.clone()))
                .collect()
        }

        /// A single SSA per
        /// output carries the handler's *complete* written data map plus
        /// the revision annotation, not a series of field-clobbering
        /// partial writes.
        #[tokio::test]
        async fn commit_writes_the_complete_data_map_and_annotation_in_one_apply() -> TestResult {
            let plan = handler_plan()?;
            let existing_flags = json!({
                "apiVersion":"v1","kind":"ConfigMap",
                "metadata":{"name":"flags","namespace":"workload","uid":"flags-uid","resourceVersion":"5"},
                "data":{},
            });
            let projected_flags = json!({
                "apiVersion":"v1","kind":"ConfigMap",
                "metadata":{"name":"flags","namespace":"workload","uid":"flags-uid","resourceVersion":"5"},
                "data":{"value":"on"},
            });
            let applied_flags = json!({
                "apiVersion":"v1","kind":"ConfigMap",
                "metadata":{"name":"flags","namespace":"workload","uid":"flags-uid","resourceVersion":"6",
                    "annotations":{"apsides.dev/handler-input-revision":"rev-1"},
                    "managedFields":[{"apiVersion":"v1","fieldsType":"FieldsV1","fieldsV1":{"f:data":{},"f:metadata":{"f:annotations":{}}},"manager":"apsides-handler-example","operation":"Apply"}]},
                "data":{"value":"on","other":"kept"},
            });
            let responses = vec![existing_flags, projected_flags, applied_flags];
            let (client, calls) = wire(responses);
            let controller = controller(&plan, client)?;
            let mut written: crate::handlers::BufferedWrites = BTreeMap::new();
            written.insert(
                "flags".to_owned(),
                BTreeMap::from([("value".to_owned(), "on".to_owned())]),
            );
            let output_uids = BTreeMap::from([("flags".to_owned(), "flags-uid".to_owned())]);
            let committed = commit_handler_outputs(
                &controller,
                &["flags".to_owned()],
                &outputs_by_id(&plan),
                "apsides-handler-example",
                &written,
                "rev-1",
                &output_uids,
            )
            .await?;
            assert_eq!(
                committed.get("flags").map(String::as_str),
                Some("flags-uid")
            );

            let calls = calls.lock().map_err(|_| "calls mutex is poisoned")?;
            assert_eq!(calls.len(), 3);
            let real_patch = calls
                .iter()
                .rev()
                .find(|(method, uri, _)| *method == Method::PATCH && !uri.contains("dryRun"))
                .ok_or("expected exactly one real (non-dry-run) PATCH")?;
            assert_eq!(
                real_patch.2.pointer("/data/value").and_then(Value::as_str),
                Some("on"),
                "the real SSA must carry the written key"
            );
            let annotations = real_patch
                .2
                .get("metadata")
                .and_then(|metadata| metadata.get("annotations"))
                .ok_or("expected annotations on the real SSA payload")?;
            assert_eq!(
                annotations
                    .get(crate::handlers::HANDLER_INPUT_REVISION_ANNOTATION)
                    .and_then(Value::as_str),
                Some("rev-1"),
                "the real SSA must carry the revision annotation alongside the data"
            );
            // Exactly one real PATCH is sent for this one output -- not one
            // per key plus a separate stamp (the bug this test guards
            // against: separate SSAs under the same field manager delete
            // each other's fields).
            let real_patch_count = calls
                .iter()
                .filter(|(method, uri, _)| *method == Method::PATCH && !uri.contains("dryRun"))
                .count();
            assert_eq!(real_patch_count, 1);
            Ok(())
        }

        /// If the live object's uid no
        /// longer matches the uid this cycle's own reconciler apply
        /// observed for it (bound via `output_uids`), the commit MUST
        /// refuse with `handler-output-replaced` and MUST NOT issue any
        /// PATCH -- proving the uid precondition is checked against an
        /// externally-bound value, never re-derived from the very GET
        /// it's supposed to guard.
        #[tokio::test]
        async fn commit_refuses_an_output_replaced_since_the_reconciler_observed_it() -> TestResult
        {
            let plan = handler_plan()?;
            // The live object now has a different uid than the reconciler's
            // own apply observed earlier this cycle -- as if it was deleted
            // and recreated under the same name while the handler ran.
            let existing_flags = json!({
                "apiVersion":"v1","kind":"ConfigMap",
                "metadata":{"name":"flags","namespace":"workload","uid":"flags-uid-replaced","resourceVersion":"1"},
                "data":{},
            });
            let (client, calls) = wire(vec![existing_flags]);
            let controller = controller(&plan, client)?;
            let mut written: crate::handlers::BufferedWrites = BTreeMap::new();
            written.insert(
                "flags".to_owned(),
                BTreeMap::from([("value".to_owned(), "on".to_owned())]),
            );
            let output_uids = BTreeMap::from([("flags".to_owned(), "flags-uid".to_owned())]);
            let outcome = commit_handler_outputs(
                &controller,
                &["flags".to_owned()],
                &outputs_by_id(&plan),
                "apsides-handler-example",
                &written,
                "rev-1",
                &output_uids,
            )
            .await;
            let Err(error) = outcome else {
                return Err("a replaced output must refuse the commit".into());
            };
            assert!(
                error.to_string().contains("handler-output-replaced"),
                "unexpected error: {error}"
            );
            let calls = calls.lock().map_err(|_| "calls mutex is poisoned")?;
            assert!(
                calls.iter().all(|(method, _, _)| *method != Method::PATCH),
                "a replaced output must never be written to"
            );
            Ok(())
        }

        /// An output the handler did
        /// *not* write this invocation is still stamped with the revision
        /// annotation, but its existing live `data` is carried forward
        /// unchanged in that same SSA -- never dropped.
        #[tokio::test]
        async fn commit_preserves_untouched_output_data_when_stamping() -> TestResult {
            let plan = handler_plan_two_outputs()?;
            let existing_a = json!({
                "apiVersion":"v1","kind":"ConfigMap",
                "metadata":{"name":"flags-a","namespace":"workload","uid":"flags-a-uid","resourceVersion":"5"},
                "data":{},
            });
            let projected_a = existing_a.clone();
            let applied_a = json!({
                "apiVersion":"v1","kind":"ConfigMap",
                "metadata":{"name":"flags-a","namespace":"workload","uid":"flags-a-uid","resourceVersion":"6",
                    "annotations":{"apsides.dev/handler-input-revision":"rev-1"},
                    "managedFields":[{"apiVersion":"v1","fieldsType":"FieldsV1","fieldsV1":{"f:data":{},"f:metadata":{"f:annotations":{}}},"manager":"apsides-handler-example","operation":"Apply"}]},
                "data":{"value":"written"},
            });
            let existing_b = json!({
                "apiVersion":"v1","kind":"ConfigMap",
                "metadata":{"name":"flags-b","namespace":"workload","uid":"flags-b-uid","resourceVersion":"9",
                    "annotations":{"apsides.dev/handler-input-revision":"rev-0"},
                    "managedFields":[{"apiVersion":"v1","fieldsType":"FieldsV1","fieldsV1":{"f:data":{"f:previous":{}},"f:metadata":{"f:annotations":{}}},"manager":"apsides-handler-example","operation":"Apply"}]},
                "data":{"previous":"kept-value"},
            });
            // The dry-run projection reflects the new revision annotation
            // ("rev-1") even though `data` is unchanged, so the commit
            // cannot early-exit on "nothing changed" here -- it still owes
            // flags-b a real PATCH to stamp the new revision.
            let projected_b = json!({
                "apiVersion":"v1","kind":"ConfigMap",
                "metadata":{"name":"flags-b","namespace":"workload","uid":"flags-b-uid","resourceVersion":"9",
                    "annotations":{"apsides.dev/handler-input-revision":"rev-1"},
                    "managedFields":[{"apiVersion":"v1","fieldsType":"FieldsV1","fieldsV1":{"f:data":{"f:previous":{}},"f:metadata":{"f:annotations":{}}},"manager":"apsides-handler-example","operation":"Apply"}]},
                "data":{"previous":"kept-value"},
            });
            let applied_b = json!({
                "apiVersion":"v1","kind":"ConfigMap",
                "metadata":{"name":"flags-b","namespace":"workload","uid":"flags-b-uid","resourceVersion":"10",
                    "annotations":{"apsides.dev/handler-input-revision":"rev-1"},
                    "managedFields":[{"apiVersion":"v1","fieldsType":"FieldsV1","fieldsV1":{"f:data":{},"f:metadata":{"f:annotations":{}}},"manager":"apsides-handler-example","operation":"Apply"}]},
                "data":{"previous":"kept-value"},
            });
            let mut responses = vec![existing_a];
            responses.push(projected_a);
            responses.push(applied_a);
            responses.push(existing_b);
            responses.push(projected_b);
            responses.push(applied_b);
            let (client, calls) = wire(responses);
            let controller = controller(&plan, client)?;
            let mut written: crate::handlers::BufferedWrites = BTreeMap::new();
            written.insert(
                "flags-a".to_owned(),
                BTreeMap::from([("value".to_owned(), "written".to_owned())]),
            );
            // "flags-b" is declared but deliberately absent from `written`.
            let output_uids = BTreeMap::from([
                ("flags-a".to_owned(), "flags-a-uid".to_owned()),
                ("flags-b".to_owned(), "flags-b-uid".to_owned()),
            ]);
            let committed = commit_handler_outputs(
                &controller,
                &["flags-a".to_owned(), "flags-b".to_owned()],
                &outputs_by_id(&plan),
                "apsides-handler-example",
                &written,
                "rev-1",
                &output_uids,
            )
            .await?;
            assert_eq!(committed.len(), 2);

            let calls = calls.lock().map_err(|_| "calls mutex is poisoned")?;
            let flags_b_real_patch = calls
                .iter()
                .rev()
                .filter(|(method, uri, _)| *method == Method::PATCH && !uri.contains("dryRun"))
                .find(|(_, uri, _)| uri.contains("flags-b"))
                .ok_or("expected a real PATCH for flags-b")?;
            assert_eq!(
                flags_b_real_patch
                    .2
                    .pointer("/data/previous")
                    .and_then(Value::as_str),
                Some("kept-value"),
                "an output the handler did not write must keep its existing data, not lose it"
            );
            let annotations = flags_b_real_patch
                .2
                .get("metadata")
                .and_then(|metadata| metadata.get("annotations"))
                .ok_or("expected annotations on flags-b's real SSA payload")?;
            assert_eq!(
                annotations
                    .get(crate::handlers::HANDLER_INPUT_REVISION_ANNOTATION)
                    .and_then(Value::as_str),
                Some("rev-1"),
                "flags-b must still be stamped with the revision even though it was not written"
            );
            Ok(())
        }

        /// Full-pipeline regression test for a CI-only acceptance failure
        /// (`handlers::
        /// a_handler_commits_exactly_its_owned_keys_and_seeds_across_a_restart`,
        /// assertion 1: `Deadline("the output to reflect {a,b}")`, the output
        /// carrying its revision annotation but no data keys). Drives
        /// `HandlerRuntime::run_cycle` -- the exact `detect_triggers` ->
        /// `dispatch_ready` -> `invoke` -> `commit_handler_outputs` path
        /// `reconcile()` itself uses -- with a realistic observed snapshot and
        /// the REAL `handlers/derive-keys.ts` bundle (the same bytes as
        /// `handlers::tests::derive_keys_real_bundle`, which isolates the
        /// event-construction/engine half of this same question; this test
        /// isolates everything downstream of it instead: `HandlerRuntime`'s
        /// queueing, `commit_handler_outputs`'s uid binding and untouched-key
        /// handling, and the real SSA request this crate builds from the
        /// sink's buffered writes), and inspects the actual wire PATCH body
        /// `commit_handler_outputs` sends.
        mod handler_full_cycle_real_bundle {
            use super::*;

            /// See `handlers::tests::derive_keys_real_bundle::DERIVE_KEYS_BUNDLE`
            /// for how this was captured.
            const DERIVE_KEYS_BUNDLE: &str = r#"
//#region apsides:/source/handlers/derive-keys.ts
async function deriveKeys(event) {
	const data = event.inputs["handler-source"]?.data ?? {};
	const keys = Object.keys(data).sort();
	for (const key of keys) {
		apsides.writeOutput("handler-derived", key, data[key] ?? "");
	}
	return { keys };
}

//#endregion
export { deriveKeys };
"#;
            const HANDLERS: &[(&str, &str)] = &[("derive-keys", DERIVE_KEYS_BUNDLE)];

            fn real_plan() -> TestResult<CompiledPlan> {
                Ok(parse_and_validate(&json!({
                "schemaVersion":"apsides.dev/ir/v2", "testOnly":false,
                "domain":{"id":"example","namespace":"workload","controlNamespace":"control","clusterBinding":"cluster-a","policyRef":"platform/example","enforcement":"api-bound","minKubernetesVersion":"1.34","budgets":{"maxResources":8,"maxInputs":8,"maxReactions":8,"maxObjectBytes":262_144,"maxQueueDepth":8,"maxConcurrentRequests":2}},
                "resources":[{
                    "id":"handler-derived","apiVersion":"v1","kind":"ConfigMap","name":"handler-derived","namespace":"workload",
                    "handlerOutput":true,
                    "desired":{"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"handler-derived","namespace":"workload","labels":{"apsides.dev/handler-output":"handler-derived"}}},
                    "lifecycle":{"deletionPolicy":"orphan"},"source":{"file":"program.tsx","line":1,"column":1}
                }],
                "inputs":[
                    {"id":"handler-source","apiVersion":"v1","kind":"ConfigMap","name":"handler-source","namespace":"workload","mode":"observed","projection":["data"],"sensitive":false,"missing":"block-dependent-mutations","source":{"file":"program.tsx","line":1,"column":1}},
                    {"id":"handler-derived","apiVersion":"v1","kind":"ConfigMap","name":"handler-derived","namespace":"workload","mode":"output","managedResourceId":"handler-derived","projection":["data"],"sensitive":false,"missing":"block-dependent-mutations","source":{"file":"program.tsx","line":1,"column":1}}
                ],
                "reactions":[],
                "handlers":[{
                    "id":"derive-keys","module":"handlers/derive-keys.ts","export":"deriveKeys",
                    "trigger":{"kind":"input-changed","input":"handler-source"},
                    "inputs":["handler-source"],"egress":[],"outputs":["handler-derived"],
                    "timeoutMillis":5_000,"maxHeapBytes":8_388_608,
                    "bundleSha256": "0".repeat(64),"source":{"file":"program.tsx","line":1,"column":1}
                }],
                "outputs":[{"id":"handler-derived","name":"handler-derived","namespace":"workload"}],
                "provenance":{"compiler":"apsides/0.1","inputs":[{"path":"program.tsx","sha256":"0".repeat(64)},{"path":"handlers/derive-keys.ts","sha256":"1".repeat(64)}]}
            }).to_string())?)
            }

            /// `existing` (before any handler commit), `projected` (the dry-run
            /// response) and `applied` (the real commit response) for
            /// `handler-derived` -- see
            /// `run_cycle_commits_the_real_bundles_written_keys`.
            fn commit_wire_responses() -> Vec<Value> {
                let existing = json!({
                    "apiVersion":"v1","kind":"ConfigMap",
                    "metadata":{"name":"handler-derived","namespace":"workload","uid":"handler-derived-uid","resourceVersion":"5",
                        "labels":{"apsides.dev/handler-output":"handler-derived"},
                        "managedFields":[{"apiVersion":"v1","fieldsType":"FieldsV1","fieldsV1":{"f:metadata":{"f:labels":{}}},"manager":"apsides-example","operation":"Apply"}]},
                    "data":{},
                });
                let projected = json!({
                    "apiVersion":"v1","kind":"ConfigMap",
                    "metadata":{"name":"handler-derived","namespace":"workload","uid":"handler-derived-uid","resourceVersion":"5",
                        "labels":{"apsides.dev/handler-output":"handler-derived"},
                        "annotations":{"apsides.dev/handler-input-revision":"placeholder"}},
                    "data":{"a":"1","b":"2"},
                });
                let applied = json!({
                    "apiVersion":"v1","kind":"ConfigMap",
                    "metadata":{"name":"handler-derived","namespace":"workload","uid":"handler-derived-uid","resourceVersion":"6",
                        "labels":{"apsides.dev/handler-output":"handler-derived"},
                        "annotations":{"apsides.dev/handler-input-revision":"placeholder"},
                        "managedFields":[
                            {"apiVersion":"v1","fieldsType":"FieldsV1","fieldsV1":{"f:metadata":{"f:labels":{}}},"manager":"apsides-example","operation":"Apply"},
                            {"apiVersion":"v1","fieldsType":"FieldsV1","fieldsV1":{"f:data":{},"f:metadata":{"f:annotations":{}}},"manager":"apsides-handler-example","operation":"Apply"}
                        ]},
                    "data":{"a":"1","b":"2"},
                });
                vec![existing, projected, applied]
            }

            #[tokio::test]
            async fn run_cycle_commits_the_real_bundles_written_keys() -> TestResult {
                let plan = real_plan()?;
                let (client, calls) = wire(commit_wire_responses());
                let controller = controller(&plan, client)?;
                let (unused_client, _unused_calls) = wire(vec![]);

                let mut handler_runtime = crate::handlers::HandlerRuntime::new(
                    &plan,
                    HANDLERS,
                    "apsides-handler-example".into(),
                    Duration::from_millis(1),
                    Duration::from_millis(10),
                    None,
                )?;

                let mut observations = BTreeMap::new();
                observations.insert(
                    "handler-source".to_owned(),
                    Observation::Available {
                        data: BTreeMap::from([
                            ("a".to_owned(), "1".to_owned()),
                            ("b".to_owned(), "2".to_owned()),
                        ]),
                        resource_version: "1".into(),
                    },
                );
                let applied_set = BTreeSet::from(["handler-derived".to_owned()]);
                let output_uids = BTreeMap::from([(
                    "handler-derived".to_owned(),
                    "handler-derived-uid".to_owned(),
                )]);

                let conditions = handler_runtime
                    .run_cycle(
                        &plan,
                        &observations,
                        &applied_set,
                        &output_uids,
                        &unused_client,
                        &controller,
                    )
                    .await?;
                assert!(
                    conditions.is_empty(),
                    "the handler invocation must succeed with no conditions: {conditions:?}"
                );

                let calls = calls.lock().map_err(|_| "calls mutex is poisoned")?;
                let real_patch = calls
                    .iter()
                    .rev()
                    .find(|(method, uri, _)| *method == Method::PATCH && !uri.contains("dryRun"))
                    .ok_or("expected exactly one real (non-dry-run) PATCH")?;
                assert_eq!(
                    real_patch.2.get("data"),
                    Some(&json!({"a": "1", "b": "2"})),
                    "the real SSA the runtime sends for handler-derived must carry both keys the \
                 real bundle wrote -- this is the exact request body a CI-only failure showed \
                 empty"
                );
                Ok(())
            }

            /// Handler chaining through the whole `run_cycle` path:
            /// `consume` reads `derive-keys`' output. In the first cycle
            /// both are queued; `consume` is held with
            /// `handler-upstream-pending` (its upstream is queued at the
            /// start of the cycle) and `derive-keys` runs and commits. In
            /// the second cycle the upstream's output agrees with its
            /// current revision, so `consume` -- re-coalesced onto the
            /// committed data -- is dispatched.
            mod handler_chain_dispatch {
                use super::*;

                const CONSUME_BUNDLE: &str = r"
async function consume(event) {
	return { keys: Object.keys(event.inputs['handler-derived'].data) };
}
export { consume };
";
                const CHAIN_HANDLERS: &[(&str, &str)] = &[
                    ("consume", CONSUME_BUNDLE),
                    ("derive-keys", DERIVE_KEYS_BUNDLE),
                ];

                fn chain_plan() -> TestResult<CompiledPlan> {
                    let mut ir: Value =
                        serde_json::from_str(&serde_json::to_string(&real_plan()?.ir)?)?;
                    let source = json!({"file":"program.tsx","line":1,"column":1});
                    ir["handlers"].as_array_mut().ok_or("handlers")?.insert(
                        0,
                        json!({
                            "id":"consume","module":"handlers/consume.ts","export":"consume",
                            "trigger":{"kind":"input-changed","input":"handler-derived"},
                            "inputs":["handler-derived"],"egress":[],"outputs":[],
                            "timeoutMillis":5_000,"maxHeapBytes":8_388_608,
                            "bundleSha256":"0".repeat(64),"source":source,
                        }),
                    );
                    ir["provenance"]["inputs"]
                        .as_array_mut()
                        .ok_or("provenance")?
                        .insert(
                            0,
                            json!({"path":"handlers/consume.ts","sha256":"2".repeat(64)}),
                        );
                    Ok(parse_and_validate(&ir.to_string())?)
                }

                fn derived_observation(data: &[(&str, &str)]) -> Observation {
                    Observation::Available {
                        data: data
                            .iter()
                            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                            .collect(),
                        resource_version: "1".into(),
                    }
                }

                fn status(
                    runtime: &crate::handlers::HandlerRuntime,
                    id: &str,
                ) -> TestResult<(Option<u64>, usize)> {
                    let status = runtime
                        .statuses()
                        .into_iter()
                        .find(|status| status.id == id)
                        .ok_or("handler status must exist")?;
                    Ok((status.last_run_millis_ago, status.queue_depth))
                }

                /// The revision the upstream's real (non-dry-run) commit
                /// PATCH stamped onto its output.
                fn committed_revision(calls: &Calls) -> TestResult<String> {
                    let calls = calls.lock().map_err(|_| "calls mutex is poisoned")?;
                    let real_patch = calls
                        .iter()
                        .rev()
                        .find(|(method, uri, _)| {
                            *method == Method::PATCH && !uri.contains("dryRun")
                        })
                        .ok_or("expected the upstream's real commit PATCH")?;
                    Ok(real_patch.2["metadata"]["annotations"]
                        [crate::handlers::HANDLER_INPUT_REVISION_ANNOTATION]
                        .as_str()
                        .ok_or("the commit stamps the upstream's revision")?
                        .to_owned())
                }

                /// The upstream's committed output as `outputs_still_agree`
                /// re-reads it: same uid, stamped with `revision`.
                fn agreeing_output(revision: &str) -> Value {
                    json!({
                        "apiVersion":"v1","kind":"ConfigMap",
                        "metadata":{"name":"handler-derived","namespace":"workload","uid":"handler-derived-uid","resourceVersion":"6",
                            "annotations":{crate::handlers::HANDLER_INPUT_REVISION_ANNOTATION: revision}},
                        "data":{"a":"1","b":"2"},
                    })
                }

                #[tokio::test]
                async fn a_downstream_handler_waits_for_its_settled_upstream() -> TestResult {
                    let plan = chain_plan()?;
                    let (client, calls) = wire(commit_wire_responses());
                    let controller = controller(&plan, client)?;
                    let mut handler_runtime = crate::handlers::HandlerRuntime::new(
                        &plan,
                        CHAIN_HANDLERS,
                        "apsides-handler-example".into(),
                        Duration::from_millis(1),
                        Duration::from_millis(10),
                        None,
                    )?;
                    let applied_set = BTreeSet::from(["handler-derived".to_owned()]);
                    let output_uids = BTreeMap::from([(
                        "handler-derived".to_owned(),
                        "handler-derived-uid".to_owned(),
                    )]);
                    let mut observations = BTreeMap::from([
                        (
                            "handler-source".to_owned(),
                            derived_observation(&[("a", "1"), ("b", "2")]),
                        ),
                        ("handler-derived".to_owned(), derived_observation(&[])),
                    ]);

                    let (unused_client, _unused_calls) = wire(vec![]);
                    let conditions = handler_runtime
                        .run_cycle(
                            &plan,
                            &observations,
                            &applied_set,
                            &output_uids,
                            &unused_client,
                            &controller,
                        )
                        .await?;
                    assert_eq!(
                        conditions,
                        [RuntimeCondition {
                            reason_code: "handler-upstream-pending".into(),
                            resource_name: Some("consume".into()),
                        }],
                        "only the downstream is held, while its upstream runs"
                    );
                    assert_eq!(
                        status(&handler_runtime, "consume")?,
                        (None, 1),
                        "held, still queued, never run"
                    );
                    assert!(
                        status(&handler_runtime, "derive-keys")?.0.is_some(),
                        "the upstream ran"
                    );

                    observations.insert(
                        "handler-derived".to_owned(),
                        derived_observation(&[("a", "1"), ("b", "2")]),
                    );
                    let (agree_client, _agree_calls) =
                        wire(vec![agreeing_output(&committed_revision(&calls)?)]);
                    let conditions = handler_runtime
                        .run_cycle(
                            &plan,
                            &observations,
                            &applied_set,
                            &output_uids,
                            &agree_client,
                            &controller,
                        )
                        .await?;
                    assert!(
                        conditions.is_empty(),
                        "the downstream runs cleanly: {conditions:?}"
                    );
                    let (last_run, queue_depth) = status(&handler_runtime, "consume")?;
                    assert!(
                        last_run.is_some(),
                        "the downstream ran once its upstream settled"
                    );
                    assert_eq!(queue_depth, 0);
                    Ok(())
                }
            }
        }
    }
}
