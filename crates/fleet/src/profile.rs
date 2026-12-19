//! Cluster-owned facts. A single read supplies both immutable compile inputs
//! and an independently expiring sample. Only the former is part of the build.

use crate::{
    Error, Result, decode, hostname, label, require, sha256,
    signature::{Signed, Signer},
    uid,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub use compiler_core::PROFILE_NAME;
pub const SNAPSHOT_PURPOSE: &str = "apsides.dev/environment-snapshot/v1";
const MAX_PROFILE_BYTES: usize = 32 * 1024;
const MAX_AGE: i64 = 300;
const CLOCK_SKEW: i64 = 15;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Cluster {
    pub endpoint: String,
    pub ca_sha256: String,
    pub kube_system_uid: String,
    pub control_namespace: String,
    pub source_uid: String,
    pub profile_revision: u64,
    pub profile_digest: String,
    pub epoch: u64,
    pub publisher_key: String,
    pub dns_suffix: String,
    pub ingress_classes: Vec<String>,
    pub tls_profiles: Vec<String>,
    pub max_replicas: u32,
}

/// Platform policy and credentials are never read from a profile.
impl Cluster {
    /// # Errors
    /// Rejects invalid identities and ambiguous endpoints before establishing a connection.
    pub fn validate(&self) -> Result<()> {
        let url = url::Url::parse(&self.endpoint)
            .map_err(|_| Error::Invalid("invalid cluster endpoint"))?;
        require(
            url.scheme() == "https"
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none()
                && url.as_str() == format!("{}/", self.endpoint)
                && sha256(&self.ca_sha256),
            "expected a pinned canonical HTTPS origin and CA digest",
        )?;
        require(
            crate::signature::public_key(&self.publisher_key).is_ok()
                && uid(&self.kube_system_uid)
                && uid(&self.source_uid)
                && label(&self.control_namespace)
                && self.profile_revision > 0
                && sha256(&self.profile_digest)
                && self.epoch > 0,
            "cluster identity or profile pin invalid",
        )?;
        require(
            hostname(&self.dns_suffix)
                && names(&self.ingress_classes)
                && names(&self.tls_profiles)
                && (1..=10_000).contains(&self.max_replicas),
            "invalid cluster routing or scaling ceiling",
        )
    }
}

fn names(values: &[String]) -> bool {
    (1..=64).contains(&values.len())
        && values.iter().all(|s| label(s))
        && values.iter().collect::<BTreeSet<_>>().len() == values.len()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Profile {
    pub schema_version: u32,
    pub profile_revision: u64,
    pub cluster_binding: String,
    pub region: String,
    pub routing: Routing,
    pub scaling: Scaling,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Routing {
    pub dns_zone: String,
    pub ingress_classes: Vec<String>,
    pub default_class: String,
    pub tls_profile: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Scaling {
    pub mode: ScalingMode,
    pub min: u32,
    pub default: u32,
    pub max: u32,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ScalingMode {
    Fixed,
    Autoscaled,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Observation {
    pub profile_revision: u64,
    pub observed_at: String,
    pub nodes_total: u32,
    pub nodes_ready_schedulable: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Snapshot {
    pub source_uid: String,
    pub resource_version: String,
    pub kube_system_uid: String,
    pub captured_at: i64,
    pub epoch: u64,
    pub profile: Profile,
    pub observation: Observation,
}

/// Live diagnostic data. Never include node counts or sample age in build identity.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Telemetry {
    pub epoch: u64,
    pub profile_revision: u64,
    pub capture_age_seconds: i64,
    pub observation_age_seconds: i64,
    pub valid_until: i64,
    pub nodes_total: u32,
    pub nodes_ready_schedulable: u32,
}

/// Raw observation made by a trusted reader.
///
/// The caller must authenticate the API server, read the pinned namespace
/// and object by name and reject deletion or binary data before calling.
pub struct Read<'a> {
    pub source_uid: &'a str,
    pub resource_version: &'a str,
    pub kube_system_uid: &'a str,
    pub data: &'a BTreeMap<String, String>,
}

impl Profile {
    /// Check local facts against the platform's independent limits.
    ///
    /// # Errors
    /// Rejects incompatible readers, substituted fields and unexpected changes.
    pub fn validate(&self, binding: &str, policy: &Cluster) -> Result<()> {
        policy.validate()?;
        require(
            self.schema_version == 1
                && self.cluster_binding == binding
                && label(binding)
                && label(&self.region),
            "profile schema, region or cluster binding invalid",
        )?;
        let r = &self.routing;
        require(
            hostname(&r.dns_zone)
                && (r.dns_zone == policy.dns_suffix
                    || r.dns_zone.ends_with(&format!(".{}", policy.dns_suffix))),
            "profile routing.dnsZone outside permitted suffix",
        )?;
        require(
            names(&r.ingress_classes)
                && r.ingress_classes.contains(&r.default_class)
                && r.ingress_classes
                    .iter()
                    .all(|name| policy.ingress_classes.contains(name))
                && policy.tls_profiles.contains(&r.tls_profile),
            "profile routing class or TLS profile unsupported",
        )?;
        let s = &self.scaling;
        require(
            0 < s.min && s.min <= s.default && s.default <= s.max && s.max <= policy.max_replicas,
            "profile scaling limits invalid",
        )?;
        require(
            self.profile_revision == policy.profile_revision
                && compiler_core::digest(self)? == policy.profile_digest,
            "profile revision or digest changed: require new approval",
        )
    }
}

pub(crate) fn fresh(at: i64, now: i64) -> bool {
    at > 0 && (now.saturating_sub(MAX_AGE)..=now.saturating_add(CLOCK_SKEW)).contains(&at)
}

impl Snapshot {
    /// # Errors
    /// Rejects unknown, missing or inconsistent facts and expired measurements.
    pub fn capture(
        read: &Read<'_>,
        binding: &str,
        policy: &Cluster,
        signer: &Signer,
        now: i64,
    ) -> Result<Signed<Self>> {
        require(
            policy.publisher_key == signer.public_key(),
            "untrusted collector key",
        )?;
        let snapshot = Self::observed(read, binding, policy, now)?;
        signer.sign(SNAPSHOT_PURPOSE, snapshot)
    }

    /// Validate an observed or proposed `ConfigMap` without issuing a signature.
    ///
    /// # Errors
    /// Rejects unexpected keys, wrong identity, stale observations and bad pins.
    pub fn observed(read: &Read<'_>, binding: &str, policy: &Cluster, now: i64) -> Result<Self> {
        require(
            read.data.len() == 2,
            "expected only profile.json and observations.json",
        )?;
        let field = |name| read.data.get(name).ok_or(Error::Document(name));
        let snapshot = Self {
            source_uid: read.source_uid.into(),
            resource_version: read.resource_version.into(),
            kube_system_uid: read.kube_system_uid.into(),
            captured_at: now,
            epoch: policy.epoch,
            profile: decode(field("profile.json")?, MAX_PROFILE_BYTES, "profile.json")?,
            observation: decode(
                field("observations.json")?,
                MAX_PROFILE_BYTES,
                "observations.json",
            )?,
        };
        snapshot.validate(binding, policy, now)?;
        Ok(snapshot)
    }

    fn validate(&self, binding: &str, policy: &Cluster, now: i64) -> Result<()> {
        self.profile.validate(binding, policy)?;
        require(
            self.source_uid == policy.source_uid
                && self.kube_system_uid == policy.kube_system_uid
                && self.epoch == policy.epoch
                && !self.resource_version.is_empty()
                && self.resource_version.len() <= 256,
            "profile object replaced or cluster identity changed",
        )?;
        self.validate_evidence(now)
    }

    fn observed_at(&self) -> Result<OffsetDateTime> {
        OffsetDateTime::parse(&self.observation.observed_at, &Rfc3339)
            .map_err(|_| Error::Invalid("invalid observations.observedAt"))
    }

    pub(crate) fn evidence_valid_until(&self) -> Result<i64> {
        // The verifier samples integral Unix seconds and accepts age == MAX_AGE.
        // Floor the observation instant before taking the first excluded second.
        let earliest = self.observed_at()?.unix_timestamp().min(self.captured_at);
        Ok(earliest.saturating_add(MAX_AGE + 1))
    }

    pub(crate) fn validate_evidence(&self, now: i64) -> Result<()> {
        let o = &self.observation;
        require(
            o.profile_revision == self.profile.profile_revision
                && o.nodes_ready_schedulable <= o.nodes_total,
            "inconsistent capacity observation",
        )?;
        let observed = self.observed_at()?.unix_timestamp_nanos();
        let timely = |clock: i64| {
            let delta = i128::from(clock) * 1_000_000_000 - observed;
            (-i128::from(CLOCK_SKEW) * 1_000_000_000..=i128::from(MAX_AGE) * 1_000_000_000)
                .contains(&delta)
        };
        require(
            timely(self.captured_at) && timely(now) && fresh(self.captured_at, now),
            "stale or future cluster evidence",
        )
    }

    /// Expose only current, policy-bound capacity diagnostics.
    ///
    /// # Errors
    /// Rejects a stale observation, changed identity, signature or policy.
    pub fn telemetry(
        signed: &Signed<Self>,
        binding: &str,
        policy: &Cluster,
        now: i64,
    ) -> Result<Telemetry> {
        Self::verified(signed, binding, policy, now)?;
        let sample = &signed.payload;
        Ok(Telemetry {
            epoch: sample.epoch,
            profile_revision: sample.profile.profile_revision,
            capture_age_seconds: now.saturating_sub(sample.captured_at),
            observation_age_seconds: now.saturating_sub(sample.observed_at()?.unix_timestamp()),
            valid_until: sample.evidence_valid_until()?,
            nodes_total: sample.observation.nodes_total,
            nodes_ready_schedulable: sample.observation.nodes_ready_schedulable,
        })
    }

    /// Authenticate before exposing the stable profile to the resolver.
    ///
    /// # Errors
    /// Rejects signature, policy, identity and freshness mismatches.
    pub fn verified<'a>(
        signed: &'a Signed<Self>,
        binding: &str,
        policy: &Cluster,
        now: i64,
    ) -> Result<&'a Profile> {
        let snapshot = signed.verify(SNAPSHOT_PURPOSE, &policy.publisher_key)?;
        snapshot.validate(binding, policy, now)?;
        Ok(&snapshot.profile)
    }
}
