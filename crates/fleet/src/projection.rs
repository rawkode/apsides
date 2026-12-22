//! Verified, namespace-local safety evidence. The compiled binding fixes both
//! the publisher and the expected object UID. No value here becomes desired state.
use crate::{
    Error, Result,
    catalog::{Binding, Platform},
    decode,
    profile::{Read, Snapshot},
    require,
    signature::{Signed, Signer},
};
use compiler_core::digest;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const PROJECTION_PURPOSE: &str = "apsides.dev/environment-projection/v1";
pub const PROJECTION_KEY: &str = "projection.json";
pub const TTL_SECONDS: i64 = 90;

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Projection {
    pub binding: Binding,
    pub snapshot: Snapshot,
    pub expires_at: i64,
}

impl Projection {
    /// Exclusive deadline in Unix seconds for a previously verified projection.
    /// A capture cannot renew the freshness of the underlying telemetry.
    /// # Errors
    /// Returns an error when the observation timestamp is invalid.
    pub fn valid_until(&self) -> Result<i64> {
        Ok(self.expires_at.min(self.snapshot.evidence_valid_until()?))
    }

    /// The publisher reads only its protected enrollment and a verified
    /// canonical observation. A stale capture cannot acquire a fresh lifetime.
    ///
    /// # Errors
    /// Fails on expired preview, identity drift or invalid credentials.
    pub fn issue(
        platform: &Platform,
        id: &str,
        signed: &Signed<Snapshot>,
        publisher: &Signer,
        now: i64,
    ) -> Result<Signed<Self>> {
        platform.validate(now)?;
        let binding = platform.binding(id)?;
        let cluster = platform
            .clusters
            .get(&binding.cluster_binding)
            .ok_or(Error::Invalid("missing cluster enrollment"))?;
        Snapshot::verified(signed, &binding.cluster_binding, cluster, now)?;
        require(
            binding.publisher_key == publisher.public_key(),
            "untrusted projection publisher",
        )?;
        let expires_at = signed
            .payload
            .captured_at
            .saturating_add(TTL_SECONDS)
            .min(signed.payload.evidence_valid_until()?)
            .min(binding.valid_until.unwrap_or(i64::MAX));
        require(now < expires_at, "expired source capture")?;
        publisher.sign(
            PROJECTION_PURPOSE,
            Self {
                binding,
                snapshot: signed.payload.clone(),
                expires_at,
            },
        )
    }

    /// Recheck the last canonical read *after* blocking network work. An
    /// authenticated but delayed projection must not be reported as current.
    ///
    /// # Errors
    /// Rejects any change in the source contents, identity, version or freshness.
    pub fn check_source(&self, read: &Read<'_>, now: i64) -> Result<()> {
        let s = &self.snapshot;
        let field = |name| read.data.get(name).ok_or(Error::Document(name));
        require(
            now < self.expires_at
                && read.data.len() == 2
                && read.source_uid == s.source_uid
                && read.kube_system_uid == s.kube_system_uid
                && read.resource_version == s.resource_version
                && decode::<crate::profile::Profile>(
                    field("profile.json")?,
                    32 * 1024,
                    "profile.json",
                )? == s.profile
                && decode::<crate::profile::Observation>(
                    field("observations.json")?,
                    32 * 1024,
                    "observations.json",
                )? == s.observation,
            "projection expired or lags the canonical observation",
        )?;
        s.validate_evidence(now)
    }

    /// The caller obtains a live named v1 `ConfigMap` from the authenticated
    /// API in the pinned namespace. Never use a watch cache as authorization.
    ///
    /// # Errors
    /// Rejects stale evidence, substitutions, additional fields and unapproved epochs.
    pub fn verify(
        binding: &Binding,
        uid: &str,
        data: &BTreeMap<String, String>,
        now: i64,
    ) -> Result<Self> {
        require(
            uid == binding.projection_uid && data.len() == 1,
            "unexpected projection object",
        )?;
        let raw = data
            .get(PROJECTION_KEY)
            .ok_or(Error::Invalid("missing projection"))?;
        let signed: Signed<Self> = decode(raw, 96 * 1024, PROJECTION_KEY)?;
        let value = signed.verify(PROJECTION_PURPOSE, &binding.publisher_key)?;
        let snapshot = &value.snapshot;
        require(
            &value.binding == binding
                && snapshot.source_uid == binding.source_uid
                && snapshot.profile.cluster_binding == binding.cluster_binding
                && snapshot.epoch == binding.epoch
                && digest(&snapshot.profile)? == binding.profile_digest,
            "profile projection differs from approved binding",
        )?;
        require(
            snapshot.captured_at < value.expires_at
                && value.expires_at > now
                && value.expires_at <= snapshot.captured_at.saturating_add(TTL_SECONDS)
                && binding
                    .valid_until
                    .is_none_or(|until| value.expires_at <= until),
            "expired or invalid projection lifetime",
        )?;
        snapshot.validate_evidence(now)?;
        Ok(signed.payload)
    }
}
