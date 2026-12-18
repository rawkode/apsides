//! Reader identity and API endpoint originate outside the source closure.
use super::{bytes, document, now};
use crate::{Result, cli::fleet::Reader};
use fleet::{
    catalog::Platform,
    profile::{Cluster, PROFILE_NAME, Profile, Read, Snapshot},
    signature::{Signed, Signer},
};
use k8s_openapi::api::core::v1::{ConfigMap, Namespace};
use kube::{Api, Client, Config};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::{path::Path, time::Duration};

fn read<'a>(cm: &'a ConfigMap, system_uid: &'a str) -> Result<Read<'a>> {
    if cm.metadata.deletion_timestamp.is_some()
        || cm.binary_data.is_some()
        || cm.metadata.name.as_deref() != Some(PROFILE_NAME)
    {
        return Err("expected live apsides-environment ConfigMap without binary data".into());
    }
    Ok(Read {
        source_uid: cm.metadata.uid.as_deref().ok_or("missing profile UID")?,
        resource_version: cm
            .metadata
            .resource_version
            .as_deref()
            .ok_or("missing resource version")?,
        kube_system_uid: system_uid,
        data: cm.data.as_ref().ok_or("missing profile data")?,
    })
}

pub(super) fn inspect(path: &Path) -> Result<Value> {
    let raw = bytes(path, 1024 * 1024)?;
    let value = compiler_core::parse_bounded(std::str::from_utf8(&raw)?, 1024 * 1024, "ConfigMap")?;
    if value["apiVersion"] != "v1" || value["kind"] != "ConfigMap" {
        return Err("expected a v1 ConfigMap".into());
    }
    let cm: ConfigMap = serde_json::from_value(value).map_err(|_| "invalid ConfigMap")?;
    let obj = read(&cm, "")?;
    let profile: Profile = fleet::decode(
        obj.data.get("profile.json").ok_or("missing profile.json")?,
        32 * 1024,
        "profile.json",
    )?;
    Ok(
        json!({"trusted":false,"sourceUid":obj.source_uid,"profileRevision":profile.profile_revision,
        "profileDigest":compiler_core::digest(&profile)?}),
    )
}

fn authenticated_config(policy: &Cluster, reader: &Reader) -> Result<Config> {
    policy.validate()?;
    let pem_bytes = bytes(&reader.ca, 64 * 1024)?;
    if format!("sha256:{:x}", Sha256::digest(&pem_bytes)) != policy.ca_sha256 {
        return Err("cluster CA differs from protected enrollment".into());
    }
    let pem = pem::parse(&pem_bytes).map_err(|_| "invalid CA certificate")?;
    if pem.tag() != "CERTIFICATE" {
        return Err("expected a single PEM CA certificate".into());
    }
    let token = String::from_utf8(bytes(&reader.token_file, 32 * 1024)?)
        .map_err(|_| "invalid token file")?;
    let token = token.trim_end_matches(['\r', '\n']);
    if token.is_empty() || !token.bytes().all(|c| c.is_ascii_graphic()) {
        return Err("invalid credential format".into());
    }
    let mut config = Config::new(policy.endpoint.parse()?);
    config.root_cert = Some(vec![pem.into_contents()]);
    config.auth_info.token = Some(token.to_owned().into());
    config.default_retry = false;
    config.connect_timeout = Some(Duration::from_secs(10));
    config.read_timeout = Some(Duration::from_secs(20));
    config.write_timeout = Some(Duration::from_secs(20));
    Ok(config)
}

pub(super) async fn observe(client: &Client, policy: &Cluster) -> Result<ConfigMap> {
    let namespace = Api::<Namespace>::all(client.clone())
        .get("kube-system")
        .await
        .map_err(|_| "cannot verify kube-system identity")?;
    if namespace.metadata.uid.as_ref() != Some(&policy.kube_system_uid)
        || namespace.metadata.deletion_timestamp.is_some()
    {
        return Err("cluster identity differs from enrollment".into());
    }
    let cm = Api::<ConfigMap>::namespaced(client.clone(), &policy.control_namespace)
        .get(PROFILE_NAME)
        .await
        .map_err(|_| "cannot read platform profile")?;
    if cm.metadata.namespace.as_ref() != Some(&policy.control_namespace) {
        return Err("profile namespace mismatch".into());
    }
    Ok(cm)
}

pub(super) async fn capture(reader: &Reader, key: &Path) -> Result<Signed<Snapshot>> {
    let platform: Platform = document(&reader.platform, "platform")?;
    platform.validate(now()?)?;
    let policy = platform
        .clusters
        .get(&reader.cluster)
        .ok_or("cluster not enrolled")?;
    platform::install_rustls_ring_provider()?;
    let client = Client::try_from(authenticated_config(policy, reader)?)
        .map_err(|_| "could not initialize pinned discovery client")?;
    let cm = observe(&client, policy).await?;
    let signer = Signer::from_pkcs8(&bytes(key, 4096)?)?;
    Ok(Snapshot::capture(
        &read(&cm, &policy.kube_system_uid)?,
        &reader.cluster,
        policy,
        &signer,
        now()?,
    )?)
}
