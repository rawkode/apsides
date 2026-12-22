use fleet::{
    profile::{Cluster, Profile, Read, Snapshot},
    signature::{Signed, Signer},
};
use ring::{rand::SystemRandom, signature::Ed25519KeyPair};
use std::collections::BTreeMap;

pub type Test<T = ()> = Result<T, Box<dyn std::error::Error>>;
pub const NOW: i64 = 1_767_355_200; // 2026-01-02T12:00:00Z

pub fn signer() -> Test<Signer> {
    let bytes = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
        .map_err(|_| "unable to generate temporary fixture key")?;
    Ok(Signer::from_pkcs8(bytes.as_ref())?)
}

pub struct Fixture {
    pub key: Signer,
    pub cluster: Cluster,
    pub data: BTreeMap<String, String>,
}

impl Fixture {
    pub fn new(id: &str) -> Test<Self> {
        let key = signer()?;
        let data = BTreeMap::from([
            (
                "profile.json".into(),
                serde_json::json!({
                    "schemaVersion":1, "profileRevision":17, "clusterBinding":id, "region":"eu",
                    "routing":{"dnsZone":format!("{id}.example.com"),"ingressClasses":["internal"],
                        "defaultClass":"internal","tlsProfile":"default"},
                    "scaling":{"mode":"fixed","min":1,"default":2,"max":6}
                })
                .to_string(),
            ),
            (
                "observations.json".into(),
                serde_json::json!({
                    "profileRevision":17, "observedAt":"2026-01-02T12:00:00Z",
                    "nodesTotal":5, "nodesReadySchedulable":4
                })
                .to_string(),
            ),
        ]);
        let profile: Profile = serde_json::from_str(data.get("profile.json").ok_or("fixture")?)?;
        let cluster = Cluster {
            endpoint: format!("https://{id}.api.example.com"),
            ca_sha256: format!("sha256:{}", "1".repeat(64)),
            kube_system_uid: format!("kube-{id}"),
            control_namespace: "apsides-system".into(),
            source_uid: format!("profile-{id}"),
            profile_revision: 17,
            epoch: 1,
            profile_digest: compiler_core::digest(&profile)?,
            publisher_key: key.public_key(),
            dns_suffix: "example.com".into(),
            ingress_classes: vec!["internal".into()],
            tls_profiles: vec!["default".into()],
            max_replicas: 8,
        };
        Ok(Self { key, cluster, data })
    }

    pub fn snapshot(&self, id: &str) -> fleet::Result<Signed<Snapshot>> {
        Snapshot::capture(
            &Read {
                source_uid: &self.cluster.source_uid,
                kube_system_uid: &self.cluster.kube_system_uid,
                resource_version: "opaque/version",
                data: &self.data,
            },
            id,
            &self.cluster,
            &self.key,
            NOW,
        )
    }
}
