//! Resolve the complete frozen release graph.
//!
//! A catalog can request changes
//! inside its enrollment. It cannot pick a cluster, an authority or a new
//! production path by omitting a target or by changing a branch name.

use crate::{
    Error, Result, label,
    profile::{Cluster, Profile, ScalingMode, Snapshot},
    require, sha256,
    signature::Signed,
    uid,
};
use compiler_core::digest;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub type Snapshots = BTreeMap<String, Signed<Snapshot>>;

/// Stage order is fixed and shared with promotion admission. Previews are
/// independent and never contribute production evidence.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Stage {
    Qa,
    Staging,
    PreProduction,
    Production,
    Preview,
}

impl Stage {
    #[must_use]
    pub const fn predecessor(self) -> Option<Self> {
        match self {
            Self::Qa | Self::Preview => None,
            Self::Staging => Some(Self::Qa),
            Self::PreProduction => Some(Self::Staging),
            Self::Production => Some(Self::PreProduction),
        }
    }
}

/// Protected configuration. Load separately from all author inputs.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Platform {
    pub schema_version: u32,
    pub repository: String,
    pub application: String,
    pub clusters: BTreeMap<String, Cluster>,
    pub targets: BTreeMap<String, Enrollment>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Enrollment {
    pub stage: Stage,
    pub cluster_binding: String,
    pub namespace: String,
    pub namespace_uid: String,
    pub projection_uid: String,
    pub domain: String,
    pub policy_ref: String,
    pub dns_label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<Preview>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Preview {
    pub pull_request: u64,
    pub lifecycle: u64,
    pub head: String,
    pub image: String,
    pub expires_at: i64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Catalog {
    pub schema_version: u32,
    pub application: String,
    pub image: String,
    pub sources: BTreeMap<String, Source>,
    pub defaults: Settings,
    pub environments: BTreeMap<Stage, Settings>,
    pub targets: BTreeMap<String, Settings>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Source {
    pub repository: String,
    pub revision: String,
    pub lock_digest: String,
    pub path: String,
}

/// The first supported overlay intentionally has a single overrideable field.
/// Missing means inherit. Null, unknown keys and runtime patches are rejected.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Settings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replicas: Option<u32>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Resolution {
    pub catalog_digest: String,
    pub platform_digest: String,
    pub candidate_digest: String,
    pub sources: BTreeMap<String, Source>,
    pub targets: BTreeMap<String, Resolved>,
}

/// Review context is deliberately distinct from the stable input compiled
/// into each domain. A peer's profile change must not roll this target.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Resolved {
    pub candidate_digest: String,
    pub stage: Stage,
    pub requires: Vec<String>,
    pub replica_sources: BTreeMap<String, u32>,
    pub replica_origin: String,
    pub input: Target,
    pub input_digest: String,
    pub route: Route,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<Preview>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Route {
    pub hostname: String,
    pub ingress_class: String,
    pub tls_profile: String,
    pub service: String,
    pub namespace: String,
    pub port: u16,
}

/// Exactly the values the offline TypeScript program can consume.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Target {
    pub id: String,
    pub application: String,
    pub image: String,
    pub cluster_binding: String,
    pub domain: String,
    pub namespace: String,
    pub control_namespace: String,
    pub policy_ref: String,
    pub region: String,
    pub hostname: String,
    pub ingress_class: String,
    pub tls_profile: String,
    pub replicas: u32,
    pub profile: Binding,
}

/// Pinned by the approved compiled generation, outside the workload's control.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Binding {
    pub target: String,
    pub cluster_binding: String,
    pub domain: String,
    pub namespace: String,
    pub namespace_uid: String,
    pub source_uid: String,
    pub projection_uid: String,
    pub epoch: u64,
    pub profile_digest: String,
    pub publisher_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_until: Option<i64>,
}

fn candidate(
    image: &str,
    sources: &BTreeMap<String, Source>,
    preview: Option<&Preview>,
) -> Result<String> {
    let app = sources
        .get("application")
        .ok_or(Error::Invalid("missing application source"))?;
    if let Some(pr) = preview {
        require(pr.image == image, "preview image changed")?;
        digest(&(
            "preview",
            &app.repository,
            pr.pull_request,
            pr.lifecycle,
            &pr.head,
            image,
            sources,
        ))
        .map_err(Into::into)
    } else {
        digest(&(image, sources)).map_err(Into::into)
    }
}

impl Resolution {
    /// Re-derive identities even in the unprivileged compiler. Authenticating
    /// this whole graph requires separate trusted re-resolution at admission.
    ///
    /// # Errors
    /// Rejects an edited input, revision vector or candidate digest.
    pub fn checked_target(&self, id: &str) -> Result<&Resolved> {
        let t = self
            .targets
            .get(id)
            .ok_or(Error::Invalid("unknown target"))?;
        require(
            t.input.id == id
                && t.input_digest == digest(&t.input)?
                && t.input.profile.target == id
                && t.input.profile.valid_until == t.preview.as_ref().map(|p| p.expires_at)
                && (t.stage == Stage::Preview) == t.preview.is_some()
                && t.candidate_digest
                    == candidate(&t.input.image, &self.sources, t.preview.as_ref())?
                && (t.stage == Stage::Preview || t.candidate_digest == self.candidate_digest),
            "target differs from frozen input or candidate",
        )?;
        Ok(t)
    }
}

fn repository(s: &str) -> bool {
    let Some((owner, name)) = s.split_once('/') else {
        return false;
    };
    label(owner)
        && !name.is_empty()
        && name.len() <= 100
        && !matches!(name, "." | "..")
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

fn revision(s: &str) -> bool {
    s.len() == 40
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn image(s: &str) -> bool {
    let Some((path, hash)) = s.split_once('@') else {
        return false;
    };
    path.len() <= 255
        && path.contains('/')
        && path.split('/').all(|part| {
            !part.is_empty()
                && part.as_bytes()[0].is_ascii_alphanumeric()
                && part
                    .as_bytes()
                    .last()
                    .is_some_and(u8::is_ascii_alphanumeric)
                && !["..", ".-", "-.", "._", "_.", "_-", "-_", "___"]
                    .iter()
                    .any(|bad| part.contains(bad))
                && part.bytes().all(|c| {
                    c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'-' | b'_')
                })
        })
        && sha256(hash)
}

impl Preview {
    /// The issuer assigns a new lifecycle on reopen, even with the same head.
    ///
    /// # Errors
    /// Rejects invalid PR metadata and overlong identifiers. Never truncate
    /// externally supplied strings into a shared namespace.
    pub fn name(&self, repository_id: &str, app: &str) -> Result<String> {
        require(
            repository(repository_id)
                && label(app)
                && self.pull_request > 0
                && self.lifecycle > 0
                && revision(&self.head)
                && image(&self.image),
            "invalid preview identity, revision or image",
        )?;
        let hash = digest(&(repository_id, self.pull_request, self.lifecycle))?;
        let name = format!("{app}-pr-{}-{}", self.pull_request, &hash[7..19]);
        require(label(&name), "preview identity too long")?;
        Ok(name)
    }
}

impl Platform {
    /// Reconstruct the trusted binding without consulting an application or a plan.
    ///
    /// # Errors
    /// Fails for an unknown target or cluster. Call validate before using a platform.
    pub fn binding(&self, id: &str) -> Result<Binding> {
        let e = self
            .targets
            .get(id)
            .ok_or(Error::Invalid("target not enrolled"))?;
        let c = self
            .clusters
            .get(&e.cluster_binding)
            .ok_or(Error::Invalid("cluster not enrolled"))?;
        Ok(Binding {
            target: id.into(),
            cluster_binding: e.cluster_binding.clone(),
            domain: e.domain.clone(),
            namespace: e.namespace.clone(),
            namespace_uid: e.namespace_uid.clone(),
            source_uid: c.source_uid.clone(),
            projection_uid: e.projection_uid.clone(),
            epoch: c.epoch,
            profile_digest: c.profile_digest.clone(),
            publisher_key: c.publisher_key.clone(),
            valid_until: e.preview.as_ref().map(|v| v.expires_at),
        })
    }

    /// # Errors
    /// Rejects ambiguous enrollment, overlapping writers or unsafe reuse of a preview.
    pub fn validate(&self, now: i64) -> Result<()> {
        require(
            self.schema_version == 1
                && label(&self.application)
                && repository(&self.repository)
                && (1..=1024).contains(&self.targets.len())
                && (1..=256).contains(&self.clusters.len()),
            "invalid platform schema, application or fleet size",
        )?;
        let mut identities = BTreeSet::new();
        let mut endpoints = BTreeSet::new();
        for (name, cluster) in &self.clusters {
            cluster.validate()?;
            require(
                label(name)
                    && identities.insert(&cluster.kube_system_uid)
                    && endpoints.insert(&cluster.endpoint),
                "duplicate or invalid cluster binding",
            )?;
        }
        let mut namespaces = BTreeSet::new();
        let mut live_uids = BTreeSet::new();
        let mut domains = BTreeSet::new();
        let mut stages = BTreeSet::new();
        let mut previews = BTreeSet::new();
        for (id, e) in &self.targets {
            let c = self
                .clusters
                .get(&e.cluster_binding)
                .ok_or(Error::Invalid("cluster not enrolled"))?;
            require(
                label(id)
                    && label(&e.domain)
                    && e.domain.len() <= 40
                    && label(&e.namespace)
                    && label(&e.dns_label)
                    && uid(&e.namespace_uid)
                    && uid(&e.projection_uid)
                    && repository(&e.policy_ref)
                    && e.namespace != c.control_namespace
                    && !matches!(
                        e.namespace.as_str(),
                        "default" | "kube-system" | "kube-public" | "kube-node-lease"
                    )
                    && live_uids.insert((&e.cluster_binding, &e.namespace_uid))
                    && live_uids.insert((&e.cluster_binding, &e.projection_uid))
                    && e.projection_uid != c.source_uid
                    && e.namespace_uid != c.kube_system_uid
                    && namespaces.insert((&e.cluster_binding, &e.namespace))
                    && domains.insert((&e.cluster_binding, &e.domain)),
                "invalid or overlapping domain enrollment",
            )?;
            if let Some(pr) = &e.preview {
                let name = pr.name(&self.repository, &self.application)?;
                require(
                    e.stage == Stage::Preview
                        && e.namespace == name
                        && e.domain == name
                        && e.dns_label == name
                        && now < pr.expires_at
                        && previews.insert(pr.pull_request),
                    "expired, shared or mismatched preview identity",
                )?;
            } else {
                require(e.stage != Stage::Preview, "preview needs a bound PR")?;
                stages.insert(e.stage);
            }
        }
        require(
            stages.is_empty() || stages.len() == 4,
            "release path requires QA, staging, pre-production and production",
        )
    }
}

impl Catalog {
    fn validate(&self, platform: &Platform) -> Result<()> {
        require(
            self.schema_version == 1
                && self.application == platform.application
                && image(&self.image)
                && self.targets.keys().eq(platform.targets.keys()),
            "target set or application identity mismatch",
        )?;
        require(
            self.environments
                .keys()
                .all(|stage| platform.targets.values().any(|e| e.stage == *stage)),
            "orphan environment override",
        )?;
        let mut paths = BTreeSet::new();
        require(
            (1..=128).contains(&self.sources.len())
                && self
                    .sources
                    .get("application")
                    .is_some_and(|s| s.repository == platform.repository),
            "missing application revision or repository mismatch",
        )?;
        for (id, s) in &self.sources {
            require(
                label(id)
                    && repository(&s.repository)
                    && revision(&s.revision)
                    && sha256(&s.lock_digest)
                    && s.path.len() <= 512
                    && s.path.split('/').all(|part| {
                        !matches!(part, "" | "." | "..")
                            && part.bytes().all(|b| {
                                b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')
                            })
                    })
                    && paths.insert((&s.repository, &s.path)),
                "ambiguous or mutable catalog source",
            )?;
        }
        Ok(())
    }

    /// Resolve against a complete independently supplied platform snapshot.
    /// No network or clock reads occur in the resolver.
    ///
    /// # Errors
    /// All selected targets must resolve with authenticated, current evidence,
    /// policy-constrained values, and distinct hosts.
    pub fn resolve(
        &self,
        platform: &Platform,
        snapshots: &Snapshots,
        now: i64,
    ) -> Result<Resolution> {
        platform.validate(now)?;
        self.validate(platform)?;
        require(
            snapshots.keys().eq(platform.clusters.keys()),
            "incomplete or unexpected cluster snapshots",
        )?;
        let profiles = platform
            .clusters
            .iter()
            .map(|(id, policy)| {
                let signed = snapshots
                    .get(id)
                    .ok_or(Error::Invalid("missing cluster snapshot"))?;
                Ok((id.as_str(), Snapshot::verified(signed, id, policy, now)?))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        let mut targets = BTreeMap::new();
        let mut hosts = BTreeSet::new();
        for (id, e) in &platform.targets {
            let profile = profiles
                .get(e.cluster_binding.as_str())
                .ok_or(Error::Invalid("unresolved profile"))?;
            let resolved = self.resolve_one(id, platform, e, profile)?;
            require(
                hosts.insert(resolved.route.hostname.clone()),
                "hostname collision",
            )?;
            targets.insert(id.clone(), resolved);
        }
        Ok(Resolution {
            catalog_digest: digest(self)?,
            platform_digest: digest(platform)?,
            candidate_digest: digest(&(&self.image, &self.sources))?,
            sources: self.sources.clone(),
            targets,
        })
    }

    fn resolve_one(
        &self,
        id: &str,
        p: &Platform,
        e: &Enrollment,
        profile: &Profile,
    ) -> Result<Resolved> {
        let c = p
            .clusters
            .get(&e.cluster_binding)
            .ok_or(Error::Invalid("cluster not enrolled"))?;
        let (replicas, replica_origin, replica_sources) = self.replicas(id, e.stage, profile)?;
        let hostname = format!("{}.{}", e.dns_label, profile.routing.dns_zone);
        require(hostname.len() <= 253, "ingress hostname exceeds DNS budget")?;
        let input = Target {
            id: id.into(),
            application: self.application.clone(),
            image: e
                .preview
                .as_ref()
                .map_or_else(|| self.image.clone(), |pr| pr.image.clone()),
            cluster_binding: e.cluster_binding.clone(),
            domain: e.domain.clone(),
            namespace: e.namespace.clone(),
            control_namespace: c.control_namespace.clone(),
            policy_ref: e.policy_ref.clone(),
            region: profile.region.clone(),
            hostname: hostname.clone(),
            ingress_class: profile.routing.default_class.clone(),
            tls_profile: profile.routing.tls_profile.clone(),
            replicas,
            profile: p.binding(id)?,
        };
        let route = Route {
            hostname,
            ingress_class: input.ingress_class.clone(),
            tls_profile: input.tls_profile.clone(),
            service: self.application.clone(),
            namespace: e.namespace.clone(),
            port: 80,
        };
        let requires = p
            .targets
            .iter()
            .filter(|(_, peer)| Some(peer.stage) == e.stage.predecessor())
            .map(|(key, _)| key.clone())
            .collect();
        // A PR consumes the protected controller source and a distinct untrusted
        // application revision. It cannot borrow the release candidate identity.
        let candidate_digest = candidate(&input.image, &self.sources, e.preview.as_ref())?;
        Ok(Resolved {
            candidate_digest,
            stage: e.stage,
            requires,
            replica_sources,
            replica_origin,
            input_digest: digest(&input)?,
            input,
            route,
            preview: e.preview.clone(),
        })
    }

    fn replicas(
        &self,
        id: &str,
        stage: Stage,
        profile: &Profile,
    ) -> Result<(u32, String, BTreeMap<String, u32>)> {
        let s = &profile.scaling;
        require(
            s.mode == ScalingMode::Fixed,
            "autoscaled targets require an external replica owner",
        )?;
        let mut value = s.default;
        let mut origin = "cluster";
        let mut sources = BTreeMap::from([("cluster".into(), s.default)]);
        for (key, settings) in [
            ("application", Some(&self.defaults)),
            ("environment", self.environments.get(&stage)),
            ("target", self.targets.get(id)),
        ] {
            if let Some(count) = settings.and_then(|v| v.replicas) {
                require(
                    (s.min..=s.max).contains(&count),
                    "replica override outside profile bounds",
                )?;
                value = count;
                origin = key;
                sources.insert(key.into(), value);
            }
        }
        Ok((value, origin.into(), sources))
    }
}
