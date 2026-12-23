//! Deployment records kept as `ConfigMap`s in the control namespace.
//!
//! Claims, audits, reviews and inventory snapshots are immutable objects,
//! created once and never updated. One mutable object per domain names the
//! published inventory, and every change to it is conditional on the
//! `resourceVersion` that was read. As with the local database, a record grants
//! no authority: the protected registry selects it, and every read verifies it.
use crate::{PlatformClient, permissions::published_inventory_name};
use async_trait::async_trait;
use coordination::{
    AuditRef, AuditStore, ClaimRef, ClaimSnapshotV1, ClaimStore, MAX_CLAIM_SNAPSHOT_BYTES,
    MAX_REVIEW_METADATA_BYTES, MAX_TRANSITION_AUDIT_BYTES, ReviewMetadata, ReviewRef, ReviewStore,
    TransitionAuditV1,
};
use inventory::{
    InventoryScope, InventorySnapshot, InventoryStore, MAX_SNAPSHOT_BYTES, VersionedInventory,
    snapshot_id, valid_digest,
};
use k8s_openapi::{ByteString, api::core::v1::ConfigMap};
use kube::{
    Api,
    api::{ObjectMeta, PostParams},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::collections::BTreeMap;

/// Kubernetes limits a `ConfigMap` to 1 MiB, so longer records are split.
const PART_BYTES: usize = 768 * 1024;
const HEAD_SCHEMA: &str = "apsides.dev/published-inventory/v1";
const RECORD: &str = "record";
const PARTS: &str = "parts.json";
const STATE: &str = "state.json";

#[derive(Debug)]
enum Failure {
    Conflict,
    Invalid(&'static str),
    Backend(&'static str),
}

type Stored<T> = Result<T, Failure>;

impl From<Failure> for coordination::Error {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Conflict => Self::Backend("record changed during the operation"),
            Failure::Invalid(reason) => Self::Invalid(reason),
            Failure::Backend(reason) => Self::Backend(reason),
        }
    }
}

impl From<Failure> for inventory::Error {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Conflict => Self::Conflict,
            Failure::Invalid(reason) => Self::Invalid(reason),
            Failure::Backend(reason) => Self::Backend(reason),
        }
    }
}

/// Names the parts of a record too long for one object, in order.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Parts {
    bytes: usize,
    parts: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Head {
    schema_version: String,
    scope: InventoryScope,
    revision: u32,
    snapshot_id: String,
}

/// Deployment records kept in the cluster they describe.
#[derive(Clone)]
pub struct ClusterRecords {
    objects: Api<ConfigMap>,
}

impl PlatformClient {
    /// The records in this client's control namespace, using its credentials.
    #[must_use]
    pub fn cluster_records(&self) -> ClusterRecords {
        ClusterRecords {
            objects: Api::namespaced(self.client.clone(), &self.control_namespace),
        }
    }
}

impl ClusterRecords {
    async fn get(&self, name: &str) -> Stored<Option<ConfigMap>> {
        let object = self.objects.get_opt(name).await.map_err(|error| {
            Failure::Backend(if status(&error) == Some(403) {
                "read cluster records: this identity may not get ConfigMaps in the control namespace"
            } else {
                "read cluster records"
            })
        })?;
        if object
            .as_ref()
            .is_some_and(|object| object.metadata.deletion_timestamp.is_some())
        {
            return Err(Failure::Invalid("cluster record is being deleted"));
        }
        Ok(object)
    }

    /// Create an object, reporting whether this call created it.
    async fn create(&self, object: &ConfigMap) -> Stored<bool> {
        match self.objects.create(&PostParams::default(), object).await {
            Ok(_) => Ok(true),
            Err(error) => match status(&error) {
                Some(409) => Ok(false),
                Some(403) => Err(Failure::Backend(
                    "write cluster records: this identity may not create ConfigMaps in the control namespace",
                )),
                _ => Err(Failure::Backend(
                    "write cluster records; retry the same operation",
                )),
            },
        }
    }

    /// Keep `bytes` under `name`, accepting an identical earlier write.
    async fn put(&self, name: &str, bytes: &[u8], limit: usize) -> Stored<()> {
        // Checked first so that a retry repairs nothing and rewrites nothing.
        if let Some(existing) = self.read(name, limit).await? {
            return same(&existing, bytes);
        }
        let content = if bytes.len() <= PART_BYTES {
            Content::Whole(bytes)
        } else {
            let mut parts = Vec::new();
            for part in bytes.chunks(PART_BYTES) {
                let digest = hex(part);
                let part_name = part_name(&digest);
                if !self
                    .create(&immutable(&part_name, Content::Whole(part))?)
                    .await?
                {
                    same(&self.part(&digest).await?, part)?;
                }
                parts.push(digest);
            }
            // Written last: until it exists, the record does not.
            Content::Split(Parts {
                bytes: bytes.len(),
                parts,
            })
        };
        if self.create(&immutable(name, content)?).await? {
            return Ok(());
        }
        let winner = self
            .read(name, limit)
            .await?
            .ok_or(Failure::Invalid("cluster record vanished"))?;
        same(&winner, bytes)
    }

    async fn read(&self, name: &str, limit: usize) -> Stored<Option<Vec<u8>>> {
        let Some(object) = self.get(name).await? else {
            return Ok(None);
        };
        let encoded = match (whole(&object), object.data.as_ref()) {
            (Some(bytes), _) => {
                return if bytes.len() <= limit {
                    Ok(Some(bytes.to_vec()))
                } else {
                    Err(Failure::Invalid("cluster record size"))
                };
            }
            (None, Some(data))
                if data.len() == 1
                    && object.immutable == Some(true)
                    && object.binary_data.as_ref().is_none_or(BTreeMap::is_empty) =>
            {
                data.get(PARTS)
            }
            _ => None,
        }
        .ok_or(Failure::Invalid("cluster record shape"))?;
        let index: Parts = serde_json::from_str(encoded)
            .map_err(|_| Failure::Invalid("cluster record part list"))?;
        if index.bytes > limit || index.parts.len() != index.bytes.div_ceil(PART_BYTES) {
            return Err(Failure::Invalid("cluster record size"));
        }
        let mut bytes = Vec::with_capacity(index.bytes);
        for digest in &index.parts {
            bytes.extend(self.part(digest).await?);
        }
        if bytes.len() != index.bytes {
            return Err(Failure::Invalid("cluster record size"));
        }
        Ok(Some(bytes))
    }

    async fn part(&self, digest: &str) -> Stored<Vec<u8>> {
        if !valid_digest(&format!("sha256:{digest}")) {
            return Err(Failure::Invalid("cluster record part list"));
        }
        let object = self
            .get(&part_name(digest))
            .await?
            .ok_or(Failure::Invalid("cluster record part is missing"))?;
        let bytes = whole(&object).ok_or(Failure::Invalid("cluster record part shape"))?;
        if hex(bytes) != digest {
            return Err(Failure::Invalid("cluster record part integrity"));
        }
        Ok(bytes.to_vec())
    }

    async fn head(&self, scope: &InventoryScope) -> Stored<Option<(ConfigMap, Head)>> {
        let Some(object) = self
            .get(&published_inventory_name(&scope.controller))
            .await?
        else {
            return Ok(None);
        };
        let head: Head = object
            .data
            .as_ref()
            .filter(|data| data.len() == 1)
            .and_then(|data| data.get(STATE))
            .and_then(|encoded| serde_json::from_str(encoded).ok())
            .ok_or(Failure::Invalid("published inventory shape"))?;
        if head.schema_version != HEAD_SCHEMA
            || head.scope != *scope
            || head.revision == 0
            || !valid_digest(&head.snapshot_id)
        {
            return Err(Failure::Invalid("published inventory identity"));
        }
        Ok(Some((object, head)))
    }

    /// Move the head from the object that was read, or from absence.
    async fn replace_head(&self, previous: Option<ConfigMap>, head: &Head) -> Stored<()> {
        let encoded = compiler_core::canonical_bytes(head)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .ok_or(Failure::Invalid("published inventory encoding"))?;
        let data = Some(BTreeMap::from([(STATE.to_owned(), encoded)]));
        let name = published_inventory_name(&head.scope.controller);
        let Some(mut object) = previous else {
            let created = self
                .create(&ConfigMap {
                    metadata: metadata(&name),
                    data,
                    ..ConfigMap::default()
                })
                .await?;
            return if created {
                Ok(())
            } else {
                Err(Failure::Conflict)
            };
        };
        if object
            .metadata
            .resource_version
            .as_deref()
            .is_none_or(str::is_empty)
        {
            return Err(Failure::Invalid("published inventory lacks a version"));
        }
        // The PUT carries the UID and resourceVersion that were read.
        object.data = data;
        self.objects
            .replace(&name, &PostParams::default(), &object)
            .await
            .map(|_| ())
            .map_err(|error| match status(&error) {
                Some(404 | 409) => Failure::Conflict,
                Some(403) => Failure::Backend(
                    "publish inventory: this identity may not update the domain's published inventory",
                ),
                _ => Failure::Backend("publish inventory; reload before retry"),
            })
    }
}

enum Content<'a> {
    Whole(&'a [u8]),
    Split(Parts),
}

fn immutable(name: &str, content: Content<'_>) -> Stored<ConfigMap> {
    let mut object = ConfigMap {
        metadata: metadata(name),
        immutable: Some(true),
        ..ConfigMap::default()
    };
    match content {
        Content::Whole(bytes) => {
            object.binary_data = Some(BTreeMap::from([(
                RECORD.to_owned(),
                ByteString(bytes.to_vec()),
            )]));
        }
        Content::Split(parts) => {
            let encoded = serde_json::to_string(&parts)
                .map_err(|_| Failure::Invalid("cluster record part list"))?;
            object.data = Some(BTreeMap::from([(PARTS.to_owned(), encoded)]));
        }
    }
    Ok(object)
}

fn metadata(name: &str) -> ObjectMeta {
    ObjectMeta {
        name: Some(name.to_owned()),
        ..ObjectMeta::default()
    }
}

/// The bytes of an immutable object holding them itself, and nothing else.
fn whole(object: &ConfigMap) -> Option<&[u8]> {
    let binary = object.binary_data.as_ref()?;
    (object.immutable == Some(true)
        && binary.len() == 1
        && object.data.as_ref().is_none_or(BTreeMap::is_empty))
    .then(|| binary.get(RECORD).map(|bytes| bytes.0.as_slice()))
    .flatten()
}

fn same(existing: &[u8], bytes: &[u8]) -> Stored<()> {
    if existing == bytes {
        Ok(())
    } else {
        Err(Failure::Invalid("immutable cluster record mismatch"))
    }
}

fn status(error: &kube::Error) -> Option<u16> {
    match error {
        kube::Error::Api(response) => Some(response.code),
        _ => None,
    }
}

fn hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn part_name(digest: &str) -> String {
    format!("apsides-record-part-{digest}")
}

/// A record's name binds its kind and its whole key, so records of one control
/// namespace cannot share a name.
fn record_name(kind: &str, key: &impl Serialize) -> Stored<String> {
    let digest = compiler_core::digest(&("apsides.dev/cluster-record/v1", kind, key))
        .map_err(|_| Failure::Invalid("cluster record key"))?;
    let digest = digest
        .strip_prefix("sha256:")
        .ok_or(Failure::Invalid("cluster record key"))?;
    Ok(format!("apsides-record-{kind}-{digest}"))
}

#[async_trait]
impl ClaimStore for ClusterRecords {
    async fn put_claims(&self, snapshot: &ClaimSnapshotV1) -> coordination::Result<ClaimRef> {
        let reference = snapshot.reference()?;
        let name = record_name("claims", &reference)?;
        self.put(&name, &snapshot.encode()?, MAX_CLAIM_SNAPSHOT_BYTES)
            .await?;
        Ok(reference)
    }

    async fn read_claims(
        &self,
        reference: &ClaimRef,
    ) -> coordination::Result<Option<ClaimSnapshotV1>> {
        reference.validate()?;
        self.read(&record_name("claims", reference)?, MAX_CLAIM_SNAPSHOT_BYTES)
            .await?
            .map(|bytes| ClaimSnapshotV1::decode(&bytes, reference))
            .transpose()
    }
}

#[async_trait]
impl AuditStore for ClusterRecords {
    async fn put_audit(&self, audit: &TransitionAuditV1) -> coordination::Result<AuditRef> {
        let reference = audit.reference()?;
        // Named by transition alone, so a second, different audit is refused.
        let name = record_name("audit", &reference.scope)?;
        self.put(&name, &audit.encode()?, MAX_TRANSITION_AUDIT_BYTES)
            .await?;
        Ok(reference)
    }

    async fn read_audit(
        &self,
        reference: &AuditRef,
    ) -> coordination::Result<Option<TransitionAuditV1>> {
        reference.validate()?;
        self.read(
            &record_name("audit", &reference.scope)?,
            MAX_TRANSITION_AUDIT_BYTES,
        )
        .await?
        .map(|bytes| TransitionAuditV1::decode(&bytes, reference))
        .transpose()
    }
}

#[async_trait]
impl ReviewStore for ClusterRecords {
    async fn put_review(&self, metadata: &ReviewMetadata) -> coordination::Result<ReviewRef> {
        let reference = metadata.reference()?;
        let name = record_name("review", &reference)?;
        self.put(&name, &metadata.encode()?, MAX_REVIEW_METADATA_BYTES)
            .await?;
        Ok(reference)
    }

    async fn read_review(
        &self,
        reference: &ReviewRef,
    ) -> coordination::Result<Option<ReviewMetadata>> {
        reference.validate()?;
        self.read(
            &record_name("review", reference)?,
            MAX_REVIEW_METADATA_BYTES,
        )
        .await?
        .map(|bytes| ReviewMetadata::decode(&bytes, reference))
        .transpose()
    }
}

#[async_trait]
impl InventoryStore for ClusterRecords {
    async fn load(&self, scope: &InventoryScope) -> inventory::Result<Option<VersionedInventory>> {
        scope.key()?;
        let Some((_, head)) = self.head(scope).await? else {
            return Ok(None);
        };
        let snapshot = self
            .read_snapshot(scope, &head.snapshot_id)
            .await?
            .ok_or(inventory::Error::Invalid("head snapshot is missing"))?;
        Ok(Some(VersionedInventory {
            revision: head.revision.to_string(),
            snapshot_id: head.snapshot_id,
            snapshot,
        }))
    }

    async fn read_snapshot(
        &self,
        scope: &InventoryScope,
        id: &str,
    ) -> inventory::Result<Option<InventorySnapshot>> {
        scope.key()?;
        if !valid_digest(id) {
            return Err(inventory::Error::Invalid("snapshot identifier"));
        }
        let name = record_name("inventory", &(scope, id))?;
        let Some(bytes) = self.read(&name, MAX_SNAPSHOT_BYTES).await? else {
            return Ok(None);
        };
        let snapshot: InventorySnapshot = serde_json::from_slice(&bytes)
            .map_err(|_| inventory::Error::Invalid("snapshot shape"))?;
        if snapshot.encode(scope)? != bytes || snapshot_id(scope, &snapshot)? != id {
            return Err(inventory::Error::Invalid("snapshot integrity"));
        }
        Ok(Some(snapshot))
    }

    async fn publish(
        &self,
        scope: &InventoryScope,
        expected: Option<&str>,
        snapshot: &InventorySnapshot,
    ) -> inventory::Result<VersionedInventory> {
        let bytes = snapshot.encode(scope)?;
        let id = snapshot_id(scope, snapshot)?;
        let published = |revision: u32| VersionedInventory {
            revision: revision.to_string(),
            snapshot_id: id.clone(),
            snapshot: snapshot.clone(),
        };
        let current = self.head(scope).await?;
        if let Some((_, head)) = &current
            && head.snapshot_id == id
        {
            self.read_snapshot(scope, &id)
                .await?
                .ok_or(inventory::Error::Invalid("head snapshot is missing"))?;
            return Ok(published(head.revision));
        }
        let (previous, last) = current.map_or((None, None), |(object, head)| {
            (Some(object), Some(head.revision))
        });
        if last.map(|revision| revision.to_string()).as_deref() != expected {
            return Err(inventory::Error::Conflict);
        }
        let revision = last
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(inventory::Error::Invalid("revision exhausted"))?;
        // The snapshot is durable before anything names it.
        let name = record_name("inventory", &(scope, &id))?;
        self.put(&name, &bytes, MAX_SNAPSHOT_BYTES).await?;
        let head = Head {
            schema_version: HEAD_SCHEMA.into(),
            scope: scope.clone(),
            revision,
            snapshot_id: id.clone(),
        };
        self.replace_head(previous, &head).await?;
        Ok(published(revision))
    }
}

#[cfg(test)]
#[path = "records_tests.rs"]
mod tests;
