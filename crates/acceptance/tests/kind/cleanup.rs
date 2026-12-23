//! Last-type cleanup: the upgrade from `examples/cnpg/cleanup` to
//! `examples/cnpg` deletes the one `Backup` only the predecessor declares.

use crate::{support::committed_report, upgrade::create_api_settings};
use acceptance::{
    Error, Result, aps,
    bootstrap::Platform,
    cnpg, ensure,
    hold::{Hold, Target},
    objects::{Objects, deleting, text},
    observe::registry_metadata,
    pair::{
        CLEANUP_GROUP, CLEANUP_NAME, CLEANUP_RESOURCE, CONTROL_NAMESPACE, CleanupPair, DOMAIN,
        WORKLOAD_NAMESPACE,
    },
    scenario::{self, Scenario, ending, note},
    wait,
};
use deploy::{ClaimState, Phase, ProtectedClaim};
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Duration};
use test_cluster::process::{Ending, Running};

/// The finalizer the scenario puts on the pinned `Backup`.
const FINALIZER: &str = "acceptance.apsides.dev/cleanup-hold";
/// A `Backup` of the same type no release claims.
const UNCLAIMED: &str = "cleanup-unclaimed-control";
/// What `aps deploy` reports while a deleted object keeps a finalizer.
const PENDING: &str = "cleanup remains pending";
/// How cleanup refuses an object recreated under the claimed name.
const REPLACEMENT: &str = "cleanup refuses to delete a replacement UID";

/// Spec §28 "Delete the last resource of a type" and "Hold deletion with a
/// finalizer": with a test-owned finalizer on the claimed `Backup`, the
/// successor's controller deletes it and `aps deploy` reports cleanup pending while the
/// finalizer remains (`aps` is then killed rather than left to its 300 s loop).
/// Once the finalizer's owner removes it, rerunning `aps deploy` commits, the
/// `Backup` is gone, an unclaimed `Backup` of the same type is untouched, and
/// the successor's workload Role grants no `Backup` access.
#[tokio::test]
#[ignore = "creates a kind cluster; needs kind on podman or Docker and `cuenv task acceptancePrepare`"]
async fn cleanup_waits_for_a_finalizer_then_commits() -> Result {
    scenario::run("cleanup-finalizer", async |scenario| {
        let pair = CleanupPair::load(
            &scenario.inputs.cleanup_release,
            &scenario.inputs.successor_release,
        )?;
        let (platform, original, control_uid) = predecessor_committed(scenario, &pair).await?;
        finalizer_held(scenario, &pair, &platform, &original).await?;
        unrelated_preserved(scenario, &platform, &control_uid, false).await
    })
    .await
}

/// Spec §28 "Replace a cleanup target's UID": after the successor's cleanup
/// has pinned the claimed `Backup`'s UID (held in Cleaning by an admission
/// policy denying the controller's DELETE), the `Backup` is deleted and
/// recreated. Rerunning `aps deploy` must refuse to delete the new UID, keep
/// the claim Releasing for the original UID in Cleaning, leave the registry
/// unchanged and the replacement untouched, preserve the unclaimed `Backup`
/// and grant the successor's workload Role no `Backup` access.
#[tokio::test]
#[ignore = "creates a kind cluster; needs kind on podman or Docker and `cuenv task acceptancePrepare`"]
async fn cleanup_refuses_a_replacement_uid() -> Result {
    scenario::run("cleanup-replacement", async |scenario| {
        let pair = CleanupPair::load(
            &scenario.inputs.cleanup_release,
            &scenario.inputs.successor_release,
        )?;
        let (platform, original, control_uid) = predecessor_committed(scenario, &pair).await?;
        replacement_refused(scenario, &pair, &platform, &original).await?;
        unrelated_preserved(scenario, &platform, &control_uid, true).await
    })
    .await
}

/// Bootstrap under the cleanup policy, commit the predecessor, and create
/// the unclaimed `Backup`; returns the claimed `Backup` and the control UID.
async fn predecessor_committed(
    scenario: &mut Scenario<'_>,
    pair: &CleanupPair,
) -> Result<(Platform, Value, String)> {
    let policies = BTreeMap::from([(DOMAIN.to_owned(), pair.policy.clone())]);
    let platform = scenario
        .prepare(&[&pair.predecessor, &pair.successor], &policies)
        .await?;
    let objects = scenario.objects.clone();
    create_api_settings(&objects).await?;
    let run = scenario
        .deploy(&platform, &pair.predecessor.root, "deploy-predecessor")
        .await?;
    let committed = aps::committed(
        &run,
        &pair.predecessor.release_digest,
        &pair.predecessor.manifest.ir_digest,
    )?;
    cnpg::wait_ready(&objects, WORKLOAD_NAMESPACE).await?;
    let original = backup(&objects, CLEANUP_NAME)
        .await?
        .filter(|backup| !deleting(backup))
        .ok_or_else(|| Error::Check("the claimed Backup is absent or deleting".into()))?;
    let unclaimed = objects
        .create(&json!({
            "apiVersion": "postgresql.cnpg.io/v1", "kind": "Backup",
            "metadata": {"name": UNCLAIMED, "namespace": WORKLOAD_NAMESPACE},
            "spec": {"cluster": {"name": "cleanup-unconfigured-database"}},
        }))
        .await?;
    let control_uid = text(&unclaimed, "/metadata/uid").to_owned();
    ensure(
        !text(&original, "/metadata/uid").is_empty() && !control_uid.is_empty(),
        "a cleanup fixture has no UID",
    )?;
    scenario.recorder.check(
        "predecessor-committed-with-claimed-backup",
        &json!({
            "report": committed_report(&committed),
            "claimedUid": original["metadata"]["uid"],
            "unclaimedUid": unclaimed["metadata"]["uid"],
        }),
    );
    Ok((platform, original, control_uid))
}

async fn next_transition(platform: &Platform) -> Result<String> {
    let registry = platform.registry().await?.value;
    Ok(deploy::allocation_names(&registry.registry_uid, registry.next_sequence)?.transition_id)
}

/// An exit is terminal, even if it happens before the first poll. Only
/// transient API errors should be retried by `wait::until`.
async fn wait_for_pending_or_exit(
    running: &mut Running,
    uid: &str,
    mut read: impl AsyncFnMut() -> Result<Option<Value>>,
) -> Result {
    wait::until(
        "cleanup to report the held Backup pending",
        Duration::from_secs(280),
        async || {
            if running.exited()?.is_some() {
                return Ok(Some(()));
            }
            if !running.stderr().contains(PENDING) {
                return Ok(None);
            }
            Ok(read()
                .await?
                .is_some_and(|object| deleting(&object) && text(&object, "/metadata/uid") == uid)
                .then_some(()))
        },
    )
    .await
}

/// Only remove the test's own finalizer on the same Backup. The replace
/// request also carries this read's UID and resourceVersion.
fn release_hold(backup: &mut Value, uid: &str) -> Result {
    ensure(
        !uid.is_empty()
            && text(backup, "/metadata/uid") == uid
            && deleting(backup)
            && backup["metadata"]["finalizers"] == json!([FINALIZER]),
        "the Backup UID, deletion state or finalizers changed",
    )?;
    backup["metadata"]["finalizers"] = json!([]);
    Ok(())
}

async fn finalizer_held(
    scenario: &mut Scenario<'_>,
    pair: &CleanupPair,
    platform: &Platform,
    original: &Value,
) -> Result {
    let objects = scenario.objects.clone();
    let uid = text(original, "/metadata/uid");
    let mut held = original.clone();
    ensure(
        held["metadata"]["finalizers"].is_null() || held["metadata"]["finalizers"] == json!([]),
        "the claimed Backup already has a finalizer",
    )?;
    held["metadata"]["finalizers"] = json!([FINALIZER]);
    objects.replace(&held).await?;
    let transition = next_transition(platform).await?;

    note("deploying the successor until cleanup is pending");
    let mut running = scenario.spawn(platform, &pair.successor.root).await?;
    let pending = wait_for_pending_or_exit(&mut running, uid, async || {
        backup(&objects, CLEANUP_NAME).await
    })
    .await;
    // Always reap and save both streams, including on timeout or early exit.
    let (stop, output) = running.kill().await?;
    scenario.document("deploy-successor-pending", &output);
    let registry = platform.registry().await?.value;
    let phase = registry
        .transitions
        .get(&transition)
        .map(|stored| stored.record.phase);
    ensure(
        stop == Ending::Killed,
        format!(
            "aps deploy exited during the finalizer hold ({stop:?}, phase {phase:?}). See aps-deploy-successor-pending.stderr.log"
        ),
    )?;
    pending?;
    ensure(
        phase == Some(Phase::Cleaning) && releasing(&registry.claims, &transition, uid),
        "pending cleanup did not pin the original UID in Cleaning",
    )?;

    note("removing the finalizer and resuming");
    let mut released = backup(&objects, CLEANUP_NAME)
        .await?
        .ok_or_else(|| Error::Check("the held Backup disappeared".into()))?;
    release_hold(&mut released, uid)?;
    objects.replace(&released).await?;
    let run = scenario
        .deploy(platform, &pair.successor.root, "deploy-successor-resumed")
        .await?;
    let committed = aps::committed(
        &run,
        &pair.successor.release_digest,
        &pair.successor.manifest.ir_digest,
    )?;
    ensure(
        committed.transition == transition && backup(&objects, CLEANUP_NAME).await?.is_none(),
        "cleanup committed another transition or before the Backup was gone",
    )?;
    let registry = platform.registry().await?;
    ensure(
        !registry
            .value
            .claims
            .iter()
            .any(|claim| claim.identity.name == CLEANUP_NAME),
        "the Backup's claim outlived its cleanup",
    )?;
    scenario.recorder.check(
        "finalizer-pending-then-last-type-cleanup",
        &json!({
            "originalUid": uid,
            "finalizer": FINALIZER,
            "pendingStop": ending(stop),
            "report": committed_report(&committed),
        }),
    );
    Ok(())
}

async fn replacement_refused(
    scenario: &mut Scenario<'_>,
    pair: &CleanupPair,
    platform: &Platform,
    original: &Value,
) -> Result {
    let objects = scenario.objects.clone();
    let uid = text(original, "/metadata/uid");
    let hold = Hold::deletion(
        &objects,
        CONTROL_NAMESPACE,
        &Target {
            api_group: CLEANUP_GROUP,
            resource: CLEANUP_RESOURCE,
            namespace: WORKLOAD_NAMESPACE,
            name: CLEANUP_NAME,
        },
    );
    let installed = hold.activate().await?;
    let transition = next_transition(platform).await?;

    note("deploying the successor until its controller's delete is denied");
    let mut running = scenario.spawn(platform, &pair.successor.root).await?;
    let pending = wait::until(
        "the controller's denied delete to leave cleanup pending",
        Duration::from_secs(280),
        async || {
            if running.exited()?.is_some() {
                return Ok(Some(()));
            }
            Ok(
                (running.stderr().contains(PENDING) && removal_denied(&objects).await?)
                    .then_some(()),
            )
        },
    )
    .await;
    let (stop, output) = running.kill().await?;
    scenario.document("deploy-successor-held", &output);
    let registry = platform.registry().await?.value;
    let phase = registry
        .transitions
        .get(&transition)
        .map(|stored| stored.record.phase);
    let pinned = releasing(&registry.claims, &transition, uid);
    ensure(
        stop == Ending::Killed && phase == Some(Phase::Cleaning) && pinned,
        format!(
            "unexpected deletion hold result for {transition} ({stop:?}, phase {phase:?}, original UID pinned {pinned}). See aps-deploy-successor-held.stderr.log"
        ),
    )?;
    pending?;

    note("replacing the claimed Backup");
    let replacement_uid = replace_backup(&objects, pair, uid).await?;
    hold.release().await?;

    note("resuming the successor against the replacement");
    let registry_before = registry_metadata(&objects).await?;
    let replacement = backup(&objects, CLEANUP_NAME)
        .await?
        .ok_or_else(|| Error::Check("the replacement Backup disappeared".into()))?;
    let run = scenario
        .deploy(platform, &pair.successor.root, "deploy-successor-refused")
        .await?;
    aps::refused(&run, REPLACEMENT)?;
    let after = backup(&objects, CLEANUP_NAME)
        .await?
        .ok_or_else(|| Error::Check("cleanup deleted the replacement Backup".into()))?;
    let registry = platform.registry().await?;
    ensure(
        text(&after, "/metadata/uid") == replacement_uid
            && !deleting(&after)
            && after["metadata"]["finalizers"] == replacement["metadata"]["finalizers"]
            && after["spec"] == replacement["spec"],
        "cleanup changed the replacement Backup",
    )?;
    ensure(
        registry_metadata(&objects).await? == registry_before
            && registry.value.transition(&transition)?.record.phase == Phase::Cleaning
            && releasing(&registry.value.claims, &transition, uid),
        "the refusal changed the registry or released the original claim",
    )?;
    scenario.recorder.check(
        "replacement-uid-refused-with-original-claim-retained",
        &json!({
            "hold": installed,
            "transition": transition,
            "originalUid": uid,
            "replacementUid": replacement_uid,
            "refusal": REPLACEMENT,
            "registry": registry_before,
        }),
    );
    Ok(())
}

/// Whether the controller reports that the API server denied its delete.
async fn removal_denied(objects: &Objects) -> Result<bool> {
    let inventory = objects
        .get(
            "v1",
            "ConfigMap",
            Some(CONTROL_NAMESPACE),
            &format!("apsides-inventory-{DOMAIN}"),
        )
        .await?;
    Ok(inventory.is_some_and(|inventory| {
        text(&inventory, "/data/state.json").contains("\"reasonCode\":\"removal-unavailable\"")
    }))
}

/// Delete the claimed `Backup` while it still has `uid` and recreate it
/// with the predecessor's declaration and field manager; returns its new UID.
async fn replace_backup(objects: &Objects, pair: &CleanupPair, uid: &str) -> Result<String> {
    let current = backup(objects, CLEANUP_NAME)
        .await?
        .filter(|backup| text(backup, "/metadata/uid") == uid && !deleting(backup))
        .ok_or_else(|| Error::Check("the claimed Backup changed before replacement".into()))?;
    objects.delete(&current).await?;
    wait::until(
        "the original Backup to be deleted",
        Duration::from_secs(60),
        async || Ok(backup(objects, CLEANUP_NAME).await?.is_none().then_some(())),
    )
    .await?;
    let desired = pair
        .predecessor
        .plan
        .ir
        .resources
        .iter()
        .find(|resource| resource.kind == "Backup" && resource.name == CLEANUP_NAME)
        .map(|resource| resource.desired.clone())
        .ok_or_else(|| Error::Check("the predecessor declares no Backup".into()))?;
    let replacement = objects
        .apply(&desired, &format!("apsides-{DOMAIN}"))
        .await?;
    let replacement_uid = text(&replacement, "/metadata/uid").to_owned();
    ensure(
        !replacement_uid.is_empty() && replacement_uid != uid,
        "the replacement Backup has no new UID",
    )?;
    Ok(replacement_uid)
}

/// Whether exactly one claim pins the original Backup for this transition.
fn releasing(claims: &[ProtectedClaim], transition: &str, uid: &str) -> bool {
    let mut matching = claims.iter().filter(|claim| {
        claim.identity.name == CLEANUP_NAME
            && claim.identity.api_group == CLEANUP_GROUP
            && claim.identity.resource == CLEANUP_RESOURCE
            && claim.identity.namespace == WORKLOAD_NAMESPACE
    });
    matches!((matching.next(), matching.next()), (Some(claim), None)
        if claim.domain_id == DOMAIN
            && claim.transition_id == transition
            && claim.state == ClaimState::Releasing && claim.uid.as_deref() == Some(uid))
}

/// The unclaimed `Backup` is untouched, the successor's workload Role grants
/// nothing on `Backup`s, and its separate access to remove the claimed one is
/// bound only while that removal is `unfinished`.
async fn unrelated_preserved(
    scenario: &mut Scenario<'_>,
    platform: &Platform,
    control_uid: &str,
    unfinished: bool,
) -> Result {
    let objects = scenario.objects.clone();
    let unclaimed = backup(&objects, UNCLAIMED)
        .await?
        .ok_or_else(|| Error::Check("cleanup deleted the unclaimed Backup".into()))?;
    ensure(
        !deleting(&unclaimed)
            && text(&unclaimed, "/metadata/uid") == control_uid
            && unclaimed["spec"]["cluster"]["name"] == "cleanup-unconfigured-database",
        "cleanup affected the unclaimed Backup",
    )?;
    let registry = platform.registry().await?;
    let account = registry
        .value
        .transitions
        .values()
        .max_by_key(|stored| stored.allocation().sequence)
        .map(|stored| stored.allocation().service_account_name.clone())
        .ok_or_else(|| Error::Check("no successor transition".into()))?;
    let removals = format!("{account}-removals");
    let (removal_roles, roles): (Vec<_>, Vec<_>) = bound_roles(&objects, &account)
        .await?
        .into_iter()
        .partition(|role| text(role, "/metadata/name") == removals);
    ensure(
        removal_roles.len() == usize::from(unfinished),
        "the successor's access to remove the Backup does not match its transition",
    )?;
    ensure(
        !roles.is_empty() && !roles.iter().any(grants_backups),
        "the successor has no workload Role, or one granting Backup access",
    )?;
    let roles = roles
        .iter()
        .map(|role| text(role, "/metadata/name"))
        .collect::<Vec<_>>();
    scenario.recorder.check(
        "unclaimed-backup-preserved-and-no-backup-access",
        &json!({
            "unclaimedUid": unclaimed["metadata"]["uid"],
            "successorAccount": account,
            "successorWorkloadRoles": roles,
        }),
    );
    Ok(())
}

/// The workload Roles bound to `account`, by name.
async fn bound_roles(objects: &Objects, account: &str) -> Result<Vec<Value>> {
    let api = "rbac.authorization.k8s.io/v1";
    let roles = objects
        .list(api, "Role", Some(WORKLOAD_NAMESPACE), None)
        .await?;
    let mut found = Vec::new();
    for binding in objects
        .list(api, "RoleBinding", Some(WORKLOAD_NAMESPACE), None)
        .await?
    {
        let bound = binding["subjects"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|subject| {
                subject["kind"] == "ServiceAccount"
                    && subject["name"] == account
                    && subject["namespace"] == CONTROL_NAMESPACE
            });
        if !bound {
            continue;
        }
        let name = text(&binding, "/roleRef/name");
        let role = roles
            .iter()
            .find(|role| text(role, "/metadata/name") == name)
            .filter(|_| binding["roleRef"]["kind"] == "Role")
            .ok_or_else(|| Error::Check("a successor binding names no workload Role".into()))?;
        found.push(role.clone());
    }
    found.sort_by_key(|role| text(role, "/metadata/name").to_owned());
    Ok(found)
}

/// Whether `role` grants anything on `Backup`s.
fn grants_backups(role: &Value) -> bool {
    role["rules"].as_array().into_iter().flatten().any(|rule| {
        let group = rule["apiGroups"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|group| group == "*" || group == CLEANUP_GROUP);
        let resource = rule["resources"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|resource| {
                resource == "*"
                    || resource == CLEANUP_RESOURCE
                    || resource.starts_with("backups/")
                    || resource.starts_with("*/")
            });
        group && resource
    })
}

async fn backup(objects: &Objects, name: &str) -> Result<Option<Value>> {
    objects
        .get(
            "postgresql.cnpg.io/v1",
            "Backup",
            Some(WORKLOAD_NAMESPACE),
            name,
        )
        .await
}

mod tests;
