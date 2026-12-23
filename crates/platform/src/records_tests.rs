//! A small `ConfigMap` API stands in for Kubernetes, with its create and
//! compare-and-set rules and its size limit.
use super::*;
use compiler_core::DeletionPolicy;
use coordination::{CLAIM_SNAPSHOT_SCHEMA, ClaimScope};
use http::{Method, Request, Response, StatusCode};
use http_body_util::BodyExt as _;
use inventory::{INVENTORY_SCHEMA, ResourceKey, TrackedResource};
use kube::{Client, client::Body};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tower::service_fn;

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Default)]
struct Cluster {
    objects: BTreeMap<String, Value>,
    version: u64,
    writes: Vec<String>,
    /// Commit the write whose name starts with this, then lose the response.
    lose: Option<&'static str>,
    forbid: Option<Method>,
}

impl Cluster {
    fn answer(&mut self, method: &Method, name: &str, body: &[u8]) -> TestResult<Response<Body>> {
        if self.forbid.as_ref() == Some(method) {
            return refusal(StatusCode::FORBIDDEN);
        }
        if *method == Method::GET {
            return self
                .objects
                .get(name)
                .map_or_else(|| refusal(StatusCode::NOT_FOUND), reply);
        }
        let mut object: Value = serde_json::from_slice(body)?;
        let name = object["metadata"]["name"]
            .as_str()
            .ok_or("unnamed object")?
            .to_owned();
        let existing = self.objects.get(&name);
        let refused = match (method, existing) {
            (&Method::POST, Some(_)) => true,
            (&Method::PUT, Some(existing)) => {
                existing["immutable"] == true
                    || existing["metadata"]["resourceVersion"]
                        != object["metadata"]["resourceVersion"]
            }
            (&Method::POST, None) => false,
            _ => return Err("unexpected request".into()),
        };
        if refused {
            return refusal(StatusCode::CONFLICT);
        }
        if size(&object)? > 1024 * 1024 {
            return refusal(StatusCode::UNPROCESSABLE_ENTITY);
        }
        self.version = self.version.checked_add(1).ok_or("version overflow")?;
        object["metadata"]["resourceVersion"] = json!(self.version.to_string());
        self.writes.push(name.clone());
        let answer = reply(&object);
        self.objects.insert(name.clone(), object);
        if self.lose.is_some_and(|prefix| name.starts_with(prefix)) {
            self.lose = None;
            return refusal(StatusCode::GATEWAY_TIMEOUT);
        }
        answer
    }

    fn named(&self, prefix: &str) -> Vec<String> {
        self.objects
            .keys()
            .filter(|name| name.starts_with(prefix))
            .cloned()
            .collect()
    }
}

/// The stored size Kubernetes limits: text, and binary after decoding.
fn size(object: &Value) -> TestResult<usize> {
    let object: ConfigMap = serde_json::from_value(object.clone())?;
    Ok(object
        .data
        .iter()
        .flatten()
        .map(|(_, text)| text.len())
        .chain(
            object
                .binary_data
                .iter()
                .flatten()
                .map(|(_, bytes)| bytes.0.len()),
        )
        .sum())
}

fn reply(object: &Value) -> TestResult<Response<Body>> {
    Ok(Response::new(Body::from(serde_json::to_vec(object)?)))
}

fn refusal(code: StatusCode) -> TestResult<Response<Body>> {
    let reason = match code {
        StatusCode::NOT_FOUND => "NotFound",
        StatusCode::CONFLICT => "Conflict",
        _ => "",
    };
    let body = json!({
        "apiVersion": "v1", "kind": "Status", "status": "Failure",
        "message": "private server detail", "reason": reason, "code": code.as_u16(),
    });
    Ok(Response::builder()
        .status(code)
        .body(Body::from(serde_json::to_vec(&body)?))?)
}

fn records() -> TestResult<(ClusterRecords, Arc<Mutex<Cluster>>)> {
    let cluster = Arc::new(Mutex::new(Cluster::default()));
    let shared = cluster.clone();
    let service = service_fn(move |request: Request<Body>| {
        let shared = shared.clone();
        async move {
            let (parts, body) = request.into_parts();
            let bytes = body.collect().await?.to_bytes();
            let name = parts
                .uri
                .path()
                .strip_prefix("/api/v1/namespaces/control/configmaps")
                .ok_or("unexpected path")?
                .trim_start_matches('/')
                .to_owned();
            shared
                .lock()
                .map_err(|_| "cluster lock")?
                .answer(&parts.method, &name, &bytes)
        }
    });
    let client = Client::new(service, "control");
    let platform = PlatformClient::new(client, "control", "workload", "cluster-a")?;
    Ok((platform.cluster_records(), cluster))
}

macro_rules! cluster {
    ($cluster:expr) => {
        $cluster.lock().map_err(|_| "cluster lock")?
    };
}

fn scope() -> InventoryScope {
    InventoryScope {
        cluster: "cluster-a".into(),
        namespace: "workload".into(),
        controller: "example".into(),
    }
}

fn snapshot(generation: &str, resources: usize) -> InventorySnapshot {
    InventorySnapshot {
        schema_version: INVENTORY_SCHEMA.into(),
        generation: generation.into(),
        resources: (0..resources)
            .map(|index| TrackedResource {
                identity: ResourceKey {
                    api_group: String::new(),
                    resource: "configmaps".into(),
                    namespace: "workload".into(),
                    name: format!("config-{index:08}"),
                },
                api_version: "v1".into(),
                kind: "ConfigMap".into(),
                uid: Some(format!("uid-{index}")),
                deletion_policy: DeletionPolicy::Delete,
            })
            .collect(),
    }
}

fn claims(uid: &str) -> ClaimSnapshotV1 {
    ClaimSnapshotV1 {
        schema_version: CLAIM_SNAPSHOT_SCHEMA.into(),
        scope: ClaimScope {
            registry_uid: uid.into(),
            cluster_binding: "cluster-a".into(),
            control_namespace: "control".into(),
            workload_namespace: "workload".into(),
        },
        claims: vec![],
    }
}

const UID_A: &str = "11111111-1111-4111-8111-111111111111";
const UID_B: &str = "22222222-2222-4222-8222-222222222222";

#[tokio::test]
async fn inventory_history_is_conditional_and_survives_a_new_machine() -> TestResult {
    let (store, cluster) = records()?;
    assert!(store.load(&scope()).await?.is_none());
    let first = store.publish(&scope(), None, &snapshot("g1", 1)).await?;
    // Two machines read the same head; only one of them may move it.
    let second = store
        .publish(&scope(), Some(&first.revision), &snapshot("g2", 2))
        .await?;
    assert!(matches!(
        store
            .publish(&scope(), Some(&first.revision), &snapshot("g3", 3))
            .await,
        Err(inventory::Error::Conflict)
    ));
    assert!(matches!(
        store.publish(&scope(), None, &snapshot("g3", 3)).await,
        Err(inventory::Error::Conflict)
    ));
    let writes = cluster!(cluster).writes.len();
    // Repeating the current publication writes nothing, whatever it expected.
    assert_eq!(
        store
            .publish(&scope(), Some(&first.revision), &snapshot("g2", 2))
            .await?,
        second
    );
    assert_eq!(cluster!(cluster).writes.len(), writes);
    let loaded = store.load(&scope()).await?;
    assert_eq!(loaded, Some(second));
    assert_eq!(
        store.read_snapshot(&scope(), &first.snapshot_id).await?,
        Some(snapshot("g1", 1))
    );
    Ok(())
}

#[tokio::test]
async fn a_head_changed_after_it_was_read_is_a_conflict() -> TestResult {
    let (store, _) = records()?;
    store.publish(&scope(), None, &snapshot("g1", 1)).await?;
    let (object, head) = store
        .head(&scope())
        .await
        .map_err(coordination::Error::from)?
        .ok_or("missing head")?;
    store
        .publish(&scope(), Some("1"), &snapshot("g2", 1))
        .await?;
    for previous in [Some(object), None] {
        assert!(matches!(
            store.replace_head(previous, &head).await,
            Err(Failure::Conflict)
        ));
    }
    Ok(())
}

#[tokio::test]
async fn a_lost_response_is_finished_by_the_same_publication() -> TestResult {
    for lost in ["apsides-record-", "apsides-published-inventory-"] {
        let (store, cluster) = records()?;
        cluster!(cluster).lose = Some(lost);
        let error = store
            .publish(&scope(), None, &snapshot("g1", 1))
            .await
            .err()
            .ok_or("lost response was not reported")?;
        assert!(matches!(error, inventory::Error::Backend(_)), "{error}");
        assert!(!error.to_string().contains("private"), "{error}");
        let published = store.publish(&scope(), None, &snapshot("g1", 1)).await?;
        assert_eq!(published.revision, "1");
        assert_eq!(cluster!(cluster).writes.len(), 2);
    }
    Ok(())
}

#[tokio::test]
async fn a_record_over_the_object_limit_is_split_and_verified() -> TestResult {
    let (store, cluster) = records()?;
    let large = snapshot("g1", 12_000);
    assert!(large.encode(&scope())?.len() > 2 * PART_BYTES);
    let published = store.publish(&scope(), None, &large).await?;
    let parts = cluster!(cluster).named("apsides-record-part-");
    assert!(parts.len() > 2);
    assert_eq!(store.load(&scope()).await?, Some(published.clone()));

    let part = parts.first().ok_or("missing part")?;
    let kept = cluster!(cluster)
        .objects
        .remove(part)
        .ok_or("missing part")?;
    assert!(store.load(&scope()).await.is_err());
    let mut altered = kept.clone();
    altered["binaryData"]["record"] = json!("YWx0ZXJlZA==");
    cluster!(cluster).objects.insert(part.clone(), altered);
    assert!(store.load(&scope()).await.is_err());
    // Publishing again must not accept or repair the damaged history.
    assert!(store.publish(&scope(), None, &large).await.is_err());
    cluster!(cluster).objects.insert(part.clone(), kept);
    assert_eq!(store.load(&scope()).await?, Some(published));
    Ok(())
}

#[tokio::test]
async fn an_interrupted_split_record_is_absent_until_it_is_complete() -> TestResult {
    let (store, cluster) = records()?;
    cluster!(cluster).lose = Some("apsides-record-part-");
    let large = snapshot("g1", 12_000);
    assert!(store.publish(&scope(), None, &large).await.is_err());
    assert_eq!(cluster!(cluster).writes.len(), 1);
    let id = snapshot_id(&scope(), &large)?;
    assert!(store.read_snapshot(&scope(), &id).await?.is_none());
    store.publish(&scope(), None, &large).await?;
    assert_eq!(store.read_snapshot(&scope(), &id).await?, Some(large));
    Ok(())
}

#[tokio::test]
async fn altered_or_misplaced_records_are_refused() -> TestResult {
    let (store, cluster) = records()?;
    let (one, two) = (claims(UID_A), claims(UID_B));
    let reference = store.put_claims(&one).await?;
    let other = store.put_claims(&two).await?;
    assert_eq!(store.read_claims(&reference).await?, Some(one.clone()));
    let name = record_name("claims", &reference).map_err(coordination::Error::from)?;
    let foreign = record_name("claims", &other).map_err(coordination::Error::from)?;
    let original = cluster!(cluster)
        .objects
        .get(&name)
        .cloned()
        .ok_or("missing record")?;
    let mut damaged = Vec::new();
    let substitute = cluster!(cluster)
        .objects
        .get(&foreign)
        .map(|object| object["binaryData"].clone())
        .ok_or("missing record")?;
    for (pointer, value) in [
        ("binaryData", substitute),
        ("immutable", json!(false)),
        ("data", json!({"extra": "value"})),
        ("binaryData", json!({"record": "bm90IGpzb24="})),
    ] {
        let mut object = original.clone();
        object[pointer] = value;
        damaged.push(object);
    }
    let mut deleting = original;
    deleting["metadata"]["deletionTimestamp"] = json!("2026-01-01T00:00:00Z");
    damaged.push(deleting);
    for object in damaged {
        cluster!(cluster).objects.insert(name.clone(), object);
        assert!(store.read_claims(&reference).await.is_err());
        assert!(store.put_claims(&one).await.is_err());
    }
    cluster!(cluster).objects.remove(&name);
    assert!(store.read_claims(&reference).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn an_immutable_record_cannot_be_replaced() -> TestResult {
    let (store, _) = records()?;
    let name = "apsides-record-audit-test";
    let put = async |bytes: &[u8]| store.put(name, bytes, 1024).await;
    put(b"first").await.map_err(coordination::Error::from)?;
    put(b"first").await.map_err(coordination::Error::from)?;
    assert!(matches!(put(b"second").await, Err(Failure::Invalid(_))));
    Ok(())
}

#[tokio::test]
async fn a_head_of_another_scope_is_refused() -> TestResult {
    let (store, _) = records()?;
    store.publish(&scope(), None, &snapshot("g1", 1)).await?;
    let mut other = scope();
    other.cluster = "cluster-b".into();
    assert!(store.load(&other).await.is_err());
    Ok(())
}

#[tokio::test]
async fn missing_permission_is_named_and_never_read_as_absence() -> TestResult {
    for (verb, expected) in [
        (Method::GET, "may not get"),
        (Method::POST, "may not create"),
    ] {
        let (store, cluster) = records()?;
        cluster!(cluster).forbid = Some(verb);
        let error = store
            .publish(&scope(), None, &snapshot("g1", 1))
            .await
            .err()
            .ok_or("forbidden request was accepted")?
            .to_string();
        assert!(error.contains(expected), "{error}");
    }
    Ok(())
}
