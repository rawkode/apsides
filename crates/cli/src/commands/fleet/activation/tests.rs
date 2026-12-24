//! End-to-end tests launched by examples/fleet/drill/activation.py.
use crate::Result;
use std::{io::Read as _, path::PathBuf};

#[path = "tests/release.rs"]
mod packaged;

#[tokio::test]
#[ignore = "requires the compiled QA input from examples/fleet/drill/activation.py"]
async fn seal() -> Result<()> {
    let folder: PathBuf = serde_json::from_reader(std::io::stdin().lock().take(8192))?;
    packaged::seal(&folder).await
}

use super::{Authority, Invocation, Reservation, document};
use crate::commands::fleet::exchange::tests::Provider;
use compiler_core::{canonical_bytes, digest};
use coordination::{CLAIM_SNAPSHOT_SCHEMA, ClaimScope, ClaimSnapshotV1};
use fleet::waves::Ticket;
use platform::{NamespaceRegistry, NamespaceRegistryState, Versioned};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, sync::atomic::Ordering};
use tempfile::NamedTempFile;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Lab {
    descriptor: PathBuf,
    predecessor: Ticket,
    credential: String,
}

impl Lab {
    fn read() -> Result<Self> {
        platform::install_rustls_ring_provider()?;
        serde_json::from_reader(std::io::stdin().lock().take(64 * 1024))
            .map_err(|_| "invalid local test envelope".into())
    }

    fn context(&self, provider: &Provider) -> Result<Invocation> {
        let mut context: Invocation = document(&self.descriptor, "activation descriptor")?;
        let platform: fleet::catalog::Platform = document(&context.platform, "platform")?;
        let cluster = platform.clusters.get("qa-01").ok_or("missing QA")?;
        let endpoint = url::Url::parse(&cluster.endpoint)?;
        let ticket: Ticket = document(&context.ticket, "QA ticket")?;
        if endpoint.host_str() != Some("127.0.0.1")
            || endpoint.port().is_none()
            || ticket.subject.target != "qa"
        {
            return Err("activation test is restricted to local QA".into());
        }
        context.id_token_file = provider.jwt.path().to_owned();
        context.provider_ca = provider.ca.path().to_owned();
        fs::write(&context.identity_policy, canonical_bytes(&provider.policy)?)?;
        fs::write(&self.descriptor, canonical_bytes(&context)?)?;
        document(&self.descriptor, "activation descriptor")
    }
}

fn refused<T>(attempt: Result<T>, expected: &str) -> Result<()> {
    let err = attempt.err().ok_or("unexpected activation success")?;
    if !err.to_string().contains(expected) {
        return Err(format!("rejection did not match expected check {expected}").into());
    }
    Ok(())
}

fn temporary(value: &impl Serialize) -> Result<NamedTempFile> {
    let file = NamedTempFile::new()?;
    fs::write(file.path(), canonical_bytes(value)?)?;
    Ok(file)
}

#[test]
fn crossing_a_shorter_authority_during_the_last_read_is_not_success() -> Result<()> {
    let deadlines = [110, 100, 90, 80];
    for (index, name) in ["permit", "projection", "grant", "placement"]
        .iter()
        .enumerate()
    {
        let mut caps = deadlines;
        caps[index] = 70;
        let expiry = *caps.iter().min().ok_or("no deadlines")?;
        for done in [68, 69, 70, 72] {
            let clock = std::cell::Cell::new(69_i64);
            let result = super::after_read(
                expiry,
                || {
                    clock.set(done);
                    Ok(())
                },
                || Ok(clock.get()),
            );
            assert_eq!(result.is_ok(), done == 69, "wrong decision for {name}");
        }
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn only_a_lagging_witness_is_awaited_within_a_bound() -> Result<()> {
    let lagging = || fleet::Error::Unwitnessed("delivery");
    for (signed_after, accepted) in [(0, true), (3, true), (u32::MAX, false)] {
        let reads = std::cell::Cell::new(0);
        let start = tokio::time::Instant::now();
        let result = super::witnessed(|| {
            let read = reads.replace(reads.get() + 1);
            async move {
                (read >= signed_after)
                    .then_some(())
                    .ok_or_else(|| lagging().into())
            }
        })
        .await;
        assert_eq!(result.is_ok(), accepted);
        assert!(start.elapsed() <= super::WITNESS_WAIT);
        if accepted {
            assert_eq!(reads.get(), signed_after + 1);
        }
    }
    let reads = std::cell::Cell::new(0);
    let refusal = super::witnessed(|| {
        reads.set(reads.get() + 1);
        async { Err("stale delivery reservation".into()) }
    })
    .await;
    refused(refusal, "stale delivery reservation")?;
    assert_eq!(reads.get(), 1);
    Ok(())
}

fn wrong_inputs(context: &Invocation) -> Result<()> {
    let mut wrong = context.clone();
    let mut ticket: Ticket = document(&wrong.ticket, "ticket")?;
    ticket.nonce = digest(&"unreserved")?;
    let changed = temporary(&ticket)?;
    wrong.ticket = changed.path().to_owned();
    refused(Reservation::load(wrong), "superseded reservation")?;

    let mut wrong = context.clone();
    wrong.activation_permit = digest(&"superseded")?;
    refused(Reservation::load(wrong), "reservation mismatch")?;

    let mut wrong = context.clone();
    let mut catalog: Value = document(&wrong.catalog, "catalog")?;
    catalog["sources"]["application"]["revision"] = json!("2".repeat(40));
    let changed = temporary(&catalog)?;
    wrong.catalog = changed.path().to_owned();
    refused(Reservation::load(wrong), "review changed since approval")
}

fn previous_registry(
    authority: &Authority,
    prior: &Ticket,
) -> Result<Versioned<NamespaceRegistry>> {
    let old = &prior.subject.release;
    let target = authority.reservation.binding()?;
    let names = deploy::allocation_names(&old.registry_uid, old.sequence)?;
    let allocation = deploy::GenerationAllocation {
        registry_uid: old.registry_uid.clone(),
        sequence: old.sequence,
        generation_id: old.generation.clone(),
        transition_id: old.transition.clone(),
        service_account_name: names.service_account_name,
        artifact_digest: old.release_digest.clone(),
        ir_digest: old.ir_digest.clone(),
        inventory_metadata_digest: digest(&"fixture inventory")?,
    };
    deploy::validate_allocation(&allocation)?;
    let history = deploy::GenerationHistory {
        domain_id: target.domain.clone(),
        cluster_binding: target.cluster_binding.clone(),
        revision: "1".to_owned(),
        active_allocation: Some(allocation),
    };
    let snapshot = ClaimSnapshotV1 {
        schema_version: CLAIM_SNAPSHOT_SCHEMA.into(),
        scope: ClaimScope {
            registry_uid: old.registry_uid.clone(),
            cluster_binding: target.cluster_binding.clone(),
            control_namespace: authority.cluster.control_namespace.clone(),
            workload_namespace: target.namespace.clone(),
        },
        claims: vec![],
    };
    let state = NamespaceRegistryState {
        registry_uid: old.registry_uid.clone(),
        next_sequence: old.sequence + 1,
        schema_version: platform::REGISTRY_SCHEMA_VERSION.into(),
        cluster_binding: target.cluster_binding.clone(),
        workload_namespace: target.namespace.clone(),
        claim_snapshot: snapshot.reference()?,
        histories: BTreeMap::from([(target.domain.clone(), history)]),
        active_writer_checkpoints: BTreeMap::new(),
        audit_heads: BTreeMap::new(),
        transitions: BTreeMap::new(),
    };
    Ok(Versioned {
        value: state.hydrate(&snapshot)?,
        uid: old.registry_uid.clone(),
        resource_version: "13".into(),
    })
}

fn registry_checks(authority: &Authority, prior: &Ticket) -> Result<()> {
    let release = &authority.reservation.ticket.subject.release;
    let policy = &release.policy_digest;
    let registry = previous_registry(authority, prior)?;
    authority.registry(&registry, policy)?;
    refused(
        authority.registry(&registry, &digest(&"wrong")?),
        "registry identity",
    )?;
    let mut wrong = registry.clone();
    wrong.uid.push('0');
    refused(authority.registry(&wrong, policy), "registry identity")?;
    let mut wrong = registry.clone();
    wrong.value.next_sequence += 1;
    refused(
        authority.registry(&wrong, policy),
        "generation precondition",
    )?;
    let mut substitute = registry.clone();
    substitute
        .value
        .histories
        .values_mut()
        .next()
        .and_then(|h| h.active_allocation.as_mut())
        .ok_or("no predecessor")?
        .artifact_digest = digest(&"silent predecessor swap")?;
    refused(
        authority.check_entry(&substitute, policy),
        "archived predecessor differs",
    )?;
    let mut missing = registry;
    missing.value.histories.clear();
    refused(
        authority.registry(&missing, policy),
        "generation precondition",
    )
}

async fn validate_release(authority: &Authority) -> Result<()> {
    let root = &authority.reservation.descriptor.release;
    let folder = root.parent().ok_or("test release has no parent")?;
    let trust: release::TrustPolicy = document(&folder.join("trust.json"), "trust")?;
    let primary = release::verify_candidate(root, &trust).await?;
    authority.verify_candidate(&primary)?;
    let replacement = release::verify_candidate(&folder.join("alternate"), &trust).await?;
    assert_eq!(
        replacement.compiled().ir_digest,
        primary.compiled().ir_digest
    );
    refused(authority.verify_candidate(&replacement), "signed release")?;
    let mut changed_trust = trust;
    changed_trust
        .approved_compiler_digests
        .push(digest(&"additional compiler")?);
    let other_policy = release::verify_candidate(root, &changed_trust).await?;
    refused(authority.verify_candidate(&other_policy), "trust policy")
}

#[tokio::test]
#[ignore = "requires examples/fleet/drill/activation.py and a loopback API server"]
async fn authorized() -> Result<()> {
    let lab = Lab::read()?;
    let wrong_attempt = Provider::deployment("unused".into(), "2").await?;
    let invocation = lab.context(&wrong_attempt)?;
    wrong_inputs(&invocation)?;
    let ticket = Reservation::load(invocation)?;
    refused(Authority::authenticate(ticket, None).await, "OIDC executor")?;
    assert_eq!(wrong_attempt.calls.load(Ordering::SeqCst), 0);

    let provider = Provider::deployment(lab.credential.clone(), "1").await?;
    let context = lab.context(&provider)?;
    let reservation = Reservation::load(context)?;
    let mut alternate = reservation.clone();
    alternate.descriptor.release = alternate.descriptor.release.with_file_name("alternate");
    let descriptor = temporary(&alternate.descriptor)?;
    refused(
        super::preflight(descriptor.path()),
        "release manifest or source differs",
    )?;
    refused(
        Authority::authenticate(alternate, None).await,
        "release manifest or source differs",
    )?;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    let path = reservation.descriptor.release.join("sbom.json");
    let original = fs::read(&path)?;
    fs::write(&path, b"{}")?;
    let altered = Authority::authenticate(reservation.clone(), None).await;
    fs::write(&path, original)?;
    refused(altered, "payload digest mismatch")?;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);

    refused(
        Authority::authenticate(reservation.clone(), Some(("superseded", "superseded"))).await,
        "placement differs from preflight",
    )?;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    let report: fleet::signature::Signed<fleet::placement::Sample> =
        document(&reservation.descriptor.placement, "placement evidence")?;
    let sample = digest(&report)?;
    let retention = digest(&reservation.retention()?)?;
    refused(
        Authority::authenticate(reservation.clone(), Some((&sample, "replaced"))).await,
        "rollback availability differs from preflight",
    )?;
    let sidecar = reservation
        .descriptor
        .release
        .join(release::PROVENANCE_BUNDLE);
    let saved = fs::read(&sidecar)?;
    fs::write(&sidecar, b"{}")?;
    let changed = Authority::authenticate(reservation.clone(), None).await;
    fs::write(&sidecar, saved)?;
    refused(changed, "release provenance differs from retained evidence")?;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    let authorized = Authority::authenticate(reservation, Some((&sample, &retention))).await?;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert_eq!(authorized.actor.environment, "qa");
    assert_eq!(authorized.actor.run_attempt, "1");
    validate_release(&authorized).await?;
    registry_checks(&authorized, &lab.predecessor)?;
    let issued = authorized.issue_deployment().await?;
    assert_eq!(issued.identity().service_account_name, "qa-issued");
    authorized
        .check_deployment_access(issued.platform())
        .await?;
    // An otherwise valid preflight cannot survive a change in protected policy.
    let paths = &authorized.reservation.descriptor;
    for (file, field, error) in [
        (&paths.retention, "signature", "rollback proof changed"),
        (
            &paths.identity_policy,
            "actor",
            "deployment identity changed",
        ),
        (
            &paths.wave_policy,
            "fleetId",
            "deployment authority inputs changed",
        ),
        (
            &paths.fence_policy,
            "clusterBinding",
            "deployment authority inputs changed",
        ),
    ] {
        let saved = fs::read(file)?;
        let mut data: Value = serde_json::from_slice(&saved)?;
        data[field] = json!("revoked");
        fs::write(file, canonical_bytes(&data)?)?;
        let changed = authorized.recheck().await;
        fs::write(file, saved)?;
        refused(changed, error)?;
    }
    let file = &authorized.reservation.descriptor.placement;
    let saved = fs::read(file)?;
    let mut report: Value = serde_json::from_slice(&saved)?;
    report["payload"]["minZones"] = json!(2);
    fs::write(file, canonical_bytes(&report)?)?;
    let changed = authorized.recheck().await;
    fs::write(file, saved)?;
    refused(changed, "placement evidence expired or changed")
}

#[tokio::test]
#[ignore = "requires fragmented headroom in examples/fleet/drill/activation.py"]
async fn insufficient_capacity() -> Result<()> {
    let lab = Lab::read()?;
    let provider = Provider::deployment("unused".into(), "1").await?;
    let reservation = Reservation::load(lab.context(&provider)?)?;
    refused(
        Authority::authenticate(reservation, None).await,
        "placement preflight held activation",
    )?;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a distinct over-granted executor in examples/fleet/drill/activation.py"]
async fn issued_overgrant() -> Result<()> {
    let lab = Lab::read()?;
    let provider = Provider::deployment(lab.credential.clone(), "1").await?;
    let reservation = Reservation::load(lab.context(&provider)?)?;
    let authority = Authority::authenticate(reservation, None).await?;
    refused(
        authority.issue_deployment().await,
        "unexpected additive fleet permission",
    )?;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
#[ignore = "requires the over-granted identity in examples/fleet/drill/activation.py"]
async fn overgrant() -> Result<()> {
    let lab = Lab::read()?;
    let provider = Provider::deployment(lab.credential.clone(), "1").await?;
    let reservation = Reservation::load(lab.context(&provider)?)?;
    refused(
        Authority::authenticate(reservation, None).await,
        "unexpected additive fleet permission",
    )?;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
#[ignore = "requires independent recovery approval from examples/fleet/drill/activation.py"]
async fn recovery() -> Result<()> {
    let lab = Lab::read()?;
    let old = Provider::deployment("unused".into(), "1").await?;
    let reservation = Reservation::load(lab.context(&old)?)?;
    refused(
        Authority::authenticate(reservation, None).await,
        "OIDC executor",
    )?;
    assert_eq!(old.calls.load(Ordering::SeqCst), 0);

    let provider = Provider::deployment(lab.credential.clone(), "2").await?;
    let reservation = Reservation::load(lab.context(&provider)?)?;
    let auth = Authority::authenticate(reservation, None).await?;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert_eq!(auth.actor.run_attempt, "2");
    validate_release(&auth).await?;
    let issued = auth.issue_deployment().await?;
    auth.check_deployment_access(issued.platform()).await?;
    let args = super::deploy_arguments(
        &auth.reservation.ticket,
        auth.reservation.descriptor.release.clone(),
    );
    assert_eq!(args.executor.as_deref(), Some("github-812-1"));
    assert_eq!(args.capacity, Some(crate::cli::fleet::Capacity::Resize));
    let registry = previous_registry(&auth, &lab.predecessor)?;
    refused(
        auth.check_entry(
            &registry,
            &auth.reservation.ticket.subject.release.policy_digest,
        ),
        "missing interrupted transition",
    )
}

#[tokio::test]
#[ignore = "requires the changed local source in examples/fleet/drill/activation.py"]
async fn changed_source() -> Result<()> {
    let lab = Lab::read()?;
    let provider = Provider::deployment(lab.credential.clone(), "2").await?;
    let reservation = Reservation::load(lab.context(&provider)?)?;
    refused(
        Authority::authenticate(reservation, None).await,
        "lags the canonical observation",
    )?;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a frozen profile in examples/fleet/drill/activation.py"]
async fn frozen() -> Result<()> {
    let lab = Lab::read()?;
    let provider = Provider::deployment("unused".into(), "2").await?;
    let context = lab.context(&provider)?;
    refused(Reservation::load(context.clone()), "profile frozen")?;
    // Model a job that finished reading the signed wave before the freeze.
    let reservation = Reservation::read_wave(context)?;
    refused(
        Authority::authenticate(reservation, None).await,
        "profile frozen",
    )?;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    Ok(())
}
