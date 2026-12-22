//! Last-mile enforcement of a witnessed profile epoch. The API server
//! supplies the authenticated principal. Only the protected enrollment
//! directory may supply a writer, release, profile or transport identity.
mod signals;
mod transport;
mod workload;

use super::{discovery, document, now};
use crate::{Result, cli::fleet::Reader};
use fleet::{
    fence::{Fence, Policy},
    profile::PROFILE_NAME,
    waves::Subject,
};
use k8s_openapi::api::core::v1::ConfigMap;
use kube::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    path::{Path, PathBuf},
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Settings {
    listen: SocketAddr,
    certificate: PathBuf,
    private_key: PathBuf,
    client_ca: PathBuf,
    cluster_ca: PathBuf,
    token_file: PathBuf,
    fence_policy: PathBuf,
    fence_database: PathBuf,
    /// Approved per-namespace writer files can be atomically rotated.
    writers: BTreeMap<String, PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cutover_account_uid: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Writer {
    subject: Subject,
    service_account_uid: String,
    ir: PathBuf,
    resolution: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    signals: Option<signals::Enrollment>,
}

struct Admission {
    config: Settings,
    policy: Policy,
}

fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing admission field".into())
}

fn principal(request: &Value, namespace: &str, name: &str, uid: &str) -> Result<()> {
    let user = &request["userInfo"];
    if field(user, "username")? != format!("system:serviceaccount:{namespace}:{name}")
        || field(user, "uid")? != uid
    {
        return Err("principal not enrolled".into());
    }
    Ok(())
}

impl Admission {
    fn fence(&self) -> Result<Fence> {
        Ok(Fence::open_read_only(
            &self.config.fence_database,
            self.policy.clone(),
        )?)
    }

    fn reader(&self) -> Result<Client> {
        let params = Reader {
            platform: self.config.fence_policy.clone(),
            cluster: self.policy.cluster_binding.clone(),
            ca: self.config.cluster_ca.clone(),
            token_file: self.config.token_file.clone(),
        };
        Ok(Client::try_from(discovery::authenticated_config(
            &self.policy.cluster,
            &params,
        )?)?)
    }

    async fn authorize(&self, request: &Value) -> Result<()> {
        let ns = field(request, "namespace")?;
        let name = field(request, "name")?;
        let operation = field(request, "operation")?;
        let obj = &request["object"];
        if !matches!(operation, "CREATE" | "UPDATE")
            || !matches!(
                request.get("subResource").and_then(Value::as_str),
                None | Some("")
            )
            || field(&obj["metadata"], "name")? != name
            || field(&obj["metadata"], "namespace")? != ns
            || !obj["metadata"]["deletionTimestamp"].is_null()
            || !obj["metadata"]["ownerReferences"].is_null()
            || !obj["metadata"]["finalizers"].is_null()
        {
            return Err("unsupported operation or ownership".into());
        }
        let kind = field(obj, "kind")?;
        let (group, resource, version) = match kind {
            "ConfigMap" => ("", "configmaps", "v1"),
            "Service" => ("", "services", "v1"),
            "Deployment" => ("apps", "deployments", "apps/v1"),
            _ => return Err("unsupported managed kind".into()),
        };
        if request["resource"]["group"] != group
            || request["resource"]["version"] != "v1"
            || request["resource"]["resource"] != resource
            || request["kind"]["group"] != group
            || request["kind"]["kind"] != kind
            || request["kind"]["version"] != "v1"
            || obj["apiVersion"] != version
        {
            return Err("resource kind mismatch".into());
        }
        if operation == "UPDATE" {
            let old = &request["oldObject"]["metadata"];
            let current = &obj["metadata"];
            for key in ["namespace", "name", "uid", "resourceVersion"] {
                if field(old, key)? != field(current, key)? {
                    return Err("identity precondition changed".into());
                }
            }
        }
        if ns == self.policy.cluster.control_namespace {
            if operation != "UPDATE" || kind != "ConfigMap" || name != PROFILE_NAME {
                return Err("not a profile change".into());
            }
            self.publish(request).await
        } else {
            self.writer(request, ns, kind, name).await
        }
    }

    async fn publish(&self, request: &Value) -> Result<()> {
        let cluster = &self.policy.cluster;
        let uid = self
            .config
            .cutover_account_uid
            .as_deref()
            .ok_or("publication disabled")?;
        principal(request, &cluster.control_namespace, "profile-cutover", uid)?;
        let old: ConfigMap = serde_json::from_value(request["oldObject"].clone())?;
        let next: ConfigMap = serde_json::from_value(request["object"].clone())?;
        let live = discovery::observe(&self.reader()?, cluster).await?;
        if old.metadata.uid != live.metadata.uid
            || old.metadata.resource_version != live.metadata.resource_version
            || old.data != live.data
        {
            return Err("canonical source changed".into());
        }
        self.fence()?.check_source_update_live(
            &discovery::read(&old, &cluster.kube_system_uid)?,
            &discovery::read(&next, &cluster.kube_system_uid)?,
        )?;
        Ok(())
    }

    async fn writer(&self, request: &Value, ns: &str, kind: &str, name: &str) -> Result<()> {
        let path = self
            .config
            .writers
            .get(ns)
            .ok_or("unknown workload namespace")?;
        let writer: Writer = document(path, "protected writer")?;
        let client = self.reader()?;
        let binding = writer
            .check(request, &self.policy, ns, kind, name, &client)
            .await?;
        let projection = discovery::pinned_projection(&client, &binding).await?;
        let source = discovery::observe(&client, &self.policy.cluster).await?;
        let read = discovery::read(&source, &self.policy.cluster.kube_system_uid)?;
        let verified = discovery::verify_projection(&projection, &binding)?;
        self.fence()?.check_writer_live(
            &binding,
            writer.subject.revision,
            &compiler_core::digest(&writer.subject)?,
        )?;
        verified.check_source(&read, now()?)?;
        Ok(())
    }
}

pub(super) async fn run(path: &Path) -> Result<()> {
    platform::install_rustls_ring_provider()?;
    let config: Settings = document(path, "admission settings")?;
    let policy: Policy = document(&config.fence_policy, "admission policy")?;
    if config.writers.is_empty()
        || config.writers.len() > usize::from(policy.max_targets)
        || config
            .writers
            .contains_key(&policy.cluster.control_namespace)
    {
        return Err("invalid admission enrollment".into());
    }
    let admission = Admission { config, policy };
    admission.fence()?;
    admission.reader()?;
    transport::serve(admission).await
}
