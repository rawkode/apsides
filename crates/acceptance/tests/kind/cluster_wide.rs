//! A running controller creates and later deletes objects outside any
//! namespace, in a second namespace, and of a type it defined itself.

use crate::support::committed_report;
use acceptance::{
    Error, Result, aps,
    bootstrap::{self, Platform},
    ensure,
    objects::{Objects, deleting, text},
    pair::{CONTROL_NAMESPACE, Candidate},
    scenario::{self, Scenario, note},
    wait,
};
use compiler_core::{DeletionPolicy, Resource};
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Duration};

/// Deploy `programs/cluster-wide`, then its reduced form. The first controller
/// must apply every object under its own field manager, with only the access
/// generated from the program. The second must delete exactly the objects its
/// program dropped, leave the others alone, and end with no access to delete.
#[tokio::test]
#[ignore = "creates a kind cluster; needs kind on podman or Docker and `cuenv task acceptancePrepare`"]
async fn cluster_wide_objects_are_applied_then_deleted_by_the_controller() -> Result {
    scenario::run("cluster-wide", async |scenario| {
        let full = Candidate::read(&scenario.inputs.cluster_wide_release)?;
        let reduced = Candidate::read(&scenario.inputs.cluster_wide_reduced_release)?;
        apply_then_delete(scenario, &full, &reduced).await
    })
    .await
}

async fn apply_then_delete(
    scenario: &mut Scenario<'_>,
    full: &Candidate,
    reduced: &Candidate,
) -> Result {
    let domain = full.plan.ir.domain.id.clone();
    let (kept, removed): (Vec<_>, Vec<_>) = full.plan.ir.resources.iter().partition(|resource| {
        reduced
            .plan
            .ir
            .resources
            .iter()
            .any(|other| other.kind == resource.kind && other.name == resource.name)
    });
    ensure(
        reduced.plan.ir.domain.id == domain
            && !kept.is_empty()
            && kept.len() == reduced.plan.ir.resources.len()
            && removed.iter().any(|resource| resource.namespace.is_empty())
            && removed
                .iter()
                .all(|resource| resource.lifecycle.deletion_policy == DeletionPolicy::Delete),
        "the cluster-wide pair is not a bounded removal",
    )?;
    let platform = prepare(scenario, full, reduced).await?;
    let objects = scenario.objects.clone();

    note("deploying every object");
    let run = scenario
        .deploy(&platform, &full.root, "deploy-full")
        .await?;
    let committed = aps::committed(&run, &full.release_digest, &full.manifest.ir_digest)?;
    let applied = applied(&objects, &full.plan.ir.resources, &domain).await?;
    scenario.recorder.check(
        "controller-applied-every-object",
        &json!({"report": committed_report(&committed), "uids": applied}),
    );

    note("approving the reduced program");
    let approved = scenario
        .aps_bootstrap(reduced, true, "bootstrap-reduced")
        .await?;
    ensure(
        approved["report"]["pausesRunningController"] == true
            && names(&approved, "update").contains(&format!("apsides-policy-{domain}")),
        "approving the reduced program did not report its policy change",
    )?;
    unchanged(scenario, reduced, "bootstrap-reduced-again").await?;

    note("deploying the reduced program");
    let run = scenario
        .deploy(&platform, &reduced.root, "deploy-reduced")
        .await?;
    let committed = aps::committed(&run, &reduced.release_digest, &reduced.manifest.ir_digest)?;
    for resource in &removed {
        // With the definition gone, the API server has no path for its object.
        let gone = match live(&objects, resource).await {
            Err(Error::Kube(kube::Error::Api(status))) if status.code == 404 => true,
            result => result?.is_none(),
        };
        ensure(
            gone,
            format!("{} {} outlived its removal", resource.kind, resource.name),
        )?;
    }
    for resource in &kept {
        let object = live(&objects, resource).await?.unwrap_or_default();
        ensure(
            !deleting(&object)
                && applied.get(&label(resource)).map(String::as_str)
                    == Some(text(&object, "/metadata/uid")),
            format!("{} {} was not kept", resource.kind, resource.name),
        )?;
    }
    let bindings = removal_bindings(&objects).await?;
    ensure(
        bindings.is_empty(),
        format!("access to delete outlived the upgrade: {bindings:?}"),
    )?;
    scenario.recorder.check(
        "controller-deleted-only-what-the-program-dropped",
        &json!({
            "report": committed_report(&committed),
            "removed": removed.iter().map(|resource| label(resource)).collect::<Vec<_>>(),
            "kept": kept.iter().map(|resource| label(resource)).collect::<Vec<_>>(),
        }),
    );
    Ok(())
}

/// Prepare the empty cluster with `aps bootstrap` alone.
async fn prepare(
    scenario: &mut Scenario<'_>,
    full: &Candidate,
    reduced: &Candidate,
) -> Result<Platform> {
    scenario.load_images(&[full, reduced]).await?;
    note("planning, then making, the platform's objects");
    let planned = scenario
        .aps_bootstrap(full, false, "bootstrap-plan")
        .await?;
    ensure(
        planned["status"] == "planned"
            && scenario
                .objects
                .get("v1", "Namespace", None, CONTROL_NAMESPACE)
                .await?
                .is_none(),
        "planning a bootstrap wrote to the cluster",
    )?;
    let applied = scenario.aps_bootstrap(full, true, "bootstrap-full").await?;
    ensure(
        names(&applied, "create") == names(&planned, "create")
            && names(&applied, "update").is_empty(),
        "the bootstrap differs from its plan",
    )?;
    unchanged(scenario, full, "bootstrap-full-again").await?;
    scenario.recorder.check("bootstrap", &applied);
    bootstrap::prepared_by_aps(&scenario.objects, &full.plan.ir.domain).await
}

async fn unchanged(scenario: &mut Scenario<'_>, candidate: &Candidate, label: &str) -> Result {
    let report = scenario.aps_bootstrap(candidate, true, label).await?;
    ensure(
        ["create", "update", "delete"]
            .iter()
            .all(|action| names(&report, action).is_empty()),
        format!("repeating a bootstrap changed the cluster: {report}"),
    )
}

/// The names of the objects a bootstrap reported `action` for.
fn names(report: &Value, action: &str) -> Vec<String> {
    report["report"]["changes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|change| change["action"] == action)
        .map(|change| text(change, "/name").to_owned())
        .collect()
}

fn label(resource: &Resource) -> String {
    format!("{}/{}/{}", resource.kind, resource.namespace, resource.name)
}

async fn live(objects: &Objects, resource: &Resource) -> Result<Option<Value>> {
    objects
        .get(
            &resource.api_version,
            &resource.kind,
            Some(resource.namespace.as_str()).filter(|namespace| !namespace.is_empty()),
            &resource.name,
        )
        .await
}

/// Each object's UID, once the controller has applied all of them.
async fn applied(
    objects: &Objects,
    resources: &[Resource],
    domain: &str,
) -> Result<BTreeMap<String, String>> {
    let manager = format!("apsides-{domain}");
    wait::until(
        "the controller to apply every object",
        Duration::from_secs(180),
        async || {
            let mut uids = BTreeMap::new();
            for resource in resources {
                let Some(object) = live(objects, resource).await? else {
                    return Ok(None);
                };
                let owned = object["metadata"]["managedFields"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|entry| {
                        entry["manager"] == manager.as_str() && entry["operation"] == "Apply"
                    });
                if !owned {
                    return Err(Error::Check(format!(
                        "{} {} was not applied by the controller",
                        resource.kind, resource.name
                    )));
                }
                uids.insert(label(resource), text(&object, "/metadata/uid").to_owned());
            }
            Ok(Some(uids))
        },
    )
    .await
}

/// Bindings, in any namespace or none, of a Role that lets a controller
/// delete.
async fn removal_bindings(objects: &Objects) -> Result<Vec<String>> {
    let api = "rbac.authorization.k8s.io/v1";
    let mut found = objects.list(api, "ClusterRoleBinding", None, None).await?;
    for namespace in objects.list("v1", "Namespace", None, None).await? {
        let namespace = text(&namespace, "/metadata/name");
        found.extend(
            objects
                .list(api, "RoleBinding", Some(namespace), None)
                .await?,
        );
    }
    Ok(found
        .iter()
        .filter(|binding| {
            text(binding, "/roleRef/name").ends_with("-removals")
                && binding["subjects"][0]["namespace"] == CONTROL_NAMESPACE
        })
        .map(|binding| text(binding, "/metadata/name").to_owned())
        .collect())
}
