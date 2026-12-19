//! Short-lived scheduling risk evidence for a single activation.
//!
//! The trusted collector must reserve non-workload costs
//! (controller, daemonsets, init overhead) and account for all pending work.

use crate::{
    Error, Result, label,
    profile::{Cluster, Snapshot},
    require, sha256,
    signature::{Signed, Signer},
    waves::Ticket,
};
use compiler_core::{CompiledPlan, digest};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

pub const PURPOSE: &str = "apsides.dev/placement/v1";
const MAX_AGE: i64 = 120;
const MAX_NODES: usize = 4096;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Resources {
    pub cpu_milli: u32,
    pub memory_mi: u32,
    pub pods: u32,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Headroom {
    pub remaining: Resources,
    pub pending: Resources,
}

impl Headroom {
    fn slots(self, cost: Resources) -> u32 {
        let (free, queued) = (self.remaining, self.pending);
        [
            free.cpu_milli.saturating_sub(queued.cpu_milli) / cost.cpu_milli,
            free.memory_mi.saturating_sub(queued.memory_mi) / cost.memory_mi,
            free.pods.saturating_sub(queued.pods),
        ]
        .into_iter()
        .min()
        .unwrap_or(0)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Node {
    /// A per-sample pseudonym, not a hostname.
    pub id: String,
    pub zone: String,
    pub ready_schedulable: bool,
    pub blocking_taint: bool,
    pub eligible: bool,
    pub resources: Headroom,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Sample {
    pub schema_version: u32,
    pub ticket_digest: String,
    pub snapshot_digest: String,
    pub source_version: String,
    pub observation_digest: String,
    pub observed_at: i64,
    pub expires_at: i64,
    pub min_zones: u32,
    pub nodes: Vec<Node>,
    /// Lower bound on both requests and limits headroom. Charge pod limits.
    pub quota: Headroom,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Hold {
    InsufficientSlots,
    InsufficientZones,
    InsufficientQuota,
}

/// No node name, zone identity, raw sample or credentials in public diagnostics.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Assessment {
    pub ticket_digest: String,
    evidence_digest: String,
    valid_until: i64,
    pub replicas: u32,
    pub surge: u32,
    pub requests_per_pod: Resources,
    pub limits_per_pod: Resources,
    pub eligible_slots: u64,
    pub eligible_zones: usize,
    pub min_zones: u32,
    pub quota_slots: u32,
    holds: Vec<Hold>,
    #[serde(skip)]
    observed_at: i64,
    #[serde(skip)]
    source_version: String,
    #[serde(skip)]
    observation_digest: String,
}

#[derive(Debug, Clone, Copy)]
struct Demand {
    replicas: u32,
    requests: Resources,
    limits: Resources,
}

fn quantity(value: &Value, suffix: &str) -> Result<u32> {
    let text = value.as_str().and_then(|s| s.strip_suffix(suffix));
    text.filter(|s| !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|n| *n > 0)
        .ok_or(Error::Invalid(
            "placement requires positive integer m CPU and Mi memory quantities",
        ))
}

fn resources(value: &Value) -> Result<Resources> {
    require(
        value.as_object().is_some_and(|v| v.len() == 2),
        "placement requires explicit CPU and memory only",
    )?;
    Ok(Resources {
        cpu_milli: quantity(&value["cpu"], "m")?,
        memory_mi: quantity(&value["memory"], "Mi")?,
        pods: 1,
    })
}

impl Demand {
    // This profile deliberately supports only the fleet compiler's single
    // container and Kubernetes' default 25% rolling strategy.
    fn parse(spec: &Value) -> Result<Self> {
        let pods = &spec["template"]["spec"];
        let containers = pods["containers"]
            .as_array()
            .filter(|v| v.len() == 1)
            .ok_or(Error::Invalid("unsupported placement container set"))?;
        require(
            spec.get("strategy").is_none()
                && pods.as_object().is_some_and(|p| {
                    p.keys().all(|k| {
                        matches!(
                            k.as_str(),
                            "containers" | "automountServiceAccountToken" | "securityContext"
                        )
                    })
                }),
            "unsupported placement strategy or pod settings",
        )?;
        let budget = &containers[0]["resources"];
        require(
            budget.as_object().is_some_and(|v| v.len() == 2),
            "missing or unsupported placement resource specification",
        )?;
        let requests = resources(&budget["requests"])?;
        let limits = resources(&budget["limits"])?;
        require(
            requests.cpu_milli <= limits.cpu_milli && requests.memory_mi <= limits.memory_mi,
            "placement requests exceed limits",
        )?;
        let replicas = spec["replicas"]
            .as_u64()
            .filter(|n| (1..=10_000).contains(n))
            .and_then(|n| u32::try_from(n).ok())
            .ok_or(Error::Invalid("invalid placement replica count"))?;
        Ok(Self {
            replicas,
            requests,
            limits,
        })
    }
}

impl Sample {
    /// Authenticate collector measurements. Signing a negative observation
    /// preserves the reason for a hold. It never authorizes an activation.
    ///
    /// # Errors
    /// Rejects invalid measurements or mismatched publisher, cluster and ticket.
    pub fn attest(
        self,
        ticket: &Ticket,
        cluster_binding: &str,
        cluster: &Cluster,
        source: &Signed<Snapshot>,
        signer: &Signer,
        now: i64,
    ) -> Result<Signed<Self>> {
        require(
            signer.public_key() == cluster.publisher_key,
            "untrusted placement collector",
        )?;
        Snapshot::verified(source, cluster_binding, cluster, now)?;
        self.validate(ticket, source, now)?;
        signer.sign(PURPOSE, self)
    }

    fn validate(&self, ticket: &Ticket, source: &Signed<Snapshot>, now: i64) -> Result<()> {
        let snapshot = &source.payload;
        require(
            self.schema_version == 1
                && self.nodes.len() <= MAX_NODES
                && usize::try_from(snapshot.observation.nodes_total).ok() == Some(self.nodes.len())
                && self.min_zones > 0
                && self.min_zones <= 10_000
                && self.ticket_digest == digest(ticket)?
                && self.snapshot_digest == digest(source)?
                && self.source_version == snapshot.resource_version
                && self.observation_digest == digest(&snapshot.observation)?,
            "placement evidence does not match ticket, plan or snapshot",
        )?;
        require(
            self.observed_at >= ticket.issued_at
                && self.observed_at >= snapshot.captured_at
                && self.observed_at > 0
                && self.observed_at <= now
                && now < self.expires_at
                && self.expires_at <= self.observed_at.saturating_add(MAX_AGE),
            "expired or invalid placement evidence",
        )?;
        snapshot.validate_evidence(now)?;
        let mut ids = BTreeSet::new();
        let mut ready = 0_u32;
        for node in &self.nodes {
            require(
                sha256(&node.id) && ids.insert(&node.id) && label(&node.zone),
                "invalid or repeated placement node",
            )?;
            if node.ready_schedulable {
                ready += 1;
            }
        }
        require(
            ready == snapshot.observation.nodes_ready_schedulable,
            "placement readiness differs from cluster sample",
        )
    }

    fn assess(
        &self,
        demand: Demand,
        snapshot: &Snapshot,
        evidence_digest: String,
    ) -> Result<Assessment> {
        let mut zones = BTreeSet::new();
        let mut slots = 0_u64;
        for node in &self.nodes {
            if node.ready_schedulable && !node.blocking_taint && node.eligible {
                let fit = node.resources.slots(demand.requests);
                if fit > 0 {
                    slots += u64::from(fit);
                    zones.insert(&node.zone);
                }
            }
        }
        // Reserve a full replacement plus maxSurge without credit for reclaiming
        // the old rollout. This intentionally overestimates incremental demand.
        let surge = demand.replicas.div_ceil(4);
        let needed = demand.replicas + surge;
        let quota_slots = self.quota.slots(demand.limits);
        let mut holds = Vec::new();
        if slots < u64::from(needed) {
            holds.push(Hold::InsufficientSlots);
        }
        if zones.len()
            < usize::try_from(self.min_zones).map_err(|_| Error::Invalid("invalid topology"))?
        {
            holds.push(Hold::InsufficientZones);
        }
        if quota_slots < needed {
            holds.push(Hold::InsufficientQuota);
        }
        Ok(Assessment {
            ticket_digest: self.ticket_digest.clone(),
            evidence_digest,
            valid_until: self.expires_at.min(snapshot.evidence_valid_until()?),
            replicas: demand.replicas,
            surge,
            requests_per_pod: demand.requests,
            limits_per_pod: demand.limits,
            eligible_slots: slots,
            eligible_zones: zones.len(),
            min_zones: self.min_zones,
            quota_slots,
            holds,
            observed_at: self.observed_at,
            source_version: self.source_version.clone(),
            observation_digest: self.observation_digest.clone(),
        })
    }

    /// Assess a verified delivery ticket, its approved fleet plan and a fresh
    /// independently verified source snapshot. A clear result is a necessary
    /// precondition only. Kubernetes scheduling and rollout probes remain required.
    /// # Errors
    /// Rejects unsupported requests, stale evidence or mismatched commitments.
    pub fn verify(
        signed: &Signed<Self>,
        ticket: &Ticket,
        plan: &CompiledPlan,
        cluster: &Cluster,
        source: &Signed<Snapshot>,
        now: i64,
    ) -> Result<Assessment> {
        Snapshot::verified(source, &plan.ir.domain.cluster_binding, cluster, now)?;
        let snapshot = &source.payload;
        let sample = signed.verify(PURPOSE, &cluster.publisher_key)?;
        require(
            ticket.subject.release.ir_digest == plan.ir_digest,
            "placement ticket and release differ",
        )?;
        sample.validate(ticket, source, now)?;
        let mut deployments = plan.ir.resources.iter().filter(|r| r.kind == "Deployment");
        let resource = deployments
            .next()
            .ok_or(Error::Invalid("missing placement workload"))?;
        require(deployments.next().is_none(), "ambiguous placement workload")?;
        let demand = Demand::parse(&resource.desired["spec"])?;
        sample.assess(demand, snapshot, digest(signed)?)
    }
}

impl Assessment {
    /// Canonical digest of the authenticated placement envelope.
    #[must_use]
    pub fn evidence_digest(&self) -> &str {
        &self.evidence_digest
    }

    /// Earliest exclusive sample deadline, in Unix seconds.
    #[must_use]
    pub const fn valid_until(&self) -> i64 {
        self.valid_until
    }

    /// Check the protected admission file again after blocking work. Never
    /// adopt a different report mid-activation.
    /// # Errors
    /// A changed file or elapsed validity window requires another preflight.
    pub fn check_current(&self, current: &Signed<Sample>, now: i64) -> Result<()> {
        require(
            self.observed_at <= now
                && now < self.valid_until
                && digest(current)? == self.evidence_digest,
            "placement evidence expired or changed",
        )
    }

    /// # Errors
    /// Deny activation when any resource or policy constraint is unsatisfied.
    pub fn allow(&self) -> Result<()> {
        require(self.holds.is_empty(), "placement preflight held activation")
    }

    /// Recheck after blocking reads using the currently verified projection.
    /// # Errors
    /// Rejects a hold, changed source, expired report or invalid clock.
    pub fn require_fit(&self, live: &Snapshot, now: i64) -> Result<()> {
        self.allow()?;
        require(
            self.observed_at <= now
                && now < self.valid_until
                && self.source_version == live.resource_version
                && self.observation_digest == digest(&live.observation)?,
            "placement evidence expired or changed",
        )?;
        live.validate_evidence(now)
    }
}

#[cfg(test)]
mod tests;
