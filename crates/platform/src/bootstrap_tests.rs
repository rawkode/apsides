//! A small object API stands in for Kubernetes: names, UIDs and
//! compare-and-set writes, but no authorization.
use super::*;
use crate::tests::{TestResult, plan};
use compiler_core::DeletionPolicy;
use deploy::ResourceIdentity;
use http::{Method, Request, Response, StatusCode};
use http_body_util::BodyExt as _;
use kube::{Client, client::Body};
use std::sync::{Arc, Mutex};
use tower::service_fn;

const NODE: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ROLES: &str = "/apis/rbac.authorization.k8s.io/v1";

#[derive(Default)]
struct Cluster {
    objects: BTreeMap<String, Value>,
    version: u32,
    writes: Vec<String>,
}

impl Cluster {
    fn answer(
        &mut self,
        method: &Method,
        path: &str,
        query: &str,
        body: &[u8],
    ) -> TestResult<(StatusCode, Value)> {
        if path.ends_with("/token") {
            let token = json!({
                "apiVersion": "authentication.k8s.io/v1", "kind": "TokenRequest", "metadata": {},
                "spec": {"audiences": ["https://api.example"]},
                "status": {"token": "unused", "expirationTimestamp": "2030-01-01T00:00:00Z"},
            });
            return Ok((StatusCode::CREATED, token));
        }
        if let Some(name) = query.split("metadata.name%3D").nth(1) {
            let name = name.split('&').next().unwrap_or_default();
            let plural = path.rsplit('/').next().unwrap_or_default();
            let items = self
                .objects
                .iter()
                .filter(|(path, _)| path.ends_with(&format!("/{plural}/{name}")))
                .map(|(_, object)| object.clone())
                .collect::<Vec<_>>();
            let list = json!({"apiVersion": "v1", "kind": "List", "metadata": {}, "items": items});
            return Ok((StatusCode::OK, list));
        }
        if *method == Method::GET {
            return Ok(self.objects.get(path).map_or_else(
                || refusal(StatusCode::NOT_FOUND, "NotFound"),
                |object| (StatusCode::OK, object.clone()),
            ));
        }
        self.writes.push(format!("{method} {path}"));
        if *method == Method::DELETE {
            let gone = self.objects.remove(path).ok_or("deleted nothing")?;
            return Ok((StatusCode::OK, gone));
        }
        let mut object: Value = serde_json::from_slice(body)?;
        self.version = self.version.checked_add(1).ok_or("version overflow")?;
        let path = if *method == Method::POST {
            let name = object["metadata"]["name"]
                .as_str()
                .ok_or("unnamed object")?;
            let path = format!("{path}/{name}");
            if self.objects.contains_key(&path) {
                return Ok(refusal(StatusCode::CONFLICT, "AlreadyExists"));
            }
            object["metadata"]["uid"] =
                json!(format!("00000000-0000-4000-8000-{:012}", self.version));
            path
        } else {
            let live = self.objects.get(path).ok_or("replaced nothing")?;
            if live["metadata"]["resourceVersion"] != object["metadata"]["resourceVersion"] {
                return Ok(refusal(StatusCode::CONFLICT, "Conflict"));
            }
            path.to_owned()
        };
        object["metadata"]["resourceVersion"] = json!(self.version.to_string());
        self.objects.insert(path, object.clone());
        Ok((StatusCode::OK, object))
    }
}

fn refusal(code: StatusCode, reason: &str) -> (StatusCode, Value) {
    let status = json!({
        "apiVersion": "v1", "kind": "Status", "status": "Failure",
        "message": "", "reason": reason, "code": code.as_u16(),
    });
    (code, status)
}

fn platform() -> TestResult<(PlatformClient, Arc<Mutex<Cluster>>)> {
    let cluster = Arc::new(Mutex::new(Cluster::default()));
    let shared = cluster.clone();
    let service = service_fn(move |request: Request<Body>| {
        let shared = shared.clone();
        async move {
            let (parts, body) = request.into_parts();
            let bytes = body.collect().await?.to_bytes();
            let (code, answer) = shared.lock().map_err(|_| "cluster lock")?.answer(
                &parts.method,
                parts.uri.path(),
                parts.uri.query().unwrap_or_default(),
                &bytes,
            )?;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(
                Response::builder()
                    .status(code)
                    .body(Body::from(serde_json::to_vec(&answer)?))?,
            )
        }
    });
    let client = Client::new(service, "control");
    let platform = PlatformClient::new(client, "control", "workload", "cluster-a")?;
    let records = Arc::new(platform.cluster_records());
    let platform = platform
        .with_claim_store(records.clone())
        .with_audit_store(records.clone())
        .with_review_store(records);
    Ok((platform, cluster))
}

macro_rules! cluster {
    ($cluster:expr) => {
        $cluster.lock().map_err(|_| "cluster lock")?
    };
}

fn ci() -> DeploymentSubject {
    DeploymentSubject::User("ci:main".into())
}

fn request<'a>(
    plan: &'a CompiledPlan,
    trust: &'a Value,
    subject: &'a DeploymentSubject,
) -> Bootstrap<'a> {
    Bootstrap {
        plan,
        trust_policy: trust,
        subject,
        node_image_digest: NODE,
        environment_digest: NODE,
        certificate_days: 365,
        image_pull_secrets: None,
    }
}

fn changed(report: &BootstrapReport) -> Vec<(BootstrapAction, &str)> {
    report
        .changes
        .iter()
        .filter(|change| change.action != BootstrapAction::Unchanged)
        .map(|change| (change.action, change.name.as_str()))
        .collect()
}

fn config(name: &str) -> ResourceIdentity {
    ResourceIdentity {
        api_group: String::new(),
        resource: "configmaps".into(),
        namespace: "workload".into(),
        name: name.into(),
    }
}

#[tokio::test]
async fn a_plan_writes_nothing_and_a_repeat_changes_nothing() -> TestResult {
    let (platform, cluster) = platform()?;
    let (plan, trust, subject) = (plan()?, json!({"trust": 1}), ci());
    let request = request(&plan, &trust, &subject);
    let planned = platform.bootstrap(&request, false).await?;
    assert!(cluster!(cluster).writes.is_empty());
    let applied = platform.bootstrap(&request, true).await?;
    assert_eq!(changed(&planned), changed(&applied));
    assert!(!applied.pauses_running_controller);
    // The registry it leaves is one a deployment can load.
    let registry = platform.load_registry().await?;
    assert!(registry.value.histories.contains_key("example"));
    let writes = cluster!(cluster).writes.len();
    let repeated = platform.bootstrap(&request, true).await?;
    assert_eq!(changed(&repeated), []);
    assert_eq!(cluster!(cluster).writes.len(), writes);
    Ok(())
}

#[tokio::test]
async fn changed_approvals_are_updated_and_the_preview_approval_survives() -> TestResult {
    let (platform, cluster) = platform()?;
    let (plan, trust, subject) = (plan()?, json!({"trust": 1}), ci());
    platform
        .bootstrap(&request(&plan, &trust, &subject), true)
        .await?;
    let path = "/api/v1/namespaces/control/configmaps/apsides-deploy-identity-example";
    let preview = json!({"profile": "static-ssa-issued-deployer/v1", "targets": []});
    {
        let mut cluster = cluster!(cluster);
        let identity = cluster.objects.get_mut(path).ok_or("identity")?;
        let mut state: Value =
            serde_json::from_str(identity["data"]["state.json"].as_str().ok_or("state")?)?;
        assert_eq!(state["audience"], "https://api.example");
        state["preview"] = preview.clone();
        identity["data"]["state.json"] =
            json!(String::from_utf8(compiler_core::canonical_bytes(&state)?)?);
    }
    let trust = json!({"trust": 2});
    let secrets = ["controller-registry".to_owned()];
    let next = Bootstrap {
        image_pull_secrets: Some(&secrets),
        ..request(&plan, &trust, &subject)
    };
    let report = platform.bootstrap(&next, true).await?;
    assert_eq!(
        changed(&report),
        [
            (BootstrapAction::Update, "apsides-trust-example"),
            (BootstrapAction::Update, "apsides-policy-example"),
        ]
    );
    // Omitting the references later keeps the approved ones.
    let report = platform
        .bootstrap(&request(&plan, &trust, &subject), true)
        .await?;
    assert_eq!(report.policy.image_pull_secrets, secrets);
    assert_eq!(changed(&report), []);
    Ok(())
}

#[tokio::test]
async fn a_replaced_registry_needs_explicit_recovery() -> TestResult {
    let (platform, cluster) = platform()?;
    let (plan, trust, subject) = (plan()?, json!({}), ci());
    let request = request(&plan, &trust, &subject);
    platform.bootstrap(&request, true).await?;
    cluster!(cluster)
        .objects
        .remove("/api/v1/namespaces/control/configmaps/apsides-registry-workload")
        .ok_or("registry")?;
    for apply in [false, true] {
        assert!(platform.bootstrap(&request, apply).await.is_err());
    }
    Ok(())
}

#[tokio::test]
async fn an_unfinished_deployment_freezes_what_it_was_planned_against() -> TestResult {
    let (platform, cluster) = platform()?;
    let mut writer = Writer {
        platform: &platform,
        apply: true,
        pending: false,
        changes: Vec::new(),
    };
    let state = |value: u8| Object::state("control", "apsides-policy-example", &value);
    writer.ensure(state(1)?, Existing::Update).await?;
    writer.pending = true;
    writer.ensure(state(1)?, Existing::Update).await?;
    assert!(writer.ensure(state(2)?, Existing::Update).await.is_err());
    assert_eq!(cluster!(cluster).writes.len(), 1);
    Ok(())
}

#[tokio::test]
async fn access_to_a_namespace_no_release_uses_is_withdrawn() -> TestResult {
    let (platform, cluster) = platform()?;
    let (plan, trust, subject) = (plan()?, json!({}), ci());
    let request = request(&plan, &trust, &subject);
    platform.bootstrap(&request, true).await?;
    {
        let mut cluster = cluster!(cluster);
        for name in ["apsides-deployer-example", "someone-else"] {
            for plural in ["roles", "rolebindings"] {
                cluster.objects.insert(
                    format!("{ROLES}/namespaces/former/{plural}/{name}"),
                    json!({"metadata": {"name": name, "namespace": "former", "uid": "u", "resourceVersion": "1"}}),
                );
            }
        }
        cluster.writes.clear();
    }
    platform.bootstrap(&request, true).await?;
    assert_eq!(
        cluster!(cluster).writes,
        ["rolebindings", "roles"].map(|plural| format!(
            "DELETE {ROLES}/namespaces/former/{plural}/apsides-deployer-example"
        ))
    );
    Ok(())
}

#[tokio::test]
async fn unusable_approvals_are_refused_before_any_write() -> TestResult {
    let (platform, cluster) = platform()?;
    let (plan, trust, subject) = (plan()?, json!({}), ci());
    let valid = || request(&plan, &trust, &subject);
    let everyone = DeploymentSubject::Group("system:authenticated".into());
    let mut foreign = plan.clone();
    foreign.ir.domain.cluster_binding = "cluster-b".into();
    for refused in [
        request(&plan, &trust, &everyone),
        request(&foreign, &trust, &subject),
        Bootstrap {
            certificate_days: 366,
            ..valid()
        },
        Bootstrap {
            node_image_digest: "sha256:short",
            ..valid()
        },
    ] {
        assert!(platform.bootstrap(&refused, true).await.is_err());
    }
    assert!(cluster!(cluster).writes.is_empty());
    Ok(())
}

#[test]
fn only_dropped_deletable_objects_may_be_deleted() -> TestResult {
    let (plan, trust, subject) = (plan()?, json!({}), ci());
    let request = request(&plan, &trust, &subject);
    let live = LiveRelease {
        objects: BTreeMap::from([
            (config("config"), true),
            (config("dropped"), true),
            (config("orphaned"), false),
        ]),
        ..LiveRelease::default()
    };
    let upgrade = approved_policy(&request, Some(&live), None)?;
    let added = upgrade
        .cleanup_ceiling
        .capabilities
        .iter()
        .filter(|held| !upgrade.runtime_ceiling.capabilities.contains(held))
        .map(|held| (held.verb.as_str(), held.names.concat()))
        .collect::<Vec<_>>();
    assert_eq!(
        added,
        [
            ("get", "dropped".to_owned()),
            ("delete", "dropped".to_owned())
        ]
    );
    // Once the upgrade commits there is nothing to drop, and the policy the
    // controller runs under stays as it is.
    assert_eq!(approved_policy(&request, None, Some(&upgrade))?, upgrade);
    Ok(())
}

#[test]
fn deployer_access_names_every_object_it_can() -> TestResult {
    let mut plan = plan()?;
    for resource in &mut plan.ir.resources {
        resource.lifecycle.deletion_policy = DeletionPolicy::Delete;
    }
    let rules = deployer_rules(&plan, None)?;
    assert_eq!(
        rules.keys().collect::<Vec<_>>(),
        ["", "apsides-platform", "control", "workload"]
    );
    let workload = json!(rules["workload"]);
    let workload = workload.as_array().ok_or("rules")?;
    assert!(workload.contains(&json!({
        "apiGroups": [""], "resources": ["configmaps"],
        "resourceNames": ["config"], "verbs": ["get", "delete"],
    })));
    // Creation cannot be limited by name; everything else on objects is.
    assert!(
        workload
            .iter()
            .filter(|rule| rule["apiGroups"][0] == "")
            .all(|rule| rule.get("resourceNames").is_some() || rule["verbs"] == json!(["create"]))
    );
    assert!(!json!(rules).to_string().contains('*'));
    Ok(())
}
