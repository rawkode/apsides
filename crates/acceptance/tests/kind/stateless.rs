//! `aps deploy` with a controller that carries its own graph: what it leaves on
//! the cluster, and what each cleanup mode does.

use crate::cluster_wide::{applied, label, live};
use acceptance::{
    Error, Result,
    aps::Run,
    ensure, node,
    objects::{Objects, text},
    pair::{CONTROL_NAMESPACE, Candidate},
    scenario::{self, Scenario, note},
    wait,
};
use compiler_core::{DELETION_POLICY_ANNOTATION, Resource};
use serde_json::{Value, json};
use std::{collections::BTreeSet, time::Duration};

const SECOND: &str = "apsides-acceptance-second";
const DROPPED_NAMESPACE: &str = "apsides-acceptance-dropped";
const JOB: &str = "dropped";
const GADGET_API: &str = "acceptance.apsides.dev/v1";
const GADGETS: &str = "gadgets.acceptance.apsides.dev";
/// Runs until it is told to stop. The kind node image holds it.
const PAUSE_IMAGE: &str = "registry.k8s.io/pause:3.10";

/// Deploy `programs/cluster-wide`, then its reduced form with each cleanup
/// mode, then the first one again.
#[tokio::test]
#[ignore = "creates a kind cluster; needs kind on podman or Docker and `cuenv task acceptancePrepare`"]
async fn dropped_objects_are_reported_by_audit_and_deleted_by_enforce() -> Result {
    scenario::run("stateless", async |scenario| {
        let full = Candidate::read(&scenario.inputs.cluster_wide_release)?;
        let reduced = Candidate::read(&scenario.inputs.cluster_wide_reduced_release)?;
        audit_then_enforce(scenario, &full, &reduced).await
    })
    .await
}

async fn audit_then_enforce(
    scenario: &mut Scenario<'_>,
    full: &Candidate,
    reduced: &Candidate,
) -> Result {
    let objects = scenario.objects.clone();
    let domain = &full.plan.ir.domain.id;
    for name in [CONTROL_NAMESPACE, SECOND] {
        let namespace =
            json!({"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": name}});
        objects.create(&namespace).await?;
    }
    for candidate in [full, reduced] {
        node::import_release(&scenario.node, candidate, &scenario.platform).await?;
    }

    note("deploying every object");
    let report = deploy(scenario, full, "audit", "deploy-full").await?;
    ensure(
        outcomes(&report, "dropped").is_empty(),
        "a first deployment found dropped objects",
    )?;
    let before = applied(&objects, &full.plan.ir.resources, domain).await?;
    let stored = stored(&objects).await?;
    ensure(
        stored.is_empty(),
        format!("the deployment stored something on the cluster: {stored:?}"),
    )?;
    add_other_objects(&objects, domain).await?;

    let (kept, removed): (Vec<_>, Vec<_>) = full.plan.ir.resources.iter().partition(|resource| {
        let mut remaining = reduced.plan.ir.resources.iter();
        remaining.any(|other| other.kind == resource.kind && other.name == resource.name)
    });
    let dropped = |outcome: &str| {
        let labels = removed.iter().map(|resource| label(resource));
        labels
            .chain([
                format!("Job/{SECOND}/{JOB}"),
                format!("Gadget/{SECOND}/scratch"),
                format!("Namespace//{DROPPED_NAMESPACE}"),
                format!("PersistentVolumeClaim/{DROPPED_NAMESPACE}/data"),
            ])
            .map(|label| (label, outcome.to_owned()))
            .chain([
                (format!("Gadget/{SECOND}/protected"), "kept".to_owned()),
                (
                    format!("CustomResourceDefinition//{GADGETS}"),
                    "kept".to_owned(),
                ),
            ])
            .collect::<BTreeSet<_>>()
    };

    note("auditing the reduced program");
    let audit = deploy(scenario, reduced, "audit", "deploy-reduced-audit").await?;
    ensure(
        outcomes(&audit, "dropped") == dropped("would-delete"),
        format!("audit reported {}", audit["cleanup"]),
    )?;
    ensure(
        !outcomes(&audit, "earlierBuilds").is_empty(),
        "the first controller kept its access",
    )?;
    ensure(
        applied(&objects, &full.plan.ir.resources, domain).await? == before,
        "audit changed an object",
    )?;

    note("enforcing the reduced program");
    let enforce = deploy(scenario, reduced, "enforce", "deploy-reduced-enforce").await?;
    ensure(
        outcomes(&enforce, "dropped") == dropped("deleted"),
        format!("enforce reported {}", enforce["cleanup"]),
    )?;
    for resource in &removed {
        ensure(
            absent(&objects, resource).await?,
            format!("{} outlived its removal", label(resource)),
        )?;
    }
    wait::until(
        "the pod of the deleted Job to stop",
        Duration::from_secs(60),
        async || Ok(job_pods(&objects).await?.is_empty().then_some(())),
    )
    .await?;
    let after = applied(&objects, &reduced.plan.ir.resources, domain).await?;
    ensure(
        after
            .iter()
            .all(|(label, uid)| before.get(label) == Some(uid)),
        "an object the program still declares was replaced",
    )?;
    require_untouched(&objects).await?;

    note("going back to the first program");
    deploy(scenario, full, "enforce", "deploy-full-again").await?;
    let restored = applied(&objects, &full.plan.ir.resources, domain).await?;
    scenario.recorder.check(
        "stateless-cleanup",
        &json!({
            "audit": audit["cleanup"], "enforce": enforce["cleanup"],
            "kept": kept.iter().map(|resource| label(resource)).collect::<Vec<_>>(),
            "restored": restored.len(),
        }),
    );
    Ok(())
}

/// Add what the two programs do not cover: a copy of the program's labels, and
/// objects of an earlier release.
async fn add_other_objects(objects: &Objects, domain: &str) -> Result {
    // The same labels on an object the program never applied.
    let removed_map = objects
        .require("v1", "ConfigMap", Some(SECOND), "removed")
        .await?;
    let copy = json!({"apiVersion": "v1", "kind": "ConfigMap", "metadata": {
        "name": "copied", "namespace": SECOND, "labels": removed_map["metadata"]["labels"]}});
    objects.apply(&copy, "someone-else").await?;
    let job = json!({"apiVersion": "batch/v1", "kind": "Job", "metadata": {
            "name": JOB, "namespace": SECOND, "labels": removed_map["metadata"]["labels"]},
        "spec": {"template": {"spec": {"restartPolicy": "Never",
            "containers": [{"name": "wait", "image": PAUSE_IMAGE}]}}}});
    run_job(objects, &job, domain).await?;
    let labels = &removed_map["metadata"]["labels"];
    let namespace = json!({"apiVersion": "v1", "kind": "Namespace",
        "metadata": {"name": DROPPED_NAMESPACE, "labels": labels}});
    let claim = json!({"apiVersion": "v1", "kind": "PersistentVolumeClaim",
        "metadata": {"name": "data", "namespace": DROPPED_NAMESPACE, "labels": labels},
        "spec": {"accessModes": ["ReadWriteOnce"],
            "resources": {"requests": {"storage": "1Mi"}}}});
    for object in [&namespace, &claim] {
        objects
            .apply(object, &compiler_core::field_manager(domain))
            .await?;
    }
    apply_gadgets(objects, labels, domain).await
}

/// Require the copy and the protected object, neither of them being deleted.
async fn require_untouched(objects: &Objects) -> Result {
    objects
        .require("v1", "ConfigMap", Some(SECOND), "copied")
        .await?;
    let protected = objects
        .require(GADGET_API, "Gadget", Some(SECOND), "protected")
        .await?;
    ensure(
        protected["metadata"]["deletionTimestamp"].is_null(),
        "a protected custom resource is being deleted",
    )
}

/// Apply a definition and two objects of it as an earlier release would have:
/// one protected and one not. Deleting the definition would take the protected
/// object with it.
async fn apply_gadgets(objects: &Objects, labels: &Value, domain: &str) -> Result {
    let manager = compiler_core::field_manager(domain);
    let definition = json!({
        "apiVersion": "apiextensions.k8s.io/v1", "kind": "CustomResourceDefinition",
        "metadata": {"name": GADGETS, "labels": labels},
        "spec": {
            "group": "acceptance.apsides.dev", "scope": "Namespaced",
            "names": {"kind": "Gadget", "listKind": "GadgetList",
                "plural": "gadgets", "singular": "gadget"},
            "versions": [{"name": "v1", "served": true, "storage": true,
                "schema": {"openAPIV3Schema": {"type": "object"}}}],
        },
    });
    objects.apply(&definition, &manager).await?;
    wait::until(
        "the Gadget type",
        Duration::from_secs(30),
        async || match objects.list(GADGET_API, "Gadget", Some(SECOND), None).await {
            Ok(_) => Ok(Some(())),
            Err(Error::Kube(kube::Error::Api(status))) if status.code == 404 => Ok(None),
            Err(error) => Err(error),
        },
    )
    .await?;
    let gadget = |name: &str| {
        json!({"apiVersion": GADGET_API, "kind": "Gadget",
            "metadata": {"name": name, "namespace": SECOND, "labels": labels}})
    };
    let mut protected = gadget("protected");
    protected["metadata"]["annotations"] = json!({ DELETION_POLICY_ANNOTATION: "orphan" });
    objects.apply(&protected, &manager).await?;
    objects.apply(&gadget("scratch"), &manager).await?;
    Ok(())
}

/// Apply a Job as the program's controller would have for an earlier release,
/// and wait until its pod runs.
async fn run_job(objects: &Objects, job: &Value, domain: &str) -> Result {
    objects
        .apply(job, &compiler_core::field_manager(domain))
        .await?;
    wait::until(
        "the Job's pod to run",
        Duration::from_secs(60),
        async || {
            let pods = job_pods(objects).await?;
            let running = pods
                .iter()
                .any(|pod| text(pod, "/status/phase") == "Running");
            Ok(running.then_some(()))
        },
    )
    .await
}

async fn job_pods(objects: &Objects) -> Result<Vec<Value>> {
    let selector = format!("batch.kubernetes.io/job-name={JOB}");
    objects
        .list("v1", "Pod", Some(SECOND), Some(&selector))
        .await
}

async fn deploy(
    scenario: &mut Scenario<'_>,
    candidate: &Candidate,
    cleanup: &str,
    label: &str,
) -> Result<Value> {
    let Run {
        success,
        stdout,
        stderr,
    } = scenario
        .deploy_stateless(&candidate.root, cleanup, label)
        .await?;
    ensure(success, format!("{label} failed: {stderr}"))?;
    let report: Value = serde_json::from_str(&stdout)?;
    ensure(
        report["releaseDigest"] == candidate.release_digest.as_str()
            && report["signature"] == "verified",
        format!("{label} reported another release"),
    )?;
    Ok(report)
}

/// What the report says happened to each object.
fn outcomes(report: &Value, list: &str) -> BTreeSet<(String, String)> {
    let items = report["cleanup"][list].as_array();
    items
        .into_iter()
        .flatten()
        .map(|item| {
            let (kind, namespace) = (text(item, "/kind"), text(item, "/namespace"));
            let object = format!("{kind}/{namespace}/{}", text(item, "/name"));
            (object, text(item, "/outcome").to_owned())
        })
        .collect()
}

/// The control namespace's data, other than the CA bundle Kubernetes puts in
/// every namespace.
async fn stored(objects: &Objects) -> Result<Vec<String>> {
    let mut found = Vec::new();
    for kind in ["ConfigMap", "Secret"] {
        let listed = objects
            .list("v1", kind, Some(CONTROL_NAMESPACE), None)
            .await?;
        found.extend(
            listed
                .iter()
                .map(|object| format!("{kind}/{}", text(object, "/metadata/name")))
                .filter(|object| object != "ConfigMap/kube-root-ca.crt"),
        );
    }
    Ok(found)
}

async fn absent(objects: &Objects, resource: &Resource) -> Result<bool> {
    match live(objects, resource).await {
        // With the definition gone, the API server has no path for its object.
        Err(Error::Kube(kube::Error::Api(status))) if status.code == 404 => Ok(true),
        result => Ok(result?.is_none()),
    }
}
