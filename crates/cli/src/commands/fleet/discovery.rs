//! Reader identity and API endpoint originate outside the source closure.
use super::{bytes, document, now};
use crate::{
    Result,
    cli::fleet::{Collector, Reader},
};
use fleet::{
    catalog::Binding,
    catalog::Platform,
    placement::Sample,
    profile::{Cluster, PROFILE_NAME, Profile, Read, Snapshot},
    projection::{PROJECTION_KEY, Projection},
    signature::{Signed, Signer},
    waves::Ticket,
};
use k8s_openapi::api::core::v1::{ConfigMap, Namespace};
use kube::{Api, Client, Config};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::{path::Path, time::Duration};

pub(super) fn read<'a>(cm: &'a ConfigMap, system_uid: &'a str) -> Result<Read<'a>> {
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

/// The platform collector has no dependency on CI credentials, release
/// payloads or writable delivery journals. This path never contacts a cluster.
pub(super) fn attest_placement(args: &Collector) -> Result<Signed<Sample>> {
    let platform: Platform = document(&args.platform, "platform")?;
    let source = document(&args.snapshot, "signed cluster snapshot")?;
    let ticket: Ticket = document(&args.ticket, "delivery ticket")?;
    let sample: Sample = document(&args.sample, "placement sample")?;
    let signer = Signer::from_pkcs8(&bytes(&args.signing_key, 4096)?)?;
    let at = now()?;
    platform.validate(at)?;
    let binding = platform.binding(&args.target)?;
    if binding.cluster_binding != args.cluster || ticket.subject.target != args.target {
        return Err("wrong placement ticket or cluster".into());
    }
    let cluster = platform
        .clusters
        .get(&args.cluster)
        .ok_or("unknown placement cluster")?;
    Ok(sample.attest(&ticket, &args.cluster, cluster, &source, &signer, at)?)
}

pub(super) fn authenticated_config(policy: &Cluster, reader: &Reader) -> Result<Config> {
    let token = String::from_utf8(bytes(&reader.token_file, 32 * 1024)?)
        .map_err(|_| "invalid token file")?;
    let token = token.trim_end_matches(['\r', '\n']);
    config_for(policy, &reader.ca, token)
}

pub(super) fn config_for(policy: &Cluster, ca: &Path, token: &str) -> Result<Config> {
    policy.validate()?;
    let pem_bytes = bytes(ca, 64 * 1024)?;
    if format!("sha256:{:x}", Sha256::digest(&pem_bytes)) != policy.ca_sha256 {
        return Err("cluster CA differs from protected enrollment".into());
    }
    let pem = pem::parse(&pem_bytes).map_err(|_| "invalid CA certificate")?;
    if pem.tag() != "CERTIFICATE" {
        return Err("expected a single PEM CA certificate".into());
    }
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
    // First pin the responding cluster, then check effective permissions.
    // Only sign a fresh read after the access probes have completed.
    observe(&client, policy).await?;
    platform::check_fleet_access(&client, Some(&policy.control_namespace)).await?;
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

pub(super) async fn pinned_projection(client: &Client, b: &Binding) -> Result<ConfigMap> {
    let ns = Api::<Namespace>::all(client.clone())
        .get(&b.namespace)
        .await
        .map_err(|_| "cannot read target namespace")?;
    if ns.metadata.uid.as_ref() != Some(&b.namespace_uid)
        || ns.metadata.deletion_timestamp.is_some()
    {
        return Err("namespace has been replaced or is terminating".into());
    }
    let cm = Api::<ConfigMap>::namespaced(client.clone(), &b.namespace)
        .get(PROFILE_NAME)
        .await
        .map_err(|_| "cannot read target projection")?;
    if cm.metadata.namespace.as_ref() != Some(&b.namespace)
        || cm.metadata.name.as_deref() != Some(PROFILE_NAME)
        || cm.metadata.uid.as_ref() != Some(&b.projection_uid)
        || cm.metadata.deletion_timestamp.is_some()
        || cm
            .metadata
            .resource_version
            .as_deref()
            .is_none_or(str::is_empty)
        || cm.binary_data.is_some()
    {
        return Err("projection identity mismatch or missing version".into());
    }
    Ok(cm)
}

pub(super) fn verify_projection(cm: &ConfigMap, b: &Binding) -> Result<Projection> {
    Ok(Projection::verify(
        b,
        cm.metadata.uid.as_deref().ok_or("missing UID")?,
        cm.data.as_ref().ok_or("projection uninitialized")?,
        now()?,
    )?)
}

pub(super) async fn projection(reader: &Reader, target: &str, key: Option<&Path>) -> Result<Value> {
    let platform: Platform = document(&reader.platform, "platform")?;
    platform.validate(now()?)?;
    let b = platform.binding(target)?;
    if reader.cluster != b.cluster_binding {
        return Err("selected target belongs to another cluster".into());
    }
    let policy = platform
        .clusters
        .get(&reader.cluster)
        .ok_or("cluster not enrolled")?;
    platform::install_rustls_ring_provider()?;
    let client = Client::try_from(authenticated_config(policy, reader)?)
        .map_err(|_| "invalid projection client")?;
    // Read the destination first. If a newer publisher changes it while
    // collecting or signing, its resourceVersion prevents this write.
    let mut cm = pinned_projection(&client, &b).await?;
    let source = observe(&client, policy).await?;
    let original = read(&source, &policy.kube_system_uid)?;
    if let Some(key) = key {
        let signer = Signer::from_pkcs8(&bytes(key, 4096)?)?;
        let capture_result =
            Snapshot::capture(&original, &reader.cluster, policy, &signer, now()?)?;
        let envelope = Projection::issue(&platform, target, &capture_result, &signer, now()?)?;
        cm.data = Some(std::collections::BTreeMap::from([(
            PROJECTION_KEY.into(),
            serde_json::to_string(&envelope)?,
        )]));
        let api = Api::<ConfigMap>::namespaced(client.clone(), &b.namespace);
        api.replace(PROFILE_NAME, &kube::api::PostParams::default(), &cm)
            .await
            .map_err(|_| "projection update rejected or response lost. Re-read before retry")?;
        cm = pinned_projection(&client, &b).await?;
    }
    let projected = verify_projection(&cm, &b)?;
    // A telemetry-only update can be refreshed independently. Do not
    // report success if the canonical object moved during this command.
    let current = observe(&client, policy).await?;
    if current.metadata.resource_version.as_deref() != Some(original.resource_version)
        || current.metadata.uid.as_ref() != Some(&b.source_uid)
        || projected.snapshot.resource_version != original.resource_version
        || current.metadata.deletion_timestamp.is_some()
    {
        return Err("source changed or projection lags the canonical observation".into());
    }
    projected.check_source(&read(&current, &policy.kube_system_uid)?, now()?)?;
    Ok(json!({"target":target,"clusterBinding":b.cluster_binding,
        "profileDigest":b.profile_digest,"epoch":b.epoch,"expiresAt":projected.valid_until()?,
        "sourceVersion":projected.snapshot.resource_version,"projectionVersion":cm.metadata.resource_version,
        "nodesReadySchedulable": projected.snapshot.observation.nodes_ready_schedulable}))
}
