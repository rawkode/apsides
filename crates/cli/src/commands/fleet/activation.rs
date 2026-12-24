//! Trusted entry point for externally deployed fleet controllers. Do not
//! touch the default kubeconfig or check out application code in this path.
use super::{compile, discovery, document, exchange, now, resolve};
use crate::{
    Result,
    cli::{
        ReleaseInput,
        fleet::{Capacity, Inputs, ProtectedDeploy},
    },
    commands::fleet::protected,
};
use compiler_core::{CompiledPlan, derive_surface, digest};
use fleet::{
    catalog::{Binding, Platform, Resolved, Stage},
    fence::{Fence, Kind, Policy as BarrierPolicy},
    identity::{Actor, Policy as Identity},
    placement::{Assessment, Sample},
    profile::Cluster,
    retention::Availability,
    signature::Signed,
    waves::{Action, Journal, Policy, Review, Ticket},
};
use kube::{Client, Config};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::time::{Instant, sleep, timeout_at};

/// How long one check waits for a witness to sign a newer journal head, and
/// how often it reads all evidence again. A command for another target moves
/// the shared head while this activation runs.
const WITNESS_WAIT: Duration = Duration::from_secs(30);
const WITNESS_POLL: Duration = Duration::from_secs(1);

/// One protected invocation descriptor. Each authority comes from outside
/// the release directory and apart from the bearer token provided by CI.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Invocation {
    platform: PathBuf,
    catalog: PathBuf,
    snapshots: PathBuf,
    release: PathBuf,
    ticket: PathBuf,
    wave_policy: PathBuf,
    wave_database: PathBuf,
    fence_policy: PathBuf,
    fence_database: PathBuf,
    activation_permit: String,
    placement: PathBuf,
    retention: PathBuf,
    identity_policy: PathBuf,
    provider_ca: PathBuf,
    id_token_file: PathBuf,
    cluster_ca: PathBuf,
}

#[derive(Clone)]
struct Reservation {
    reviewed: Review,
    ticket: Ticket,
    wave_policy: Policy,
    fence_policy: BarrierPolicy,
    descriptor: Invocation,
}

/// Constructible only by the protected path after scoped token exchange.
#[derive(Clone)]
pub(crate) struct Authority {
    reservation: Reservation,
    cluster: Cluster,
    pub(crate) config: Config,
    bootstrap: Client,
    actor: Actor,
    expires_at: u64,
    deadline: Instant,
    placement: Assessment,
    retention: Box<Signed<Availability>>,
    identity_digest: String,
}

const fn environment(stage: Stage) -> &'static str {
    match stage {
        Stage::Qa => "qa",
        Stage::Staging => "staging",
        Stage::PreProduction => "pre-production",
        Stage::Production => "production",
        Stage::Preview => "preview",
    }
}

impl Reservation {
    fn load(descriptor: Invocation) -> Result<Self> {
        let initial = Self::read_wave(descriptor)?;
        initial.check_permit()?;
        Ok(initial)
    }

    fn read_wave(descriptor: Invocation) -> Result<Self> {
        let ticket: Ticket = document(&descriptor.ticket, "delivery ticket")?;
        let wave_policy: Policy = document(&descriptor.wave_policy, "delivery policy")?;
        let fence_policy: BarrierPolicy =
            document(&descriptor.fence_policy, "profile barrier policy")?;
        let reviewed = Journal::open(&descriptor.wave_database, wave_policy.clone())?
            .authorize_live(&ticket)?
            .review;
        let fresh = resolve(&Inputs {
            catalog: descriptor.catalog.clone(),
            platform: descriptor.platform.clone(),
            snapshots: descriptor.snapshots.clone(),
        })?;
        if reviewed.resolution != fresh
            || reviewed.subject(&ticket.subject.target)? != ticket.subject
        {
            return Err(
                "review changed since approval. Re-resolve and authorize a new generation".into(),
            );
        }
        Ok(Self {
            reviewed,
            ticket,
            wave_policy,
            fence_policy,
            descriptor,
        })
    }

    fn check_policies(&self) -> Result<()> {
        let paths = &self.descriptor;
        let waves: Policy = document(&paths.wave_policy, "delivery policy")?;
        let fence: BarrierPolicy = document(&paths.fence_policy, "profile barrier policy")?;
        let platform: Platform = document(&paths.platform, "platform")?;
        if digest(&waves)? != digest(&self.wave_policy)?
            || digest(&fence)? != digest(&self.fence_policy)?
            || digest(&platform)? != self.reviewed.resolution.platform_digest
        {
            return Err("deployment authority inputs changed".into());
        }
        platform.validate(now()?)?;
        waves.check_custody(&platform)?;
        Ok(())
    }

    fn retention(&self) -> Result<Signed<Availability>> {
        document(&self.descriptor.retention, "rollback availability")
    }

    fn check_identity(&self, expected: &str) -> Result<()> {
        let live: Identity =
            document(&self.descriptor.identity_policy, "workload identity policy")?;
        if digest(&live)? != expected {
            return Err("deployment identity changed".into());
        }
        Ok(())
    }

    fn check_authority(&self, retention: &Signed<Availability>) -> Result<i64> {
        self.check_policies()?;
        let current = Journal::open(&self.descriptor.wave_database, self.wave_policy.clone())?
            .authorize_live(&self.ticket)?;
        if current.review != self.reviewed {
            return Err("stale delivery reservation".into());
        }
        let fence_until = self.check_permit()?;
        let bundle = super::bytes(
            &self.descriptor.release.join(release::PROVENANCE_BUNDLE),
            release::payload_limit(release::PROVENANCE_BUNDLE).try_into()?,
        )?;
        if self.retention()? != *retention {
            return Err("rollback proof changed during activation".into());
        }
        let time = now()?;
        let proof = retention.check(&self.wave_policy, &self.reviewed, &self.ticket, time)?;
        let bundle_digest = format!("sha256:{:x}", Sha256::digest(bundle));
        if proof
            .current
            .payload
            .archive
            .artifact
            .as_ref()
            .is_none_or(|a| a.provenance_digest != bundle_digest)
        {
            return Err("release provenance differs from retained evidence".into());
        }
        current.check_at(time)?;
        if time >= fence_until {
            return Err("writer permit expired".into());
        }
        Ok(current.expires_at.min(fence_until).min(proof.expires_at))
    }

    fn selected(&self) -> Result<&Resolved> {
        Ok(self
            .reviewed
            .resolution
            .checked_target(&self.ticket.subject.target)?)
    }

    fn binding(&self) -> Result<&Binding> {
        Ok(&self.selected()?.input.profile)
    }

    fn check_permit(&self) -> Result<i64> {
        let subject = &self.ticket.subject;
        let binding = self.binding()?;
        if self.fence_policy.cluster_binding != binding.cluster_binding {
            return Err("wrong profile journal".into());
        }
        Ok(
            Fence::open_read_only(&self.descriptor.fence_database, self.fence_policy.clone())?
                .check_permit_live(
                    binding,
                    &self.descriptor.activation_permit,
                    subject.revision,
                    &digest(subject)?,
                    &digest(&("apsides.dev/fleet-activation/v1", &self.ticket))?,
                    Kind::Activation,
                )?,
        )
    }

    fn assess(&self, plan: &CompiledPlan, cluster: &Cluster) -> Result<Assessment> {
        let name = &self.binding()?.cluster_binding;
        let snapshot = self.descriptor.snapshots.join(format!("{name}.json"));
        let sample: Signed<Sample> = document(&self.descriptor.placement, "placement evidence")?;
        Ok(Sample::verify(
            &sample,
            &self.ticket,
            plan,
            cluster,
            &document(&snapshot, "signed cluster snapshot")?,
            now()?,
        )?)
    }

    fn check_placement(&self, expected: &Assessment, deadline: i64) -> Result<()> {
        after_read(
            deadline.min(expected.valid_until()),
            || {
                let current = document(&self.descriptor.placement, "placement evidence")?;
                expected.check_current(&current, now()?)?;
                Ok(())
            },
            now,
        )
    }

    fn approved_plan(&self) -> Result<CompiledPlan> {
        let (manifest, plan, bytes) = release::read_release(&self.descriptor.release)?;
        let source = self
            .reviewed
            .resolution
            .sources
            .get("application")
            .ok_or("missing source")?;
        if format!("sha256:{:x}", Sha256::digest(&bytes))
            != self.ticket.subject.release.release_digest
            || manifest.source.repository != format!("https://github.com/{}", source.repository)
            || manifest.source.commit != source.revision
        {
            return Err("release manifest or source differs from approval".into());
        }
        self.check_plan(&plan, &manifest.source.inputs_digest)?;
        Ok(plan)
    }

    fn check_plan(&self, plan: &CompiledPlan, signed_inputs: &str) -> Result<()> {
        let expected = &self.ticket.subject.release;
        self.selected()?.check(plan)?;
        let app = self
            .reviewed
            .resolution
            .sources
            .get("application")
            .ok_or("missing source")?;
        compile::check_provenance(
            plan,
            &app.lock_digest,
            &self.descriptor.release,
            Some(signed_inputs),
        )?;
        if plan.ir_digest != expected.ir_digest
            || digest(&derive_surface(plan))? != expected.surface_digest
        {
            return Err("released IR or permission surface differs from approval".into());
        }
        Ok(())
    }

    fn exchange_scope(&self, identity: &Identity, platform: &Platform) -> Result<Cluster> {
        let entry = self.selected()?;
        let b = &entry.input.profile;
        let source = self
            .reviewed
            .resolution
            .sources
            .get("application")
            .ok_or("missing source")?;
        if digest(platform)? != self.reviewed.resolution.platform_digest
            || &platform.binding(&b.target)? != b
            || identity.target != b.target
            || identity.cluster_binding != b.cluster_binding
            || identity.namespace != b.namespace
            || identity.domain != b.domain
            || identity.purpose != "deploy"
            || identity.environment != environment(entry.stage)
            || identity.repository != source.repository
            || identity.sha != source.revision
        {
            return Err("protected deployment scope or approved source changed".into());
        }
        Ok(platform
            .clusters
            .get(&b.cluster_binding)
            .ok_or("missing cluster")?
            .clone())
    }
}

/// A file read or a signature check can consume the last second of a
/// shorter authority, even while an older monotonic timeout is still valid.
fn after_read(
    end: i64,
    read: impl FnOnce() -> Result<()>,
    clock: impl Fn() -> Result<i64>,
) -> Result<()> {
    let start = clock()?;
    if start >= end {
        return Err("activation evidence expired before final read".into());
    }
    let elapsed = Instant::now();
    read()?;
    let finished = clock()?;
    if finished < start
        || finished >= end
        || elapsed.elapsed().as_secs() >= u64::try_from(end - start)?
    {
        return Err("activation evidence expired during final read".into());
    }
    Ok(())
}

/// Snapshot a monotonic deadline in addition to the journals' wall clock
/// watermarks. A late network response cannot extend a subordinate credential.
fn deployment_deadline(grant: u64, permit: i64, review: i64) -> Result<Instant> {
    let expiry = grant.min(u64::try_from(permit.min(review))?);
    let start = Instant::now();
    let end = UNIX_EPOCH
        .checked_add(Duration::from_secs(expiry))
        .ok_or("invalid activation expiry")?;
    let remaining = end
        .duration_since(SystemTime::now())
        .map_err(|_| "expired activation")?;
    start
        .checked_add(remaining)
        .ok_or_else(|| "invalid activation deadline".into())
}

/// Inspect only the protected files. No Kubernetes token or provider request
/// is needed to explain a placement hold. Deployment repeats this assessment.
pub(super) fn preflight(path: &Path) -> Result<()> {
    let reservation = Reservation::load(document(path, "trusted activation descriptor")?)?;
    let platform: Platform = document(&reservation.descriptor.platform, "platform")?;
    platform.validate(now()?)?;
    if digest(&platform)? != reservation.reviewed.resolution.platform_digest {
        return Err("deployment authority inputs changed".into());
    }
    let cluster = platform
        .clusters
        .get(&reservation.binding()?.cluster_binding)
        .ok_or("missing cluster")?;
    let plan = reservation.approved_plan()?;
    let assessment = reservation.assess(&plan, cluster)?;
    let retention = reservation.retention()?;
    let valid_until = reservation
        .check_authority(&retention)?
        .min(assessment.valid_until());
    reservation.check_placement(&assessment, valid_until)?;
    crate::report::emit(&json!({"assessment":assessment, "validUntil":valid_until,
        "retentionDigest": digest(&retention)?}))?;
    Ok(assessment.allow()?)
}

impl Authority {
    async fn authenticate(reservation: Reservation, pins: Option<(&str, &str)>) -> Result<Self> {
        let paths = &reservation.descriptor;
        let platform: Platform = document(&paths.platform, "platform")?;
        platform.validate(now()?)?;
        let policy: Identity = document(&paths.identity_policy, "workload identity policy")?;
        let cluster = reservation.exchange_scope(&policy, &platform)?;
        let plan = reservation.approved_plan()?;
        let identity_digest = digest(&policy)?;
        let placement = reservation.assess(&plan, &cluster)?;
        placement.allow()?;
        let retention = Box::new(reservation.retention()?);
        if let Some((sample, proof)) = pins {
            if sample != placement.evidence_digest() {
                return Err("placement differs from preflight".into());
            }
            retention.require_preflight(proof)?;
        }
        let authority_end = reservation.check_authority(&retention)?;
        reservation.check_placement(&placement, authority_end)?;
        let placement_end = placement.valid_until();
        let placement_deadline = deployment_deadline(
            u64::try_from(placement_end)?,
            authority_end,
            reservation.reviewed.expires_at,
        )?;
        let grant = exchange::grant(
            &policy,
            &paths.provider_ca,
            &paths.id_token_file,
            &reservation.ticket.executor,
            || {
                reservation.check_identity(&identity_digest)?;
                let until = reservation.check_authority(&retention)?;
                reservation.check_placement(&placement, until)?;
                if Instant::now() >= placement_deadline {
                    return Err("expired placement deadline".into());
                }
                Ok(())
            },
        )
        .await?;
        let config = discovery::config_for(&cluster, &paths.cluster_ca, grant.bearer())?;
        let bootstrap =
            Client::try_from(config.clone()).map_err(|_| "invalid deployment transport")?;
        let deadline = deployment_deadline(
            grant.expires_at,
            reservation.check_authority(&retention)?,
            reservation.reviewed.expires_at,
        )?;
        let result = Self {
            reservation,
            deadline: deadline.min(placement_deadline),
            placement,
            retention,
            identity_digest,
            cluster,
            config,
            bootstrap,
            actor: grant.actor,
            expires_at: grant.expires_at,
        };
        result.recheck().await?;
        result.check_access().await?;
        Ok(result)
    }

    async fn check_access(&self) -> Result<()> {
        timeout_at(
            self.deadline,
            platform::check_fleet_access(&self.bootstrap, None),
        )
        .await
        .map_err(|_| "expired during fleet permission review")??;
        self.recheck().await
    }

    // The provider credential only bootstraps a distinct, bound Kubernetes
    // identity. No protected state may be mutated using an unprobed bearer.
    pub(crate) async fn issue_deployment(&self) -> Result<platform::IssuedDeployment> {
        self.check_access().await?;
        let binding = self.reservation.binding()?;
        let guard = std::sync::Arc::new(self.clone());
        let issued = platform::IssuedDeployment::connect_guarded(
            self.config.clone(),
            &self.cluster.control_namespace,
            &binding.namespace,
            &binding.cluster_binding,
            &binding.domain,
            move || {
                let check = guard.clone();
                async move { check.recheck().await.is_ok() }
            },
        )
        .await?;
        self.check_deployment_access(issued.platform()).await?;
        Ok(issued)
    }

    pub(crate) async fn check_deployment_access(
        &self,
        platform: &platform::PlatformClient,
    ) -> Result<()> {
        let domain = &self.reservation.binding()?.domain;
        self.check_access().await?;
        timeout_at(self.deadline, platform.check_issued_fleet_access(domain))
            .await
            .map_err(|_| "expired during issued permission review")??;
        self.recheck().await
    }

    pub(crate) fn verify_candidate(
        &self,
        verified: &release::IntegrityVerifiedCandidate,
    ) -> Result<()> {
        let approved = &self.reservation.ticket.subject.release;
        let source = &verified.manifest().source;
        let stored = self
            .retention
            .payload
            .current
            .payload
            .archive
            .artifact
            .as_ref()
            .ok_or("missing rollback artifact")?;
        if verified.release_digest() != approved.release_digest
            || verified.provenance_digest() != stored.provenance_digest
            || verified.trust_policy_digest() != approved.trust_policy_digest
            || source.repository != format!("https://github.com/{}", self.actor.repository)
            || source.commit != self.actor.sha
        {
            return Err("signed release or trust policy differs from approval".into());
        }
        self.reservation.check_plan(
            verified.compiled(),
            &verified.manifest().source.inputs_digest,
        )
    }

    pub(crate) fn registry(
        &self,
        registry: &platform::Versioned<platform::NamespaceRegistry>,
        policy: &str,
    ) -> Result<()> {
        let release = &self.reservation.ticket.subject.release;
        let binding = self.reservation.binding()?;
        let state = &registry.value;
        if registry.uid != release.registry_uid
            || state.registry_uid != release.registry_uid
            || state.cluster_binding != binding.cluster_binding
            || state.workload_namespace != binding.namespace
            || policy != release.policy_digest
        {
            return Err("registry identity, domain or policy changed".into());
        }
        let installed = state
            .histories
            .get(&binding.domain)
            .and_then(|h| h.active_allocation.as_ref());
        let active = installed.map(|a| &a.generation_id);
        let retention = &self.retention.payload;
        let ticket = &self.reservation.ticket;
        if let Some(transition) = state.transitions.get(&release.transition) {
            let allocation = transition.allocation();
            if transition.domain_id() != binding.domain
                || transition
                    .inputs
                    .previous
                    .as_ref()
                    .map(|prev| &prev.allocation.generation_id)
                    != release.expected_generation.as_ref()
                || transition.inputs.policy_digest != release.policy_digest
                || allocation.registry_uid != release.registry_uid
                || allocation.ir_digest != release.ir_digest
                || allocation.sequence != release.sequence
                || allocation.generation_id != release.generation
                || allocation.artifact_digest != release.release_digest
                || (active != release.expected_generation.as_ref()
                    && active != Some(&release.generation))
            {
                return Err("cannot resume a different pending or superseded generation".into());
            }
            // Once committed, the active generation is the candidate. The
            // original predecessor is still bound by the transition record.
            retention.check_baseline(
                ticket,
                transition.inputs.previous.as_ref().map(|p| &p.allocation),
            )?;
        } else if state.next_sequence != release.sequence
            || active != release.expected_generation.as_ref()
        {
            return Err("generation precondition changed since review".into());
        }
        if active == release.expected_generation.as_ref() {
            retention.check_baseline(ticket, installed)?;
        }
        Ok(())
    }

    /// Only the initial read can equal the independently observed point.
    /// The claim itself advances resourceVersion without changing the record.
    pub(crate) fn check_entry(
        &self,
        registry: &platform::Versioned<platform::NamespaceRegistry>,
        policy: &str,
    ) -> Result<()> {
        self.registry(registry, policy)?;
        if let Some(recovery) = &self.reservation.ticket.recovery {
            require_recovery_point(registry, &recovery.point)?;
        }
        Ok(())
    }

    /// Consume one signed recovery authorization before any transition
    /// work, including a possible capacity resize.
    pub(crate) async fn claim_recovery(&self, session: &platform::TransitionSession) -> Result<()> {
        let ticket = &self.reservation.ticket;
        if let Some(recovery) = &ticket.recovery {
            let claim = session
                .prepare_recovery(&recovery.point, &digest(ticket)?)
                .await?;
            self.check_deployment_access(session).await?;
            self.recheck().await?;
            claim.claim().await?;
            self.recheck().await?;
        }
        Ok(())
    }

    pub(crate) async fn recheck_registry(
        &self,
        platform: &platform::PlatformClient,
        registry: &platform::Versioned<platform::NamespaceRegistry>,
    ) -> Result<()> {
        let domain = &self.reservation.binding()?.domain;
        self.registry(
            registry,
            &digest(&platform.load_policy(domain).await?.value)?,
        )?;
        self.check_deployment_access(platform).await
    }

    /// Every iteration of the protected transition must still be authorized.
    /// A lost connection or expired permit leaves a recoverable pending ticket.
    pub(crate) async fn recheck(&self) -> Result<()> {
        if Instant::now() >= self.deadline {
            return Err("expired activation deadline".into());
        }
        timeout_at(self.deadline, witnessed(|| self.live_evidence()))
            .await
            .map_err(|_| "timed out checking activation")??;
        if Instant::now() >= self.deadline {
            return Err("activation expired during read-back".into());
        }
        Ok(())
    }

    async fn live_evidence(&self) -> Result<()> {
        let b = self.reservation.binding()?;
        let projected = discovery::pinned_projection(&self.bootstrap, b).await?;
        let source = discovery::observe(&self.bootstrap, &self.cluster).await?;
        let input = discovery::read(&source, &self.cluster.kube_system_uid)?;
        let verified = discovery::verify_projection(&projected, b)?;
        self.reservation.check_identity(&self.identity_digest)?;
        let until = self
            .reservation
            .check_authority(&self.retention)?
            .min(verified.valid_until()?)
            .min(i64::try_from(self.expires_at)?)
            .min(self.placement.valid_until());
        after_read(
            until,
            || {
                self.reservation.check_placement(&self.placement, until)?;
                let time = now()?;
                verified.check_source(&input, time)?;
                self.placement.require_fit(&verified.snapshot, time)?;
                Ok(())
            },
            now,
        )
    }
}

/// Repeat the complete check while a journal head awaits its witness. Any other
/// refusal is final. Nothing is authorized before one whole check succeeds.
async fn witnessed<F: Future<Output = Result<()>>>(check: impl Fn() -> F) -> Result<()> {
    let end = Instant::now() + WITNESS_WAIT;
    loop {
        match check().await {
            Err(error)
                if matches!(
                    error.downcast_ref::<fleet::Error>(),
                    Some(fleet::Error::Unwitnessed(_))
                ) && Instant::now() + WITNESS_POLL < end =>
            {
                sleep(WITNESS_POLL).await;
            }
            outcome => return outcome,
        }
    }
}

fn require_recovery_point(
    registry: &platform::Versioned<platform::NamespaceRegistry>,
    point: &::deploy::RecoveryPoint,
) -> Result<()> {
    let stored = registry
        .value
        .transitions
        .get(&point.transition)
        .ok_or("missing interrupted transition. Recovery cannot allocate a new one")?;
    if !point.resumable()
        || registry.uid != point.registry_uid
        || stored.recovery_point(&registry.resource_version)? != *point
    {
        return Err("interrupted transition changed. Obtain fresh independent read-back".into());
    }
    Ok(())
}

fn deploy_arguments(ticket: &Ticket, release: PathBuf) -> ProtectedDeploy {
    ProtectedDeploy {
        release: ReleaseInput {
            artifact: Some(release),
            artifact_reference: None,
        },
        transition: Some(ticket.subject.release.transition.clone()),
        executor: Some(ticket.logical_executor().into()),
        ownership_intents: Vec::new(),
        capacity: ticket
            .recovery
            .as_ref()
            .and_then(|r| (r.action == Action::Resize).then_some(Capacity::Resize)),
    }
}

pub(super) async fn run(path: &Path, pins: Option<(&str, &str)>) -> Result<Value> {
    platform::install_rustls_ring_provider()?;
    let reservation = Reservation::load(document(path, "trusted activation descriptor")?)?;
    let authority = Authority::authenticate(reservation, pins).await?;
    let ticket = &authority.reservation.ticket;
    let args = deploy_arguments(ticket, authority.reservation.descriptor.release.clone());
    let outcome = timeout_at(
        authority.deadline,
        Box::pin(protected::deploy(&args, Some(&authority))),
    )
    .await
    .map_err(|_| "activation expired. Preserve the pending ticket until independent read-back")??;
    Ok(
        json!({"schemaVersion":"apsides.dev/fleet-attempt/v1","ticket":ticket,
        "actor":authority.actor,"placement":authority.placement,"retentionDigest":digest(&authority.retention)?,"outcome":outcome,"requiresIndependentReceipt":true}),
    )
}

#[cfg(test)]
mod tests;
