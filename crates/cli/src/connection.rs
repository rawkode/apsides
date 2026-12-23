//! Deployment connection configuration never enters resource inventory records.
use crate::Result;
use inventory::{
    InventoryScope, InventorySnapshot, InventoryStore, SqliteInventory, VersionedInventory,
};
use platform::{IssuedDeployment, NamespaceRegistry, PlatformClient};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_secs(30);

/// Where the deployment's inventory, claims, audits and reviews are kept.
///
/// The control namespace by default, so any deployment job finds what the last
/// one recorded, or one local database when `APSIDES_INVENTORY_DATABASE` names
/// it. Neither is ever passed to the runtime.
#[derive(Clone)]
pub enum Records {
    Cluster,
    Local {
        inventory: Arc<SqliteInventory>,
        coordination: Arc<coordination::SqliteCoordination>,
    },
}

impl Records {
    /// Open the configured store. A local database is created if absent.
    pub async fn open() -> Result<Self> {
        match database_path()? {
            None => Ok(Self::Cluster),
            Some(database) => Self::open_local(&database).await,
        }
    }

    async fn open_local(database: &Path) -> Result<Self> {
        let inventory = tokio::time::timeout(TIMEOUT, SqliteInventory::open_local(database))
            .await
            .map_err(|_| "inventory connection timed out")??;
        let coordination = tokio::time::timeout(
            TIMEOUT,
            coordination::SqliteCoordination::open_local(database),
        )
        .await
        .map_err(|_| "coordination connection timed out")??;
        Ok(Self::Local {
            inventory: Arc::new(inventory),
            coordination: Arc::new(coordination),
        })
    }

    /// The inventory store. Records in the cluster use `platform`'s credentials.
    pub fn inventory(&self, platform: &PlatformClient) -> Arc<dyn InventoryStore> {
        match self {
            Self::Cluster => Arc::new(platform.cluster_records()),
            Self::Local { inventory, .. } => inventory.clone(),
        }
    }

    /// Attach the claim, audit and review stores to an administrator's client.
    pub fn attach_platform(&self, platform: PlatformClient) -> PlatformClient {
        match self {
            Self::Cluster => {
                let records = Arc::new(platform.cluster_records());
                platform
                    .with_claim_store(records.clone())
                    .with_audit_store(records.clone())
                    .with_review_store(records)
            }
            Self::Local { coordination, .. } => platform
                .with_claim_store(coordination.clone())
                .with_audit_store(coordination.clone())
                .with_review_store(coordination.clone()),
        }
    }

    /// Attach the claim, audit and review stores to an issued deployment.
    pub fn attach(&self, issued: IssuedDeployment) -> IssuedDeployment {
        match self {
            Self::Cluster => {
                let records = Arc::new(issued.platform().cluster_records());
                issued.with_stores(records.clone(), records.clone(), records)
            }
            Self::Local { coordination, .. } => issued.with_stores(
                coordination.clone(),
                coordination.clone(),
                coordination.clone(),
            ),
        }
    }
}

/// Attach the claims and audits `aps audit` reads. A local database is opened
/// read-only and must already exist.
pub async fn attach_audit_reader(platform: PlatformClient) -> Result<PlatformClient> {
    let Some(database) = database_path()? else {
        let records = Arc::new(platform.cluster_records());
        return Ok(platform
            .with_claim_store(records.clone())
            .with_audit_store(records));
    };
    let store = tokio::time::timeout(
        TIMEOUT,
        coordination::SqliteCoordination::open_local_read_only(&database),
    )
    .await
    .map_err(|_| "coordination connection timed out")??;
    let store = Arc::new(store);
    Ok(platform
        .with_claim_store(store.clone())
        .with_audit_store(store))
}

/// The local database, when one is configured, is one absolute path on
/// application-owned storage.
///
/// There is no remote endpoint: the compare-and-set publication protocol reads
/// back what it just committed, which a replica cannot promise.
fn database_path() -> Result<Option<PathBuf>> {
    std::env::var_os("APSIDES_INVENTORY_DATABASE")
        .map(configured_path)
        .transpose()
}

fn configured_path(database: impl Into<PathBuf>) -> Result<PathBuf> {
    let path = database.into();
    if !path.is_absolute() {
        return Err("APSIDES_INVENTORY_DATABASE must be an absolute path".into());
    }
    Ok(path)
}

pub async fn publish(
    platform: &PlatformClient,
    store: &dyn InventoryStore,
    registry: &NamespaceRegistry,
    transition: &str,
) -> Result<VersionedInventory> {
    let stored = registry.transition(transition)?;
    Ok(tokio::time::timeout(
        TIMEOUT,
        platform.publish_committed_inventory(store, transition, &stored.record.executor_id),
    )
    .await
    .map_err(|_| "inventory publication timed out; retry the same transition")??)
}

pub async fn require_head(
    store: &dyn InventoryStore,
    domain: &compiler_core::Domain,
    generation: Option<&str>,
) -> Result<()> {
    let head = load(store, domain).await?;
    if head.as_ref().map(|head| head.snapshot.generation.as_str()) != generation {
        return Err(
            "inventory head differs from the protected predecessor; recovery required".into(),
        );
    }
    Ok(())
}

pub(crate) async fn load(
    store: &dyn InventoryStore,
    domain: &compiler_core::Domain,
) -> Result<Option<VersionedInventory>> {
    let scope = InventoryScope {
        cluster: domain.cluster_binding.clone(),
        namespace: domain.namespace.clone(),
        controller: domain.id.clone(),
    };
    let head = tokio::time::timeout(TIMEOUT, store.load(&scope))
        .await
        .map_err(|_| "inventory read timed out")??;
    Ok(head)
}

pub async fn require_request(
    store: &dyn InventoryStore,
    request: &deploy::DeploymentRequest,
) -> Result<()> {
    let head = load(store, &request.next.compiled.ir.domain).await?;
    deploy::validate_transition_inventory(request, head.as_ref().map(|head| &head.snapshot))?;
    Ok(())
}

/// Capture the active claims' live UIDs into the registry and inventory only
/// after `admit` accepts the plan built from them; a rejection writes nothing.
pub async fn capture_active<F, Fut>(
    platform: &PlatformClient,
    store: &dyn InventoryStore,
    domain: &compiler_core::Domain,
    authority: Option<&crate::commands::fleet::activation::Authority>,
    admit: F,
) -> Result<platform::Versioned<NamespaceRegistry>>
where
    F: FnOnce(platform::Versioned<NamespaceRegistry>, InventorySnapshot) -> Fut + Send,
    Fut: Future<Output = Result<()>> + Send,
{
    let head = load(store, domain)
        .await?
        .ok_or("active inventory is missing; recovery required")?;
    let registry = platform
        .capture_active_claim_uids(&domain.id, &head.snapshot, admit)
        .await?;
    if let Some(auth) = authority {
        auth.recheck_registry(platform, &registry).await?;
    }
    tokio::time::timeout(
        TIMEOUT,
        platform.publish_captured_inventory(store, &domain.id, &registry, &head),
    )
    .await
    .map_err(|_| "captured inventory publication timed out; retry deployment")??;
    Ok(registry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use inventory::INVENTORY_SCHEMA;

    fn domain() -> compiler_core::Domain {
        compiler_core::Domain {
            id: "controller".into(),
            namespace: "workload".into(),
            control_namespace: "control".into(),
            cluster_binding: "cluster".into(),
            policy_ref: "policy".into(),
            enforcement: "strict".into(),
            budgets: compiler_core::Budgets {
                max_resources: 1,
                max_inputs: 1,
                max_reactions: 1,
                max_object_bytes: 1024,
                max_queue_depth: 1,
                max_concurrent_requests: 1,
            },
            min_kubernetes_version: "1.34".into(),
        }
    }

    async fn local_inventory(path: &Path) -> Result<Arc<dyn InventoryStore>> {
        match Records::open_local(path).await? {
            Records::Local { inventory, .. } => Ok(inventory),
            Records::Cluster => Err("a local database was not opened".into()),
        }
    }

    #[tokio::test]
    async fn local_connection_reopens_and_requires_exact_predecessor() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("inventory.db");
        let store = local_inventory(&path).await?;
        require_head(store.as_ref(), &domain(), None).await?;
        assert!(
            require_head(store.as_ref(), &domain(), Some("g1"))
                .await
                .is_err()
        );
        let scope = InventoryScope {
            cluster: "cluster".into(),
            namespace: "workload".into(),
            controller: "controller".into(),
        };
        store
            .publish(
                &scope,
                None,
                &InventorySnapshot {
                    schema_version: INVENTORY_SCHEMA.into(),
                    generation: "g1".into(),
                    resources: vec![],
                },
            )
            .await?;
        drop(store);
        let store = local_inventory(&path).await?;
        require_head(store.as_ref(), &domain(), Some("g1")).await?;
        assert!(require_head(store.as_ref(), &domain(), None).await.is_err());
        assert!(
            require_head(store.as_ref(), &domain(), Some("g2"))
                .await
                .is_err()
        );
        drop(store);
        std::fs::write(&path, b"corrupt database")?;
        assert!(Records::open_local(&path).await.is_err());
        Ok(())
    }

    #[test]
    fn configuration_is_local_only_and_never_echoes_its_value() -> Result<()> {
        // The store is a local database; there is no endpoint.
        for database in ["", "private-relative.db", "https://private-host.invalid"] {
            let Err(error) = configured_path(database) else {
                return Err("invalid configuration accepted".into());
            };
            assert!(!error.to_string().contains("private-"), "{error}");
        }
        assert_eq!(
            configured_path("/var/lib/apsides/inventory.db")?,
            PathBuf::from("/var/lib/apsides/inventory.db")
        );
        Ok(())
    }
}
