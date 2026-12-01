//! Applying the rendered objects to the cluster the current kubeconfig
//! context selects.
//!
//! Authentication comes from the invoking environment's standard Kubernetes
//! configuration, never from the program or its build.

use super::render::{self, FIELD_MANAGER};
use crate::Result;
use compiler_core::CompiledPlan;
use k8s_openapi::api::apps::v1::Deployment;
use kube::{
    Client, Config,
    api::{
        Api, ApiResource, DeleteParams, DynamicObject, GroupVersionKind, ListParams, Patch,
        PatchParams, PostParams,
    },
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, time::Duration};

/// How long the controller's rollout may take before the deploy fails.
const ROLLOUT_TIMEOUT: Duration = Duration::from_mins(5);
const ROLLOUT_POLL: Duration = Duration::from_secs(2);

/// The name of the current kubeconfig context, if any.
///
/// # Errors
/// Fails when a kubeconfig file exists but cannot be read.
pub fn current_context() -> Result<Option<String>> {
    match kube::config::Kubeconfig::read() {
        Ok(config) => Ok(config.current_context),
        Err(kube::config::KubeconfigError::ReadConfig(error, _))
            if error.kind() == std::io::ErrorKind::NotFound =>
        {
            Ok(None)
        }
        Err(error) => Err(format!("cannot read the kubeconfig: {error}").into()),
    }
}

/// A client for the current context, refusing endpoints without verified
/// TLS.
///
/// # Errors
/// Fails when no configuration is found or the endpoint is not
/// authenticated HTTPS.
pub async fn connect() -> Result<Client> {
    install_crypto_provider();
    let mut config = Config::infer().await?;
    if config.cluster_url.scheme_str() != Some("https") || config.accept_invalid_certs {
        return Err("deployment requires an authenticated TLS Kubernetes endpoint".into());
    }
    config.default_retry = false;
    config.connect_timeout = Some(Duration::from_secs(10));
    config.read_timeout = Some(Duration::from_secs(30));
    config.write_timeout = Some(Duration::from_secs(30));
    Ok(Client::try_from(config)?)
}

/// Selects ring, the workspace's cryptographic library, as rustls' provider.
fn install_crypto_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        // A concurrent installation of the same provider is equally good.
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
}

/// What one deploy changed.
pub struct Applied {
    pub objects: Vec<Value>,
    pub pruned: Vec<Value>,
    pub rollout_key: &'static str,
}

/// Server-side apply every object, create the rollout key if it is needed and
/// absent, and delete this domain's `Role`s and `RoleBinding`s that are no
/// longer desired.
///
/// # Errors
/// Fails on any API error.
pub async fn apply(client: &Client, plan: &CompiledPlan, objects: &[Value]) -> Result<Applied> {
    let params = PatchParams::apply(FIELD_MANAGER)
        .force()
        .validation_strict();
    let mut applied = Vec::new();
    for object in objects {
        let (api, name) = object_api(client, object)?;
        api.patch(&name, &params, &Patch::Apply(object))
            .await
            .map_err(|error| format!("applying {}: {error}", identity(object)))?;
        applied.push(identity(object));
    }
    let rollout_key = create_rollout_key(client, plan).await?;
    let pruned = prune(client, plan, objects).await?;
    Ok(Applied {
        objects: applied,
        pruned,
        rollout_key,
    })
}

/// Create the rollout key `Secret` when the plan needs one and it is absent.
/// An existing key is kept: replacing it would change every rollout hash the
/// controller has already published.
async fn create_rollout_key(client: &Client, plan: &CompiledPlan) -> Result<&'static str> {
    if !render::needs_rollout_key(plan) {
        return Ok("not-needed");
    }
    let api: Api<DynamicObject> = Api::namespaced_with(
        client.clone(),
        &plan.ir.domain.control_namespace,
        &resource("", "v1", "Secret", "secrets"),
    );
    if api
        .get_opt(&render::rollout_key_name(plan))
        .await?
        .is_some()
    {
        return Ok("existing");
    }
    let secret = render::rollout_key_secret(plan, &random_key()?)
        .ok_or("the plan needs a rollout key but none was rendered")?;
    let object: DynamicObject = serde_json::from_value(secret)?;
    let params = PostParams {
        field_manager: Some(FIELD_MANAGER.to_owned()),
        ..PostParams::default()
    };
    // Never echo the API error: it may quote the request body.
    match api.create(&params, &object).await {
        Ok(_) => Ok("created"),
        Err(kube::Error::Api(status)) if status.code == 409 => Ok("existing"),
        Err(kube::Error::Api(status)) => Err(format!(
            "creating the rollout key Secret failed with HTTP {} ({})",
            status.code, status.reason
        )
        .into()),
        Err(_) => Err("creating the rollout key Secret failed".into()),
    }
}

/// 32 bytes from the operating system's random source.
fn random_key() -> Result<[u8; 32]> {
    use std::io::Read as _;
    let mut key = [0_u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut key)?;
    Ok(key)
}

/// Delete this domain's `RoleBinding`s and `Role`s, in any namespace, that
/// `objects` no longer contains.
async fn prune(client: &Client, plan: &CompiledPlan, objects: &[Value]) -> Result<Vec<Value>> {
    let selector = ListParams::default().labels(&render::selector(plan));
    let mut pruned = Vec::new();
    for (kind, plural) in [("RoleBinding", "rolebindings"), ("Role", "roles")] {
        let resource = resource("rbac.authorization.k8s.io", "v1", kind, plural);
        let desired: BTreeSet<(String, String)> = objects
            .iter()
            .filter(|object| object["kind"] == kind)
            .map(|object| {
                (
                    object["metadata"]["namespace"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    object["metadata"]["name"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                )
            })
            .collect();
        let all: Api<DynamicObject> = Api::all_with(client.clone(), &resource);
        for existing in all.list(&selector).await? {
            let namespace = existing.metadata.namespace.clone().unwrap_or_default();
            let name = existing.metadata.name.clone().unwrap_or_default();
            if desired.contains(&(namespace.clone(), name.clone())) {
                continue;
            }
            let api: Api<DynamicObject> =
                Api::namespaced_with(client.clone(), &namespace, &resource);
            match api.delete(&name, &DeleteParams::default()).await {
                Ok(_) => {}
                Err(kube::Error::Api(status)) if status.code == 404 => {}
                Err(error) => {
                    return Err(format!("deleting {kind} {namespace}/{name}: {error}").into());
                }
            }
            pruned.push(json!({"kind": kind, "namespace": namespace, "name": name}));
        }
    }
    Ok(pruned)
}

/// Wait until the controller `Deployment` has rolled out its current
/// generation and its pod is ready.
///
/// # Errors
/// Fails when the rollout does not complete within [`ROLLOUT_TIMEOUT`].
pub async fn wait_for_rollout(client: &Client, plan: &CompiledPlan) -> Result<()> {
    let api: Api<Deployment> = Api::namespaced(client.clone(), &plan.ir.domain.control_namespace);
    let name = render::controller_name(plan);
    let deadline = tokio::time::Instant::now() + ROLLOUT_TIMEOUT;
    loop {
        let deployment = api.get(&name).await?;
        if rolled_out(&deployment) {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!(
                "the controller Deployment {}/{name} did not become ready within {} seconds; \
                 inspect it with `kubectl -n {} describe deployment {name}` and `kubectl -n {} \
                 logs deployment/{name}`",
                plan.ir.domain.control_namespace,
                ROLLOUT_TIMEOUT.as_secs(),
                plan.ir.domain.control_namespace,
                plan.ir.domain.control_namespace,
            )
            .into());
        }
        tokio::time::sleep(ROLLOUT_POLL).await;
    }
}

/// Whether `deployment`'s current generation is observed and every replica
/// is updated and available, as `kubectl rollout status` decides.
fn rolled_out(deployment: &Deployment) -> bool {
    let wanted = deployment
        .spec
        .as_ref()
        .and_then(|spec| spec.replicas)
        .unwrap_or(1);
    let Some(status) = &deployment.status else {
        return false;
    };
    status.observed_generation >= deployment.metadata.generation
        && status.updated_replicas.unwrap_or(0) == wanted
        && status.replicas.unwrap_or(0) == wanted
        && status.available_replicas.unwrap_or(0) == wanted
}

/// The API for `object` and its name.
fn object_api(client: &Client, object: &Value) -> Result<(Api<DynamicObject>, String)> {
    let api_version = object["apiVersion"].as_str().unwrap_or_default();
    let kind = object["kind"].as_str().unwrap_or_default();
    let (group, version) = api_version.rsplit_once('/').unwrap_or(("", api_version));
    let plural = match kind {
        "Namespace" => "namespaces",
        "ServiceAccount" => "serviceaccounts",
        "Role" => "roles",
        "RoleBinding" => "rolebindings",
        "ConfigMap" => "configmaps",
        "Secret" => "secrets",
        "Deployment" => "deployments",
        other => return Err(format!("no API is known for kind {other}").into()),
    };
    let resource = resource(group, version, kind, plural);
    let name = object["metadata"]["name"]
        .as_str()
        .ok_or("rendered object has no name")?
        .to_owned();
    let api = object["metadata"]["namespace"].as_str().map_or_else(
        || Api::all_with(client.clone(), &resource),
        |namespace| Api::namespaced_with(client.clone(), namespace, &resource),
    );
    Ok((api, name))
}

fn resource(group: &str, version: &str, kind: &str, plural: &str) -> ApiResource {
    ApiResource::from_gvk_with_plural(&GroupVersionKind::gvk(group, version, kind), plural)
}

/// `{kind, namespace?, name}` of a rendered object, for the report.
pub fn identity(object: &Value) -> Value {
    let mut identity = json!({"kind": object["kind"], "name": object["metadata"]["name"]});
    if let Some(namespace) = object["metadata"]["namespace"].as_str() {
        identity["namespace"] = json!(namespace);
    }
    identity
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = std::result::Result<(), Box<dyn std::error::Error + Send + Sync>>;

    fn deployment(status: &Value) -> serde_json::Result<Deployment> {
        serde_json::from_value(json!({
            "metadata": {"name": "apsides-example", "generation": 2},
            "spec": {"replicas": 1, "selector": {}, "template": {}},
            "status": status,
        }))
    }

    #[test]
    fn a_rollout_completes_when_the_current_generation_is_available() -> TestResult {
        assert!(rolled_out(&deployment(&json!({"observedGeneration": 2,
            "replicas": 1, "updatedReplicas": 1, "availableReplicas": 1}))?));
        assert!(!rolled_out(&deployment(&json!({"observedGeneration": 1,
            "replicas": 1, "updatedReplicas": 1, "availableReplicas": 1}))?));
        assert!(!rolled_out(&deployment(&json!({"observedGeneration": 2,
            "replicas": 1, "updatedReplicas": 1, "availableReplicas": 0}))?));
        assert!(!rolled_out(&deployment(&json!({"observedGeneration": 2,
            "replicas": 2, "updatedReplicas": 1, "availableReplicas": 1}))?));
        assert!(!rolled_out(&deployment(&json!({}))?));
        Ok(())
    }

    #[test]
    fn every_rendered_kind_has_an_api() -> TestResult {
        let rt = tokio::runtime::Builder::new_current_thread().build()?;
        let _guard = rt.enter();
        let config = Config::new("https://127.0.0.1:6443".parse()?);
        install_crypto_provider();
        let client = Client::try_from(config)?;
        for (api_version, kind, namespaced) in [
            ("v1", "Namespace", false),
            ("v1", "ServiceAccount", true),
            ("rbac.authorization.k8s.io/v1", "Role", true),
            ("rbac.authorization.k8s.io/v1", "RoleBinding", true),
            ("v1", "ConfigMap", true),
            ("v1", "Secret", true),
            ("apps/v1", "Deployment", true),
        ] {
            let mut object = json!({"apiVersion": api_version, "kind": kind,
                "metadata": {"name": "n"}});
            if namespaced {
                object["metadata"]["namespace"] = json!("ns");
            }
            let (api, name) = object_api(&client, &object)?;
            assert_eq!(name, "n");
            let expected = if namespaced { "/namespaces/ns/" } else { "/" };
            assert!(
                api.resource_url().contains(expected),
                "{}",
                api.resource_url()
            );
        }
        assert!(
            object_api(
                &client,
                &json!({"apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": "n"}})
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn random_keys_are_32_fresh_bytes() -> TestResult {
        assert_ne!(random_key()?, random_key()?);
        Ok(())
    }
}
