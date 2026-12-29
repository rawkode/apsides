//! Cleaning up after a deployment: the objects the program no longer declares,
//! and the access of earlier builds of its controller.
//!
//! What to clean up is read off the cluster each time. An object that an audit
//! reported, or that an interrupted job left behind, is found again by the next
//! deployment.

use super::{
    controller::{COMPONENT, COMPONENT_LABEL, Controller},
    live::{self, Found, NotChecked, applied_by},
    rollout::{FIELD_MANAGER, require_current},
};
use crate::{Result, cli::Cleanup};
use compiler_core::{
    CompiledPlan, DELETION_POLICY_ANNOTATION, field_manager, kind_order, resolve_resource_api,
};
use kube::{
    Client,
    api::{DeleteParams, Preconditions},
};
use serde::Serialize;
use std::{
    cmp::Reverse,
    collections::{BTreeSet, HashSet},
    time::Duration,
};
use tokio::time::{Instant, sleep};

/// How long objects may take to disappear once their deletion is accepted.
const GONE_TIMEOUT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(500);
/// How often a deletion is tried when the object keeps changing.
const ATTEMPTS: usize = 3;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    mode: &'static str,
    /// Objects the program applied before and no longer declares.
    dropped: Vec<Item>,
    /// Access of earlier builds of the controller. It is not part of the
    /// program, so it is removed in either mode.
    earlier_builds: Vec<Item>,
    /// Types that may hold dropped objects this job could not see.
    not_checked: BTreeSet<NotChecked>,
}

impl Report {
    pub fn failed(&self) -> usize {
        self.dropped
            .iter()
            .chain(&self.earlier_builds)
            .filter(|item| item.outcome == Outcome::Failed)
            .count()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Outcome {
    WouldDelete,
    Deleted,
    Kept,
    Failed,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Item {
    api_version: String,
    kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    namespace: String,
    name: String,
    outcome: Outcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

impl Item {
    fn new(found: &Found, outcome: Outcome, reason: Option<String>) -> Self {
        Self {
            api_version: found.served.resource.api_version.clone(),
            kind: found.served.resource.kind.clone(),
            namespace: found.namespace().into(),
            name: found.name().into(),
            outcome,
            reason,
        }
    }
}

/// Refuse to delete everything a program ever applied because the program that
/// was built is empty.
pub fn check(plan: &CompiledPlan, mode: Cleanup) -> Result<()> {
    if mode == Cleanup::Enforce && plan.ir.resources.is_empty() {
        return Err(
            "the program declares no objects, so enforcing cleanup would delete all it applied \
             before; deploy it with --cleanup audit"
                .into(),
        );
    }
    Ok(())
}

pub async fn run(
    client: &Client,
    plan: &CompiledPlan,
    controller: &Controller,
    mode: Cleanup,
) -> Result<Report> {
    let (types, stale) = live::served_types(client).await?;
    let search = live::search(client, &plan.ir.domain, types, controller.namespaces()).await?;
    let (own, program): (Vec<_>, Vec<_>) = search.found.into_iter().partition(is_controller);
    let (to_delete, kept) = dropped(plan, program)?;

    let mut items: Vec<_> = kept
        .iter()
        .map(|(found, reason)| Item::new(found, Outcome::Kept, Some((*reason).into())))
        .collect();
    items.extend(match mode {
        Cleanup::Audit => to_delete
            .iter()
            .map(|found| Item::new(found, Outcome::WouldDelete, None))
            .collect(),
        Cleanup::Enforce => {
            let manager = field_manager(&plan.ir.domain.id);
            delete(client, controller, to_delete, &manager).await?
        }
    });
    let earlier: Vec<_> = own
        .into_iter()
        .filter(|found| found.applied_by(FIELD_MANAGER))
        .filter(|found| found.served.resource.kind != "Deployment")
        .filter(|found| found.name() != controller.name())
        .collect();
    let earlier_builds = delete(client, controller, earlier, FIELD_MANAGER).await?;
    let mut not_checked = search.not_checked;
    not_checked.extend(stale);
    Ok(Report {
        mode: match mode {
            Cleanup::Audit => "audit",
            Cleanup::Enforce => "enforce",
        },
        dropped: items,
        earlier_builds,
        not_checked,
    })
}

fn is_controller(found: &Found) -> bool {
    let labels = found.object.metadata.labels.as_ref();
    labels
        .and_then(|labels| labels.get(COMPONENT_LABEL))
        .is_some_and(|component| component == COMPONENT)
}

type Kept = Vec<(Found, &'static str)>;

/// Split what the program no longer declares into what to delete and what to
/// keep.
fn dropped(plan: &CompiledPlan, found: Vec<Found>) -> Result<(Vec<Found>, Kept)> {
    let mut declared = HashSet::new();
    for resource in &plan.ir.resources {
        let api = resolve_resource_api(resource)?;
        declared.insert((
            api.api_group,
            api.plural,
            resource.namespace.clone(),
            resource.name.clone(),
        ));
    }
    let is_declared = |found: &Found| {
        let resource = &found.served.resource;
        declared.contains(&(
            resource.group.clone(),
            resource.plural.clone(),
            found.namespace().to_owned(),
            found.name().to_owned(),
        ))
    };
    // The same object can be served by more than one API group.
    let declared_uids: HashSet<_> = found
        .iter()
        .filter(|found| is_declared(found))
        .map(|found| found.uid().to_owned())
        .collect();
    let manager = field_manager(&plan.ir.domain.id);
    let mut seen = HashSet::new();
    let mut needed = HashSet::new();
    let (mut to_delete, mut kept) = (Vec::new(), Vec::new());
    for found in found {
        if declared_uids.contains(found.uid()) {
            needed.extend(containers(&found));
        }
        let owned = found
            .object
            .metadata
            .owner_references
            .as_ref()
            .is_some_and(|owners| !owners.is_empty());
        if owned
            || !found.applied_by(&manager)
            || declared_uids.contains(found.uid())
            || !seen.insert(found.uid().to_owned())
        {
            continue;
        }
        match reason_to_keep(&found) {
            Some(reason) => {
                needed.extend(containers(&found));
                kept.push((found, reason));
            }
            None => to_delete.push(found),
        }
    }
    let (holding, to_delete) = to_delete.into_iter().partition(|found| {
        let resource = &found.served.resource;
        needed.contains(&(
            resource.group.clone(),
            resource.kind.clone(),
            found.name().to_owned(),
        ))
    });
    let holding: Vec<Found> = holding;
    let reason = "deleting it would also delete an object that stays";
    kept.extend(holding.into_iter().map(|found| (found, reason)));
    Ok((to_delete, kept))
}

/// The group, kind and name of what an object cannot outlive: its namespace
/// and, for a custom resource, its definition.
fn containers(found: &Found) -> [(String, String, String); 2] {
    let resource = &found.served.resource;
    [
        (
            String::new(),
            "Namespace".into(),
            found.namespace().to_owned(),
        ),
        (
            "apiextensions.k8s.io".into(),
            "CustomResourceDefinition".into(),
            format!("{}.{}", resource.plural, resource.group),
        ),
    ]
}

fn reason_to_keep(found: &Found) -> Option<&'static str> {
    let annotations = found.object.metadata.annotations.as_ref();
    let policy = annotations.and_then(|annotations| annotations.get(DELETION_POLICY_ANNOTATION));
    let resource = &found.served.resource;
    match policy.map(String::as_str) {
        Some("delete") => None,
        Some(_) => Some("its deletionPolicy is orphan"),
        None => matches!(
            (resource.group.as_str(), resource.kind.as_str()),
            ("", "Namespace" | "PersistentVolumeClaim")
                | ("apiextensions.k8s.io", "CustomResourceDefinition")
        )
        .then_some("deleting it also deletes data; set its deletionPolicy to delete to allow that"),
    }
}

/// Delete in the reverse of the order objects are applied in, waiting for each
/// step: a finalizer may need an object that an earlier step created, such as a
/// custom resource that needs its definition.
async fn delete(
    client: &Client,
    controller: &Controller,
    mut objects: Vec<Found>,
    manager: &str,
) -> Result<Vec<Item>> {
    let order = |found: &Found| Reverse(kind_order(&found.served.resource.kind));
    objects.sort_by_key(order);
    let mut items = Vec::new();
    let mut blocked = false;
    for step in objects.chunk_by(|left, right| order(left) == order(right)) {
        if blocked {
            items.extend(step.iter().map(|found| {
                let reason = "not tried, because an object it may still be needed for was not \
                              deleted";
                Item::new(found, Outcome::Failed, Some(reason.into()))
            }));
            continue;
        }
        let mut accepted = Vec::new();
        for found in step {
            match delete_one(client, controller, found, manager).await? {
                Ok(()) => accepted.push(found),
                Err(reason) => {
                    blocked = true;
                    items.push(Item::new(found, Outcome::Failed, Some(reason)));
                }
            }
        }
        let deadline = Instant::now() + GONE_TIMEOUT;
        for found in accepted {
            let (outcome, reason) = match wait_until_gone(client, found, deadline).await {
                Ok(()) => (Outcome::Deleted, None),
                Err(reason) => {
                    blocked = true;
                    (Outcome::Failed, Some(reason))
                }
            };
            items.push(Item::new(found, outcome, reason));
        }
    }
    Ok(items)
}

/// Delete the object as it was found, or say why not. An object that changed in
/// between is read again, because the change may have given it another owner.
async fn delete_one(
    client: &Client,
    controller: &Controller,
    found: &Found,
    manager: &str,
) -> Result<std::result::Result<(), String>> {
    let api = found.served.api(client, found.namespace());
    let mut resource_version = found.object.metadata.resource_version.clone();
    for _ in 0..ATTEMPTS {
        // A newer program may declare the object again.
        require_current(client, controller).await?;
        // Unless told otherwise, Kubernetes leaves the pods of a Job running.
        let parameters = DeleteParams::background().preconditions(Preconditions {
            uid: Some(found.uid().to_owned()),
            resource_version: resource_version.take(),
        });
        match api.delete(found.name(), &parameters).await {
            Ok(_) => return Ok(Ok(())),
            Err(kube::Error::Api(status)) if status.code == 404 => return Ok(Ok(())),
            Err(kube::Error::Api(status)) if status.code == 409 => {}
            Err(error) => return Ok(Err(error.to_string())),
        }
        let current = match api.get_metadata_opt(found.name()).await {
            Ok(Some(current)) if current.metadata.uid.as_deref() == Some(found.uid()) => current,
            Ok(_) => return Ok(Ok(())),
            Err(error) => return Ok(Err(error.to_string())),
        };
        if !applied_by(&current.metadata, manager) {
            return Ok(Err("something else took it over".into()));
        }
        resource_version = current.metadata.resource_version;
    }
    Ok(Err("it keeps changing".into()))
}

async fn wait_until_gone(
    client: &Client,
    found: &Found,
    deadline: Instant,
) -> std::result::Result<(), String> {
    let api = found.served.api(client, found.namespace());
    loop {
        let finalizers = match api.get_metadata_opt(found.name()).await {
            Ok(Some(object)) if object.metadata.uid.as_deref() == Some(found.uid()) => {
                object.metadata.finalizers.unwrap_or_default()
            }
            Ok(_) => return Ok(()),
            Err(error) => return Err(format!("deleted, but not confirmed: {error}")),
        };
        if Instant::now() >= deadline {
            return Err(if finalizers.is_empty() {
                "still being deleted".into()
            } else {
                format!("still being deleted, waiting for {}", finalizers.join(", "))
            });
        }
        sleep(POLL).await;
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::commands::deploy::live::ServedType;
    use compiler_core::{ApiResourceScope, parse_and_validate};
    use http::{Request, Response};
    use http_body_util::BodyExt as _;
    use kube::api::{ApiResource, GroupVersionKind};
    use kube::client::Body;
    use serde_json::{Value, json};
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
    };
    use tower::service_fn;

    pub fn plan() -> Result<CompiledPlan> {
        let object = |id: &str, api_version: &str, kind: &str, namespace: Option<&str>| {
            let mut metadata = json!({"name": id});
            let mut resource = json!({
                "id": id, "apiVersion": api_version, "kind": kind, "name": id,
                "lifecycle": {},
                "source": {"file": "program.ts", "line": 1, "column": 1},
            });
            if let Some(namespace) = namespace {
                metadata["namespace"] = json!(namespace);
                resource["namespace"] = json!(namespace);
            } else {
                resource["apiResource"] = json!({
                    "plural": format!("{}s", kind.to_lowercase()), "scope": "Cluster",
                    "schemaSha256": format!("sha256:{}", "0".repeat(64)),
                });
            }
            resource["desired"] =
                json!({"apiVersion": api_version, "kind": kind, "metadata": metadata});
            resource
        };
        Ok(parse_and_validate(
            &json!({
                "schemaVersion": "apsides.dev/ir/v2",
                "domain": {
                    "id": "example", "namespace": "workload", "controlNamespace": "control",
                    "clusterBinding": "cluster-a", "policyRef": "platform/example",
                    "enforcement": "api-bound", "minKubernetesVersion": "1.34",
                    "budgets": {"maxResources": 8, "maxInputs": 8, "maxReactions": 8,
                        "maxObjectBytes": 262_144, "maxQueueDepth": 8, "maxConcurrentRequests": 2},
                },
                "resources": [
                    object("config", "v1", "ConfigMap", Some("workload")),
                    object("shared", "v1", "Namespace", None),
                ],
                "inputs": [], "reactions": [], "handlers": [], "outputs": [],
                "provenance": {"compiler": "apsides/0.1",
                    "inputs": [{"path": "program.ts", "sha256": "0".repeat(64)}]},
            })
            .to_string(),
        )?)
    }

    fn found(api_version: &str, kind: &str, plural: &str, metadata: &Value) -> Result<Found> {
        let (group, version) = api_version.split_once('/').unwrap_or(("", api_version));
        let mut object = json!({"metadata": {
            "uid": format!("{plural}-{}", metadata["name"]),
            "managedFields": [{"manager": "apsides-example", "operation": "Apply"}],
        }});
        for (key, value) in metadata.as_object().into_iter().flatten() {
            object["metadata"][key] = value.clone();
        }
        Ok(Found {
            served: ServedType {
                resource: ApiResource::from_gvk_with_plural(
                    &GroupVersionKind::gvk(group, version, kind),
                    plural,
                ),
                scope: ApiResourceScope::Namespaced,
            },
            object: serde_json::from_value(object)?,
        })
    }

    fn config(metadata: Value) -> Result<Found> {
        let mut metadata = metadata;
        metadata["namespace"] = json!("workload");
        found("v1", "ConfigMap", "configmaps", &metadata)
    }

    fn names(objects: &[Found]) -> Vec<&str> {
        objects.iter().map(Found::name).collect()
    }

    #[test]
    fn only_what_the_program_applied_and_no_longer_declares_is_dropped() -> Result<()> {
        let mut elsewhere = config(json!({"name": "config", "uid": "elsewhere"}))?;
        elsewhere.object.metadata.namespace = Some("other".into());
        let objects = vec![
            config(json!({"name": "config"}))?,
            config(json!({"name": "old"}))?,
            // Someone copied the object together with its labels.
            config(json!({"name": "copy", "managedFields":
                [{"manager": "kubectl", "operation": "Apply"}]}))?,
            // Only the program's status was written under this name.
            config(
                json!({"name": "status", "managedFields": [{"manager": "apsides-example",
                "operation": "Apply", "subresource": "status"}]}),
            )?,
            config(
                json!({"name": "child", "ownerReferences": [{"apiVersion": "v1",
                "kind": "Service", "name": "parent", "uid": "parent"}]}),
            )?,
            elsewhere,
        ];
        let (to_delete, kept) = dropped(&plan()?, objects)?;
        assert_eq!(names(&to_delete), ["old", "config"]);
        assert!(kept.is_empty());
        Ok(())
    }

    #[test]
    fn an_object_served_by_two_groups_counts_once() -> Result<()> {
        let events = |api_version: &str, uid: &str| {
            let metadata = json!({"name": uid, "namespace": "workload", "uid": uid});
            found(api_version, "Event", "events", &metadata)
        };
        let twice = vec![events("v1", "same")?, events("events.k8s.io/v1", "same")?];
        assert_eq!(dropped(&plan()?, twice)?.0.len(), 1);
        let mut other_group = config(json!({"name": "config"}))?;
        other_group.served.resource.group = "legacy.example".into();
        let declared = vec![other_group, config(json!({"name": "config"}))?];
        assert!(dropped(&plan()?, declared)?.0.is_empty());
        Ok(())
    }

    #[test]
    fn data_and_orphaned_objects_are_kept() -> Result<()> {
        let policy = |value: &str| json!({ DELETION_POLICY_ANNOTATION: value });
        let claim = |metadata| {
            found(
                "v1",
                "PersistentVolumeClaim",
                "persistentvolumeclaims",
                &metadata,
            )
        };
        let objects = vec![
            config(json!({"name": "orphan", "annotations": policy("orphan")}))?,
            config(json!({"name": "delete", "annotations": policy("delete")}))?,
            claim(json!({"name": "data", "namespace": "workload"}))?,
            claim(json!({"name": "cache", "namespace": "workload",
                "annotations": policy("delete")}))?,
            found("v1", "Namespace", "namespaces", &json!({"name": "team"}))?,
            found(
                "apiextensions.k8s.io/v1",
                "CustomResourceDefinition",
                "customresourcedefinitions",
                &json!({"name": "widgets.example.dev"}),
            )?,
        ];
        let (to_delete, kept) = dropped(&plan()?, objects)?;
        assert_eq!(names(&to_delete), ["delete", "cache"]);
        let kept: Vec<_> = kept.iter().map(|(found, _)| found.name()).collect();
        assert_eq!(kept, ["orphan", "data", "team", "widgets.example.dev"]);
        Ok(())
    }

    #[test]
    fn a_custom_resource_is_deleted_unless_it_is_protected() -> Result<()> {
        let policy = |value: &str| json!({ DELETION_POLICY_ANNOTATION: value });
        let database = |metadata| found("postgresql.cnpg.io/v1", "Cluster", "clusters", &metadata);
        let objects = vec![
            database(json!({"name": "scratch", "namespace": "workload"}))?,
            database(json!({"name": "orders", "namespace": "workload",
                "annotations": policy("orphan")}))?,
        ];
        let (to_delete, kept) = dropped(&plan()?, objects)?;
        assert_eq!(names(&to_delete), ["scratch"]);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].0.name(), "orders");
        Ok(())
    }

    #[test]
    fn what_holds_an_object_that_stays_is_kept() -> Result<()> {
        let delete = json!({ DELETION_POLICY_ANNOTATION: "delete" });
        let namespace = |name: &str| {
            let metadata = json!({"name": name, "annotations": delete});
            found("v1", "Namespace", "namespaces", &metadata)
        };
        let definition = |name: &str| {
            found(
                "apiextensions.k8s.io/v1",
                "CustomResourceDefinition",
                "customresourcedefinitions",
                &json!({"name": name, "annotations": delete}),
            )
        };
        let objects = vec![
            namespace("data")?,
            namespace("workload")?,
            namespace("empty")?,
            definition("clusters.postgresql.cnpg.io")?,
            definition("clusters.example.dev")?,
            found(
                "postgresql.cnpg.io/v1",
                "Cluster",
                "clusters",
                &json!({"name": "orders", "namespace": "data",
                    "annotations": {DELETION_POLICY_ANNOTATION: "orphan"}}),
            )?,
            // The program still declares this one.
            config(json!({"name": "config"}))?,
        ];
        let (to_delete, kept) = dropped(&plan()?, objects)?;
        assert_eq!(names(&to_delete), ["empty", "clusters.example.dev"]);
        let kept: Vec<_> = kept.iter().map(|(found, _)| found.name()).collect();
        assert_eq!(
            kept,
            ["orders", "data", "workload", "clusters.postgresql.cnpg.io"]
        );
        Ok(())
    }

    type Answers = Arc<Mutex<VecDeque<(u16, Value)>>>;
    type Requests = Arc<Mutex<Vec<(String, Value)>>>;

    /// A cluster that gives these answers, in order, and what it was asked.
    fn cluster(answers: Vec<(u16, Value)>) -> (Client, Requests) {
        let answers: Answers = Arc::new(Mutex::new(answers.into()));
        let requests = Requests::default();
        let log = requests.clone();
        let service = service_fn(move |request: Request<Body>| {
            let (answers, log) = (answers.clone(), log.clone());
            async move {
                let (parts, body) = request.into_parts();
                let body = body.collect().await?.to_bytes();
                let body = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let asked = format!("{} {}", parts.method, parts.uri.path());
                log.lock().map_err(|_| "poisoned")?.push((asked, body));
                let next = answers.lock().map_err(|_| "poisoned")?.pop_front();
                let (status, answer) = next.ok_or("an unexpected request")?;
                let response = Response::builder().status(status);
                Ok::<_, tower::BoxError>(response.body(Body::from(serde_json::to_vec(&answer)?))?)
            }
        });
        (Client::new(service, "default"), requests)
    }

    fn status(code: u16) -> (u16, Value) {
        let status = json!({"apiVersion": "v1", "kind": "Status", "status": "Failure",
            "message": "", "code": code,
            "reason": if code == 404 { "NotFound" } else { "Conflict" }});
        (code, status)
    }

    fn deployed(build: &str) -> (u16, Value) {
        let deployment = json!({"apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": "apsides-example",
                "annotations": {super::super::controller::BUILD_ANNOTATION: build}}});
        (200, deployment)
    }

    fn metadata(name: &str, version: &str, manager: &str) -> (u16, Value) {
        let object = json!({"apiVersion": "meta.k8s.io/v1", "kind": "PartialObjectMetadata",
            "metadata": {"name": name, "namespace": "workload",
                "uid": format!("configmaps-{}", json!(name)), "resourceVersion": version,
                "managedFields": [{"manager": manager, "operation": "Apply"}]}});
        (200, object)
    }

    const MANAGER: &str = "apsides-example";

    fn deletions(requests: &Requests) -> Result<Vec<Value>> {
        let requests = requests.lock().map_err(|_| "poisoned")?;
        let deletions = requests
            .iter()
            .filter(|(asked, _)| asked.starts_with("DELETE"));
        Ok(deletions.map(|(_, body)| body.clone()).collect())
    }

    #[tokio::test]
    async fn an_object_is_deleted_as_it_was_found() -> Result<()> {
        let controller = Controller::new(&plan()?, "image@sha256:1", &[]);
        let (client, requests) = cluster(vec![
            deployed(controller.name()),
            status(409),
            metadata("old", "8", MANAGER),
            deployed(controller.name()),
            metadata("old", "8", MANAGER),
            status(404),
        ]);
        let old = config(json!({"name": "old", "resourceVersion": "7"}))?;
        let uid = old.uid().to_owned();
        let items = delete(&client, &controller, vec![old], MANAGER).await?;
        assert_eq!(items[0].outcome, Outcome::Deleted);
        let deletions = deletions(&requests)?;
        let versions: Vec<_> = deletions
            .iter()
            .map(|body| body["preconditions"].clone())
            .collect();
        assert_eq!(
            versions,
            [
                json!({"uid": uid, "resourceVersion": "7"}),
                json!({"uid": uid, "resourceVersion": "8"}),
            ]
        );
        assert!(
            deletions
                .iter()
                .all(|body| body["propagationPolicy"] == "Background")
        );
        Ok(())
    }

    #[tokio::test]
    async fn an_object_someone_took_over_is_left_and_stops_later_steps() -> Result<()> {
        let controller = Controller::new(&plan()?, "image@sha256:1", &[]);
        let (client, requests) = cluster(vec![
            deployed(controller.name()),
            status(409),
            metadata("old", "8", "someone-else"),
        ]);
        let account = json!({"name": "account", "namespace": "workload"});
        let objects = vec![
            found("v1", "ServiceAccount", "serviceaccounts", &account)?,
            config(json!({"name": "old", "resourceVersion": "7"}))?,
        ];
        let items = delete(&client, &controller, objects, MANAGER).await?;
        assert!(items.iter().all(|item| item.outcome == Outcome::Failed));
        assert_eq!(items[0].name, "old");
        assert_eq!(items[1].name, "account");
        assert_eq!(deletions(&requests)?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn a_job_that_was_overtaken_deletes_nothing() -> Result<()> {
        let controller = Controller::new(&plan()?, "image@sha256:1", &[]);
        let (client, requests) = cluster(vec![deployed("a-newer-build")]);
        let old = config(json!({"name": "old"}))?;
        assert!(
            delete(&client, &controller, vec![old], MANAGER)
                .await
                .is_err()
        );
        assert!(deletions(&requests)?.is_empty());
        Ok(())
    }

    #[test]
    fn an_empty_program_deletes_nothing() -> Result<()> {
        let mut plan = plan()?;
        check(&plan, Cleanup::Enforce)?;
        plan.ir.resources.clear();
        assert!(check(&plan, Cleanup::Enforce).is_err());
        check(&plan, Cleanup::Audit)
    }
}
