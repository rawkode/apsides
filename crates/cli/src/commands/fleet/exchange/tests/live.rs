//! Exercise the production provider transport and cluster client against
//! an isolated kube-apiserver. Input arrives by pipe from the local harness.
use super::{Provider, Reply, now};
use crate::{Result, commands::fleet::discovery};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use fleet::profile::{Cluster, PROFILE_NAME, Profile};
use k8s_openapi::api::core::v1::ConfigMap;
use kube::{Api, Client, api::PostParams};
use ring::{
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair as _},
};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use std::io::{Read as _, Write as _};
use tempfile::NamedTempFile;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    endpoint: String,
    ca: String,
    system_uid: String,
    source_uid: String,
    profile: Profile,
    credential: String,
}

#[tokio::test]
#[ignore = "requires examples/fleet/exchange/test_live.py with an isolated API server"]
async fn read_only_profile() -> Result<()> {
    let input: Fixture = serde_json::from_reader(std::io::stdin().lock().take(64 * 1024))
        .map_err(|_| "invalid local test setup")?;
    let url = url::Url::parse(&input.endpoint)?;
    if url.host_str() != Some("127.0.0.1") || url.port().is_none() {
        return Err("test requires a local ephemeral API server".into());
    }
    let mut ca = NamedTempFile::new()?;
    ca.write_all(input.ca.as_bytes())?;
    let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| "key generation")?;
    let key = Ed25519KeyPair::from_pkcs8(key.as_ref()).map_err(|_| "key encoding")?;
    let cluster = Cluster {
        endpoint: input.endpoint,
        ca_sha256: format!("sha256:{:x}", Sha256::digest(input.ca.as_bytes())),
        kube_system_uid: input.system_uid,
        control_namespace: "shop-staging".into(),
        source_uid: input.source_uid,
        profile_revision: 1,
        profile_digest: compiler_core::digest(&input.profile)?,
        epoch: 1,
        publisher_key: STANDARD.encode(key.public_key()),
        dns_suffix: "lab.invalid".into(),
        ingress_classes: vec!["internal".into()],
        tls_profiles: vec!["local".into()],
        max_replicas: 6,
    };
    let server = Provider::start(Reply::Grant, input.credential).await?;
    let grant = server.exchange().await?;
    assert_eq!(grant.scope.purpose, "verify");
    assert_eq!(grant.scope.namespace, cluster.control_namespace);
    assert_eq!(grant.scope.cluster_binding, input.profile.cluster_binding);
    assert!(grant.expires_at > u64::try_from(now()?)?);
    platform::install_rustls_ring_provider()?;
    let config = discovery::config_for(&cluster, ca.path(), grant.bearer())?;
    let client = Client::try_from(config).map_err(|_| "invalid API client")?;
    let cm = discovery::observe(&client, &cluster).await?;
    let current = discovery::read(&cm, &cluster.kube_system_uid)?;
    assert_eq!(current.source_uid, cluster.source_uid);
    let profile: Profile = fleet::decode(
        current
            .data
            .get("profile.json")
            .ok_or("missing test profile")?,
        32 * 1024,
        "profile",
    )?;
    assert_eq!(profile, input.profile);
    let api = Api::<ConfigMap>::namespaced(client, &grant.scope.namespace);
    assert!(matches!(api.get("private").await, Err(kube::Error::Api(e)) if e.code == 403));
    let params = PostParams {
        dry_run: true,
        ..PostParams::default()
    };
    assert!(
        matches!(api.replace(PROFILE_NAME, &params, &cm).await, Err(kube::Error::Api(e)) if e.code == 403)
    );
    Ok(())
}
