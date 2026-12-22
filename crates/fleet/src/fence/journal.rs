use super::{
    Binding, Cluster, Drain, DrainReceipt, Error, Frozen, Kind, Member, Operation, Permit, Plan,
    Policy, Projection, Publication, RETIREMENT_PURPOSE, Request, Result, Signed, Snapshot, State,
    Target, label, require, uid,
};
use crate::{
    projection::{PROJECTION_KEY, TTL_SECONDS},
    sha256,
};
use compiler_core::digest;
use std::collections::BTreeMap;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub(super) fn timely(issued: i64, expires: i64, now: i64) -> Result<()> {
    require(
        issued > 0 && issued <= now && now < expires && expires - issued <= 90,
        "expired or invalid profile authorization",
    )
}

fn sample_deadline(snapshot: &Snapshot) -> Result<i64> {
    let observed = OffsetDateTime::parse(&snapshot.observation.observed_at, &Rfc3339)
        .map_err(|_| Error::Invalid("invalid profile observation time"))?
        .unix_timestamp();
    Ok(snapshot
        .captured_at
        .saturating_add(TTL_SECONDS)
        .min(observed.saturating_add(300)))
}

impl State {
    pub(super) fn new(policy: &Policy) -> Self {
        let cluster = &policy.cluster;
        Self {
            epoch: cluster.epoch,
            profile_revision: cluster.profile_revision,
            profile_digest: cluster.profile_digest.clone(),
            captured_at: 0,
            sample_until: 0,
            targets: BTreeMap::new(),
            retired: BTreeMap::new(),
            used_uids: std::collections::BTreeSet::new(),
            frozen: None,
            incident: None,
        }
    }

    pub(super) fn cluster(&self, policy: &Policy) -> Cluster {
        Cluster {
            epoch: self.epoch,
            profile_revision: self.profile_revision,
            profile_digest: self.profile_digest.clone(),
            ..policy.cluster.clone()
        }
    }

    fn available(&self) -> Result<()> {
        require(
            self.incident.is_none() && self.frozen.is_none(),
            "profile frozen or under recovery",
        )
    }

    fn target(&self, id: &str) -> Result<&Target> {
        self.targets
            .get(id)
            .ok_or(Error::Invalid("target not enrolled"))
    }

    fn entry(&mut self, id: &str) -> Result<&mut Target> {
        self.targets
            .get_mut(id)
            .ok_or(Error::Invalid("target not enrolled"))
    }

    /// Reconstruct the current binding from the independently enrolled identity.
    ///
    /// # Errors
    /// Rejects unknown and retired target names.
    pub fn binding(&self, policy: &Policy, id: &str) -> Result<Binding> {
        let m = &self.target(id)?.member;
        Ok(Binding {
            target: id.to_owned(),
            cluster_binding: policy.cluster_binding.clone(),
            domain: m.domain.clone(),
            namespace: m.namespace.clone(),
            namespace_uid: m.namespace_uid.clone(),
            source_uid: policy.cluster.source_uid.clone(),
            projection_uid: m.projection_uid.clone(),
            epoch: self.epoch,
            profile_digest: self.profile_digest.clone(),
            publisher_key: policy.cluster.publisher_key.clone(),
            valid_until: m.valid_until,
        })
    }

    pub(super) fn admit(&self, policy: &Policy, binding: &Binding, now: i64) -> Result<&Target> {
        self.available()?;
        let target = self.target(&binding.target)?;
        require(
            &self.binding(policy, &binding.target)? == binding
                && !target.replaced
                && self.sample_until > now
                && target.projection_until > now
                && target.member.valid_until.is_none_or(|until| until > now),
            "profile or projection stale, replaced or mismatched",
        )?;
        Ok(target)
    }

    pub(super) fn writer(
        &self,
        policy: &Policy,
        binding: &Binding,
        generation: u64,
        plan_digest: &str,
        now: i64,
    ) -> Result<()> {
        let target = self.admit(policy, binding, now)?;
        let expected = Plan {
            generation,
            plan_digest: plan_digest.to_owned(),
            binding_digest: digest(binding)?,
        };
        require(
            target.pending.is_none()
                && target.active.as_ref() == Some(&expected)
                && target.approved.as_ref() == Some(&expected),
            "inactive or superseded profile writer",
        )
    }

    fn enroll(&mut self, policy: &Policy, id: &str, member: &Member, now: i64) -> Result<()> {
        self.available()?;
        let previous = self.retired.get(id);
        require(
            label(id)
                && label(&member.namespace)
                && label(&member.domain)
                && uid(&member.namespace_uid)
                && uid(&member.projection_uid)
                && member.namespace != policy.cluster.control_namespace
                && member.lifecycle > 0
                && member.valid_until.is_none_or(|t| t > now)
                && !self.targets.contains_key(id)
                && (previous.is_some()
                    || self.targets.len() + self.retired.len() < usize::from(policy.max_targets))
                && previous.is_none_or(|old| member.lifecycle > old.lifecycle)
                && self.targets.values().all(|t| {
                    t.member.domain != member.domain && t.member.namespace != member.namespace
                })
                && member.namespace_uid != member.projection_uid
                && !self.used_uids.contains(&member.namespace_uid)
                && !self.used_uids.contains(&member.projection_uid),
            "invalid, overlapping or stale enrollment",
        )?;
        self.used_uids.insert(member.namespace_uid.clone());
        self.used_uids.insert(member.projection_uid.clone());
        self.retired.remove(id);
        self.targets.insert(
            id.to_owned(),
            Target {
                member: member.clone(),
                projected_at: 0,
                projection_until: 0,
                replaced: false,
                approved: None,
                active: None,
                pending: None,
            },
        );
        Ok(())
    }

    fn refresh(&mut self, policy: &Policy, signed: &Signed<Snapshot>, now: i64) -> Result<()> {
        Snapshot::verified(signed, &policy.cluster_binding, &self.cluster(policy), now)?;
        let sample = &signed.payload;
        let until = sample_deadline(sample)?;
        require(
            sample.captured_at >= self.captured_at && now < until,
            "stale cluster sample",
        )?;
        self.captured_at = sample.captured_at;
        self.sample_until = until;
        Ok(())
    }

    fn project(
        &mut self,
        policy: &Policy,
        id: &str,
        namespace_uid: &str,
        object_uid: &str,
        signed: &Signed<Projection>,
        now: i64,
    ) -> Result<()> {
        let binding = self.binding(policy, id)?;
        let raw =
            serde_json::to_string(signed).map_err(|_| Error::Invalid("invalid projection"))?;
        let projection = Projection::verify(
            &binding,
            object_uid,
            &BTreeMap::from([(PROJECTION_KEY.into(), raw)]),
            now,
        )?;
        let snapshot = &projection.snapshot;
        snapshot
            .profile
            .validate(&policy.cluster_binding, &self.cluster(policy))?;
        let target = self.entry(id)?;
        let until = projection.expires_at.min(sample_deadline(snapshot)?);
        require(
            !target.replaced
                && namespace_uid == binding.namespace_uid
                && snapshot.kube_system_uid == policy.cluster.kube_system_uid
                && snapshot.captured_at >= target.projected_at
                && now < until,
            "invalid projection identity or freshness",
        )?;
        target.projected_at = snapshot.captured_at;
        target.projection_until = until;
        Ok(())
    }

    fn approve(&mut self, policy: &Policy, id: &str, plan: &Plan, now: i64) -> Result<()> {
        let binding = self.binding(policy, id)?;
        let target = self.admit(policy, &binding, now)?;
        require(
            target.pending.is_none()
                && plan.generation > 0
                && sha256(&plan.plan_digest)
                && plan.binding_digest == digest(&binding)?
                && target
                    .approved
                    .as_ref()
                    .is_none_or(|old| plan.generation > old.generation),
            "invalid plan or non-increasing generation",
        )?;
        self.entry(id)?.approved = Some(plan.clone());
        Ok(())
    }

    fn reserve(&mut self, policy: &Policy, id: &str, permit: Permit, now: i64) -> Result<()> {
        let binding = self.binding(policy, id)?;
        let target = self.admit(policy, &binding, now)?;
        let current = target.active.as_ref() == Some(&permit.plan);
        require(
            target.pending.is_none()
                && target.approved.as_ref() == Some(&permit.plan)
                && permit.plan.binding_digest == digest(&binding)?
                && current == (permit.kind == Kind::Write)
                && sha256(&permit.operation_digest),
            "invalid reservation or conflicting profile transition",
        )?;
        self.entry(id)?.pending = Some(permit);
        Ok(())
    }

    fn check_drain(&self, policy: &Policy, id: &str, proof: &Drain) -> Result<()> {
        require(
            proof.fenced
                && proof.in_flight == 0
                && sha256(&proof.evidence_digest)
                && proof.binding_digest == digest(&self.binding(policy, id)?)?,
            "incomplete or mismatched drain certificate",
        )
    }

    fn freeze(&mut self, publication: &Publication, now: i64) -> Result<()> {
        self.available()?;
        require(
            uid(&publication.id)
                && publication.next_revision > self.profile_revision
                && sha256(&publication.next_digest)
                && publication.next_digest != self.profile_digest
                && self.epoch < u64::MAX,
            "invalid stable publication",
        )?;
        self.frozen = Some(Frozen {
            publication: publication.clone(),
            cohort: self.targets.keys().cloned().collect(),
            drains: BTreeMap::new(),
            drained_at: now,
        });
        Ok(())
    }

    pub(super) fn publication_ready(&self, id: &str, now: i64) -> Result<&Frozen> {
        require(self.incident.is_none(), "profile recovery pending")?;
        let frozen = self
            .frozen
            .as_ref()
            .ok_or(Error::Invalid("profile not frozen"))?;
        require(
            frozen.publication.id == id
                && self.targets.len() == frozen.cohort.len()
                && frozen.cohort.iter().all(|t| {
                    frozen
                        .drains
                        .get(t)
                        .is_some_and(|drain| drain.expires_at > now)
                        && self.targets.get(t).is_some_and(|m| m.pending.is_none())
                }),
            "missing profile-wide drain or competing publication",
        )?;
        Ok(frozen)
    }

    fn publish(
        &mut self,
        policy: &Policy,
        id: &str,
        snapshot: &Signed<Snapshot>,
        now: i64,
    ) -> Result<()> {
        let frozen = self.publication_ready(id, now)?;
        require(
            snapshot.payload.captured_at >= frozen.drained_at,
            "snapshot predates profile drain",
        )?;
        let change = frozen.publication.clone();
        self.epoch += 1;
        self.profile_revision = change.next_revision;
        self.profile_digest = change.next_digest;
        self.refresh(policy, snapshot, now)?;
        // The old writer and generation remain visible for recovery. Their
        // binding digest cannot authorize a write at the new epoch.
        for target in self.targets.values_mut() {
            target.projection_until = 0;
        }
        self.frozen = None;
        Ok(())
    }

    fn retire(
        &mut self,
        policy: &Policy,
        target: &str,
        close_digest: &str,
        certificate: &Signed<super::Retirement>,
        expected: &super::Head,
        now: i64,
    ) -> Result<()> {
        self.available()?;
        let proof = certificate.verify(RETIREMENT_PURPOSE, &policy.drain_key)?;
        timely(proof.issued_at, proof.expires_at, now)?;
        self.check_drain(policy, target, &proof.proof)?;
        let entry = self.target(target)?;
        require(
            proof.expected == *expected
                && proof.target == *target
                && proof.lifecycle == entry.member.lifecycle
                && sha256(close_digest)
                && entry.pending.is_none(),
            "stale lifecycle or active reservation",
        )?;
        self.retired.insert(target.to_owned(), entry.member.clone());
        self.targets.remove(target);
        Ok(())
    }

    fn finish(
        &mut self,
        policy: &Policy,
        target: &str,
        permit_id: &str,
        applied: bool,
        proof: &Drain,
    ) -> Result<()> {
        self.check_drain(policy, target, proof)?;
        let entry = self.entry(target)?;
        let pending = entry
            .pending
            .take()
            .ok_or(Error::Invalid("no reservation to finish"))?;
        require(*permit_id == pending.id, "wrong profile reservation")?;
        if applied && pending.kind == Kind::Activation {
            require(
                entry.active.is_none() || pending.predecessor.is_some(),
                "missing predecessor quiescence",
            )?;
            entry.active = Some(pending.plan);
        }
        Ok(())
    }

    fn quiesce(
        &mut self,
        policy: &Policy,
        target: &str,
        permit_id: &str,
        proof: &Drain,
        now: i64,
        expires_at: i64,
    ) -> Result<()> {
        self.check_drain(policy, target, proof)?;
        self.admit(policy, &self.binding(policy, target)?, now)?;
        let entry = self.entry(target)?;
        let permit = entry
            .pending
            .as_mut()
            .ok_or(Error::Invalid("missing activation"))?;
        require(
            entry.active.is_some()
                && permit.kind == Kind::Activation
                && permit.id == permit_id
                && permit.expires_at > now
                && permit
                    .predecessor
                    .as_ref()
                    .is_none_or(|p| p.expires_at <= now),
            "unexpected predecessor drain",
        )?;
        permit.predecessor = Some(DrainReceipt {
            evidence_digest: proof.evidence_digest.clone(),
            expires_at,
        });
        Ok(())
    }

    fn replace(&mut self, target: &str, lifecycle: u64) -> Result<()> {
        let entry = self.entry(target)?;
        require(
            lifecycle == entry.member.lifecycle,
            "stale projection replacement",
        )?;
        entry.replaced = true;
        entry.projection_until = 0;
        if let Some(frozen) = self.frozen.as_mut() {
            frozen.drains.remove(target);
        }
        Ok(())
    }

    fn pause(&mut self, incident: &str) -> Result<()> {
        require(uid(incident), "invalid recovery identifier")?;
        self.incident = Some(incident.into());
        if let Some(frozen) = self.frozen.as_mut() {
            frozen.drains.clear();
        }
        for entry in self.targets.values_mut() {
            if let Some(drain) = entry.pending.as_mut().and_then(|p| p.predecessor.as_mut()) {
                drain.expires_at = 0;
            }
        }
        Ok(())
    }

    fn drain(
        &mut self,
        policy: &Policy,
        target: &str,
        publication_id: &str,
        proof: &Drain,
        now: i64,
        expires_at: i64,
    ) -> Result<()> {
        self.check_drain(policy, target, proof)?;
        require(
            self.target(target)?.pending.is_none(),
            "reservation not drained",
        )?;
        let frozen = self
            .frozen
            .as_mut()
            .ok_or(Error::Invalid("profile not frozen"))?;
        require(
            frozen.publication.id == *publication_id
                && frozen.cohort.contains(target)
                && frozen
                    .drains
                    .get(target)
                    .is_none_or(|drain| drain.expires_at <= now),
            "duplicate or foreign profile drain",
        )?;
        frozen.drains.insert(
            target.to_owned(),
            DrainReceipt {
                evidence_digest: proof.evidence_digest.clone(),
                expires_at,
            },
        );
        frozen.drained_at = now;
        Ok(())
    }

    pub(super) fn apply(
        &mut self,
        policy: &Policy,
        request: &Request,
        id: &str,
        now: i64,
    ) -> Result<()> {
        let op = &request.operation;
        require(
            self.incident.is_none() || matches!(op, Operation::Resume { .. }),
            "profile recovery pending",
        )?;
        match op {
            Operation::Enroll { target, member } => self.enroll(policy, target, member, now)?,
            Operation::Retire {
                target,
                close_digest,
                certificate,
            } => self.retire(
                policy,
                target,
                close_digest,
                certificate,
                &request.expected,
                now,
            )?,
            Operation::Refresh { snapshot } => self.refresh(policy, snapshot, now)?,
            Operation::Suspend => self.sample_until = 0,
            Operation::Project {
                target,
                namespace_uid,
                object_uid,
                projection,
            } => self.project(policy, target, namespace_uid, object_uid, projection, now)?,
            Operation::Replace { target, lifecycle } => self.replace(target, *lifecycle)?,
            Operation::Approve { target, plan } => self.approve(policy, target, plan, now)?,
            Operation::Reserve {
                target,
                kind,
                plan,
                operation_digest,
            } => {
                self.reserve(
                    policy,
                    target,
                    Permit {
                        id: id.into(),
                        kind: *kind,
                        plan: plan.clone(),
                        operation_digest: operation_digest.clone(),
                        expires_at: request.expires_at,
                        predecessor: None,
                    },
                    now,
                )?;
            }
            Operation::Quiesce {
                target,
                permit_id,
                proof,
            } => {
                self.quiesce(policy, target, permit_id, proof, now, request.expires_at)?;
            }
            Operation::Finish {
                target,
                permit_id,
                applied,
                proof,
            } => self.finish(policy, target, permit_id, *applied, proof)?,
            Operation::Freeze { publication } => self.freeze(publication, now)?,
            Operation::Drain {
                target,
                publication_id,
                proof,
            } => self.drain(
                policy,
                target,
                publication_id,
                proof,
                now,
                request.expires_at,
            )?,
            Operation::Publish {
                publication_id,
                snapshot,
            } => self.publish(policy, publication_id, snapshot, now)?,
            Operation::Pause { incident } => self.pause(incident)?,
            Operation::Resume {
                incident,
                evidence_digest,
            } => {
                require(
                    self.incident.as_ref() == Some(incident) && sha256(evidence_digest),
                    "missing recovery evidence",
                )?;
                self.incident = None;
            }
        }
        Ok(())
    }
}
