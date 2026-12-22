//! One pure transition function is shared by the live journal and trace tests.
use super::{
    Approval, Book, Command, DRAIN, Drain, Error, HEALTH, Health, PRODUCTION, Policy, Progress,
    RECEIPT, REVALIDATION, REVIEW, Receipt, Resolved, Result, Revalidation, Review, Signed, Stage,
    Ticket, digest, label, require, sha256, timely,
};

impl Progress {
    /// Keep observation identity separate from the deadline on a review or
    /// preview. Diagnostics expose field names only, including for failed probes.
    pub(super) fn differences(
        &self,
        h: &super::Health,
        current: &Resolved,
        revision: u64,
    ) -> Result<impl Iterator<Item = &'static str> + use<>> {
        let (active, subject, observed_at) = self.active()?;
        Ok([
            (
                "subject",
                h.subject != *subject || h.subject.revision != revision,
            ),
            ("observedAt", h.observed_at < observed_at),
            ("input", h.observed_input != current.input_digest),
            (
                "candidate",
                h.observed_candidate != current.candidate_digest,
            ),
            ("generation", h.observed_generation != active.generation),
            (
                "profile",
                h.observed_profile != current.input.profile.profile_digest,
            ),
            ("route", h.hostname != current.route.hostname),
            ("service", h.service_uid != active.service_uid),
        ]
        .into_iter()
        .filter_map(|(name, changed)| changed.then_some(name)))
    }

    fn active(&self) -> Result<(&Receipt, &super::Subject, i64)> {
        let receipt = self
            .committed
            .as_ref()
            .ok_or(Error::Invalid("health before activation"))?;
        Ok(self.revalidation.as_ref().map_or(
            (receipt, &receipt.ticket.subject, receipt.observed_at),
            |proof| (receipt, &proof.subject, proof.observed_at),
        ))
    }
}

impl Book {
    pub(super) fn current(&self, now: i64) -> Result<&Review> {
        let r = &self
            .review
            .as_ref()
            .ok_or(Error::Invalid("missing approved review"))?
            .payload;
        require(r.issued_at <= now && now < r.expires_at, "review expired")?;
        Ok(r)
    }

    fn apply_review(&mut self, policy: &Policy, signed: &Signed<Review>, now: i64) -> Result<()> {
        let r = signed.verify(REVIEW, &policy.review_key)?;
        let prior = self.review.as_ref().map_or(0, |s| s.payload.revision);
        require(
            r.revision == prior.saturating_add(1)
                && timely(r.issued_at, now, 3600)
                && now < r.expires_at
                && r.expires_at <= r.issued_at.saturating_add(86_400)
                && r.retain_until >= r.expires_at.saturating_add(policy.rollback_window_seconds),
            "stale, skipped or expired review or insufficient rollback retention",
        )?;
        r.verify_graph(policy)?;
        // Membership changes require explicit retirement in the independent
        // namespace lifecycle journal. Never discard outstanding reservations.
        self.check_interruptions(r)?;
        let mut keep = std::collections::BTreeMap::new();
        if let Some(old) = &self.review {
            let a = &old.payload;
            require(
                a.releases.keys().eq(r.releases.keys()),
                "membership change needs new enrollment",
            )?;
            for (id, previous) in &a.releases {
                let item = r
                    .releases
                    .get(id)
                    .ok_or(Error::Invalid("missing release"))?;
                let last = self
                    .progress
                    .get(id)
                    .ok_or(Error::Invalid("missing target progress"))?;
                let active = last.committed.as_ref().or(last.retained.as_ref());
                if let Some(receipt) = active
                    && item == previous
                {
                    require(
                        last.pending.is_none()
                            && last.recovered.is_none()
                            && last.drained_sequence.is_none()
                            && a.resolution.sources == r.resolution.sources
                            && a.resolution.checked_target(id)?
                                == r.resolution.checked_target(id)?,
                        "cannot retain a changed target or trust context",
                    )?;
                    keep.insert(id.clone(), digest(receipt)?);
                    continue;
                }
                let current = active
                    .or(last.recovered.as_ref())
                    .map(|c| &c.generation)
                    .or(previous.expected_generation.as_ref());
                require(
                    item.registry_uid == previous.registry_uid
                        && item.expected_generation.as_ref() == current
                        && last.recovered.as_ref().is_none_or(|seen| {
                            item.sequence > seen.ticket.subject.release.sequence
                        })
                        && last.drained_sequence.map_or_else(
                            || {
                                previous.sequence.checked_add(u64::from(active.is_some()))
                                    == Some(item.sequence)
                            },
                            |next| item.sequence == next,
                        ),
                    "registry, prior generation or new activation sequence mismatch",
                )?;
            }
        }
        require(
            keep == r.retained_receipts,
            "each retained generation needs exact review of its original receipt",
        )?;
        for id in r.releases.keys() {
            let status = self.progress.entry(id.clone()).or_default();
            status.drained_sequence = None;
            status.retained = if keep.contains_key(id) {
                status.committed.take().or_else(|| status.retained.take())
            } else {
                status.committed = None;
                None
            };
            status.revalidation = None;
            status.recovered = None;
            status.approval = None;
            status.health = None;
        }
        self.review = Some(signed.clone());
        Ok(())
    }

    fn predecessors(&self, entry: &Resolved, policy: &Policy, now: i64) -> Result<()> {
        for id in &entry.requires {
            self.verified(policy, id, now)?;
        }
        Ok(())
    }

    pub(super) fn verified(&self, policy: &Policy, id: &str, now: i64) -> Result<()> {
        let peer = self
            .progress
            .get(id)
            .ok_or(Error::Invalid("missing predecessor"))?;
        let review = self.current(now)?;
        let current = review.resolution.checked_target(id)?;
        require(
            current.preview.as_ref().is_none_or(|p| p.expires_at > now),
            "preview expired",
        )?;
        let h = peer
            .health
            .as_ref()
            .ok_or(Error::Invalid("no predecessor health"))?;
        require(
            h.healthy
                && timely(h.observed_at, now, policy.health_ttl_seconds)
                && h.expires_at > now
                && h.tls_valid_until > now
                && peer
                    .differences(h, current, review.revision)?
                    .next()
                    .is_none(),
            "predecessor evidence stale, unhealthy or for another target configuration",
        )
    }

    pub(super) fn predecessor_digest(&self, entry: &Resolved) -> Result<String> {
        let inputs = entry
            .requires
            .iter()
            .map(|id| {
                self.progress
                    .get(id)
                    .and_then(|p| p.health.as_ref())
                    .map(|health| (id, health))
                    .ok_or(Error::Invalid("missing verified predecessor"))
            })
            .collect::<Result<std::collections::BTreeMap<_, _>>>()?;
        Ok(digest(&inputs)?)
    }

    fn approve(&mut self, policy: &Policy, signed: &Signed<Approval>, now: i64) -> Result<()> {
        let a = signed.verify(PRODUCTION, &policy.production_key)?;
        let review = self.current(now)?;
        let target = &a.subject.target;
        let entry = review.resolution.checked_target(target)?;
        require(
            entry.stage == Stage::Production
                && a.subject == review.subject(target)?
                && a.issued_at >= review.issued_at
                && timely(a.issued_at, now, 300)
                && a.expires_at > now
                && a.expires_at <= a.issued_at.saturating_add(3600)
                && a.expires_at <= review.expires_at,
            "invalid production authorization",
        )?;
        self.predecessors(entry, policy, now)?;
        require(
            a.predecessor_digest == self.predecessor_digest(entry)?
                && entry.requires.iter().all(|id| {
                    self.progress
                        .get(id)
                        .and_then(|p| p.health.as_ref())
                        .is_some_and(|h| h.observed_at <= a.issued_at)
                }),
            "production approval predates or differs from verification",
        )?;
        let status = self.status_mut(target)?;
        require(
            status.committed.is_none()
                && status
                    .approval
                    .as_ref()
                    .is_none_or(|old| old.issued_at < a.issued_at),
            "duplicate or stale production approval",
        )?;
        status.approval = Some(a.clone());
        Ok(())
    }

    pub(super) fn gate(&self, policy: &Policy, target: &str, now: i64) -> Result<&Progress> {
        let review = self.current(now)?;
        let entry = review.resolution.checked_target(target)?;
        let status = self
            .progress
            .get(target)
            .ok_or(Error::Invalid("unknown target"))?;
        require(
            entry.preview.as_ref().is_none_or(|pr| pr.expires_at > now),
            "preview expired",
        )?;
        require(status.committed.is_none(), "target already committed")?;
        require(
            status.drained_sequence.is_none_or(|next| {
                review
                    .releases
                    .get(target)
                    .is_some_and(|release| release.sequence == next)
            }),
            "re-review the observed registry allocation",
        )?;
        require(
            self.progress.values().all(|p| p.recovered.is_none()),
            "recovery requires fresh approval against the observed generation",
        )?;
        require(
            self.progress
                .values()
                .filter_map(|p| p.pending.as_ref())
                .all(|p| p.subject.revision == review.revision),
            "superseded executor needs independent drain",
        )?;
        self.predecessors(entry, policy, now)?;
        if entry.stage == Stage::Production {
            let observations = self.predecessor_digest(entry)?;
            require(
                status.approval.as_ref().is_some_and(|a| {
                    a.expires_at > now
                        && a.predecessor_digest == observations
                        && a.subject.revision == review.revision
                        && a.subject.target == target
                }),
                "production approval required",
            )?;
        }
        Ok(status)
    }

    pub(super) fn status_mut(&mut self, target: &str) -> Result<&mut Progress> {
        self.progress
            .get_mut(target)
            .ok_or(Error::Invalid("target not in reviewed graph"))
    }

    pub(super) fn available(&self, policy: &Policy) -> bool {
        self.progress
            .values()
            .filter(|p| p.pending.is_some())
            .count()
            < policy.max_parallel as usize
    }

    fn start(
        &mut self,
        policy: &Policy,
        target: &str,
        executor: &str,
        now: i64,
        head: &str,
    ) -> Result<()> {
        let status = self.gate(policy, target, now)?;
        require(
            status.pending.is_none()
                && status.interrupted.is_none()
                && !status.retired_executors.contains(executor)
                && status.retained.is_none()
                && self.available(policy)
                && label(executor),
            "already started, invalid actor or parallel budget reached",
        )?;
        let ticket = Ticket {
            subject: self.current(now)?.subject(target)?,
            target_digest: self.current(now)?.target_digest(target)?,
            executor: executor.into(),
            issued_at: now,
            nonce: digest(&(head, target, executor, now))?,
            recovery: None,
        };
        self.status_mut(target)?.pending = Some(ticket);
        Ok(())
    }

    fn complete(&mut self, policy: &Policy, signed: &Signed<Receipt>, now: i64) -> Result<()> {
        let receipt = signed.verify(RECEIPT, &policy.observer_key)?;
        let key = &receipt.ticket.subject.target;
        let status = self.gate(policy, key, now)?;
        self.recovery_deadline(&receipt.ticket, now)?;
        require(
            status.pending.as_ref() == Some(&receipt.ticket)
                && receipt.observed_at >= receipt.ticket.issued_at
                && timely(receipt.observed_at, now, policy.health_ttl_seconds)
                && receipt.generation == receipt.ticket.subject.release.generation
                && receipt.artifact_digest == receipt.ticket.subject.release.release_digest
                && sha256(&receipt.evidence_digest)
                && super::uid(&receipt.service_uid)
                && !receipt.registry_revision.is_empty()
                && receipt.registry_revision.len() <= 256,
            "completion differs from reserved transition",
        )?;
        let state = self.status_mut(key)?;
        state.pending = None;
        state.drained_sequence = None;
        state.retired_executors.clear();
        state.committed = Some(receipt.clone());
        Ok(())
    }

    // Keep the historical activation ticket intact. This observer may attest
    // continuity under a fresh review, never create an executor reservation.
    fn revalidate(
        &mut self,
        policy: &Policy,
        signed: &Signed<Revalidation>,
        now: i64,
    ) -> Result<()> {
        let proof = signed.verify(REVALIDATION, &policy.observer_key)?;
        let id = &proof.subject.target;
        let review = self.current(now)?;
        let entry = review.resolution.checked_target(id)?;
        let status = self.gate(policy, id, now)?;
        let previous = status
            .retained
            .as_ref()
            .ok_or(Error::Invalid("no unchanged activation"))?;
        require(
            status.pending.is_none()
                && proof.subject == review.subject(id)?
                && proof.subject.release == previous.ticket.subject.release
                && proof.prior_receipt_digest == digest(previous)?
                && proof.predecessor_digest == self.predecessor_digest(entry)?
                && entry.requires.iter().all(|peer| {
                    self.progress
                        .get(peer)
                        .and_then(|p| p.health.as_ref())
                        .is_some_and(|h| h.observed_at <= proof.observed_at)
                })
                && proof.observed_at >= review.issued_at
                && proof.observed_at >= previous.observed_at
                && status
                    .approval
                    .as_ref()
                    .is_none_or(|a| proof.observed_at >= a.issued_at)
                && timely(proof.observed_at, now, policy.health_ttl_seconds)
                && proof.generation == previous.generation
                && proof.artifact_digest == previous.artifact_digest
                && proof.registry_revision == previous.registry_revision
                && proof.service_uid == previous.service_uid
                && sha256(&proof.evidence_digest)
                && proof.evidence_digest != previous.evidence_digest,
            "unchanged activation differs from the fresh observation",
        )?;
        let state = self.status_mut(id)?;
        state.committed = state.retained.take();
        state.revalidation = Some(proof.clone());
        Ok(())
    }

    fn observe(&mut self, policy: &Policy, signed: &Signed<Health>, now: i64) -> Result<()> {
        let sample = signed.verify(HEALTH, &policy.observer_key)?;
        let state = self.status_mut(&sample.subject.target)?;
        let (_, subject, observed_at) = state.active()?;
        require(
            sample.subject == *subject
                && sample.sequence > 0
                && sample.observed_at >= observed_at
                && timely(sample.observed_at, now, policy.health_ttl_seconds)
                && sample.expires_at > now
                && sample.expires_at
                    <= sample.observed_at.saturating_add(policy.health_ttl_seconds)
                && sha256(&sample.evidence_digest)
                && super::uid(&sample.service_uid)
                && state.health.as_ref().is_none_or(|h| {
                    sample.sequence > h.sequence && sample.observed_at >= h.observed_at
                }),
            "stale, repeated or unrelated observation",
        )?;
        // Even a failed probe is a newer observation. It must displace
        // previous green evidence instead of leaving a stale gate open.
        state.health = Some(sample.clone());
        Ok(())
    }

    /// A late success is a baseline for a future reviewed generation only.
    /// It never supplies promotion evidence, even for the same application.
    fn reconcile(
        &mut self,
        policy: &Policy,
        signed: &Signed<Receipt>,
        proof: &Signed<Drain>,
        now: i64,
    ) -> Result<()> {
        let seen = signed.verify(RECEIPT, &policy.observer_key)?;
        let drain = proof.verify(DRAIN, &policy.recovery_key)?;
        let ticket = &seen.ticket;
        let state = self.status_mut(&ticket.subject.target)?;
        require(
            state.pending.as_ref() == Some(ticket)
                && &drain.ticket == ticket
                && drain.stopped
                && drain.no_pending_writes
                && drain.observed_generation.as_ref() == Some(&seen.generation)
                && drain.observed_next_sequence > ticket.subject.release.sequence
                && seen.generation == ticket.subject.release.generation
                && seen.artifact_digest == ticket.subject.release.release_digest
                && super::uid(&seen.service_uid)
                && !seen.registry_revision.is_empty()
                && seen.registry_revision.len() <= 256
                && seen.observed_at >= ticket.issued_at
                && drain.observed_at >= seen.observed_at
                && timely(seen.observed_at, now, policy.health_ttl_seconds)
                && timely(drain.observed_at, now, 60)
                && sha256(&seen.evidence_digest)
                && sha256(&drain.evidence_digest),
            "independent late activation proof and drain required",
        )?;
        state.pending = None;
        state.drained_sequence = Some(drain.observed_next_sequence);
        state.recovered = Some(seen.clone());
        Ok(())
    }

    fn abandon(&mut self, policy: &Policy, signed: &Signed<Drain>, now: i64) -> Result<()> {
        let drain = signed.verify(DRAIN, &policy.recovery_key)?;
        let state = self.status_mut(&drain.ticket.subject.target)?;
        require(
            state.pending.as_ref() == Some(&drain.ticket)
                && drain.ticket.recovery.is_none()
                && drain.stopped
                && drain.no_pending_writes
                && drain.observed_at >= drain.ticket.issued_at
                && timely(drain.observed_at, now, 60)
                && sha256(&drain.evidence_digest)
                && drain.observed_generation == drain.ticket.subject.release.expected_generation
                && drain.observed_next_sequence >= drain.ticket.subject.release.sequence,
            "need independent writer drain and unchanged registry generation",
        )?;
        state.pending = None;
        state.drained_sequence = Some(drain.observed_next_sequence);
        Ok(())
    }

    pub(super) fn apply(
        &mut self,
        policy: &Policy,
        command: &Command,
        now: i64,
        head: &str,
    ) -> Result<()> {
        require(now >= self.clock, "delivery clock regressed")?;
        match command {
            Command::Status | Command::Preview { .. } => return Ok(()),
            Command::Review { review } => self.apply_review(policy, review, now)?,
            Command::Approve { approval } => self.approve(policy, approval, now)?,
            Command::Start {
                target,
                executor,
                revision,
            } => {
                require(
                    self.current(now)?.revision == *revision,
                    "superseded delivery start",
                )?;
                self.start(policy, target, executor, now, head)?;
            }
            Command::Interrupt { interruption } => self.interrupt(policy, interruption, now)?,
            Command::Resume {
                observation,
                approval,
            } => self.resume(policy, observation, approval, now, head)?,
            Command::Complete { receipt } => self.complete(policy, receipt, now)?,
            Command::Revalidate { revalidation } => self.revalidate(policy, revalidation, now)?,
            Command::Observe { health } => self.observe(policy, health, now)?,
            Command::Abandon { drain } => self.abandon(policy, drain, now)?,
            Command::Reconcile { receipt, drain } => self.reconcile(policy, receipt, drain, now)?,
        }
        self.clock = now;
        Ok(())
    }

    pub(super) fn authorized(
        &self,
        policy: &Policy,
        ticket: &Ticket,
        now: i64,
    ) -> Result<(&Review, i64)> {
        let status = self.gate(policy, &ticket.subject.target, now)?;
        require(
            now >= self.clock && status.pending.as_ref() == Some(ticket),
            "missing or superseded reservation",
        )?;
        let review = self.current(now)?;
        let entry = review.resolution.checked_target(&ticket.subject.target)?;
        let mut until = self.recovery_deadline(ticket, now)?.min(review.expires_at);
        if let Some(preview) = &entry.preview {
            until = until.min(preview.expires_at);
        }
        if let Some(approval) = &status.approval {
            until = until.min(approval.expires_at);
        }
        for id in &entry.requires {
            let health = self
                .progress
                .get(id)
                .and_then(|p| p.health.as_ref())
                .ok_or(Error::Invalid("missing predecessor health"))?;
            until = until
                .min(health.expires_at)
                .min(health.tls_valid_until)
                .min(health.observed_at.saturating_add(policy.health_ttl_seconds));
        }
        Ok((review, until))
    }
}
