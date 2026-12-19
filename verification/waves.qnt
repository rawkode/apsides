// Each candidate ID identifies an approved review. A new review can either
// replace the artifact vector or change EU configuration alone. In both
// cases promotion requires evidence explicitly bound to the new review.
module waves {
  pure val targets = Set(1, 2, 3, 4, 5)
  pure val graph = Map(1 -> Set(), 2 -> Set(1), 3 -> Set(1), 4 -> Set(2, 3), 5 -> Set(4))
  type Slot = { active: int, pending: int, observed: int, config: bool, service: bool, fresh: bool }
  type Witness = {
    target: int, request: int, selected: int, approval: int, writers: Set[int],
    evidence: int, approvedEvidence: int, unexpired: bool,
    qa: bool, eu: bool, us: bool, preprod: bool
  }
  // A monotonically increasing revision abstracts the digest of the entire
  // pre-production health record. Identical candidate and configuration
  // values do not imply an identical observation sequence or expiry.
  var s: { slots: int -> Slot, candidate: int, approval: int, up: bool,
           retained: Set[int], matchedRegistry: bool,
           evidence: int, approvedEvidence: int, unexpired: bool, last: Witness }

  // Each checkpoint is reachable by completing a prefix of 1,2,3,4 and
  // delivering fresh, matching evidence. It contains no pending requests.
  action checkpoint(n) = s' = {
    slots: targets.mapBy(t => {
      val c = if (t <= n) 1 else 0
      { active: c, pending: 0, observed: c, config: c != 0, service: c != 0, fresh: c != 0 }
    }),
    candidate: 1, approval: 0, up: true, retained: Set(), matchedRegistry: true,
    evidence: if (n == 4) 1 else 0, approvedEvidence: 0, unexpired: false,
    last: { target: 1, request: 1, selected: 1, approval: 0, writers: Set(),
            evidence: 0, approvedEvidence: 0, unexpired: false,
            qa: false, eu: false, us: false, preprod: false }
  }
  action init = checkpoint(0)
  action boundedInit = {
    nondet n = 0.to(4).oneOf()
    checkpoint(n)
  }

  def slot(t) = s.slots.get(t)
  def healthy(t, c) = {
    val x = slot(t)
    x.active == c and x.observed == c and x.config and x.service and x.fresh
  }
  def prerequisites(t, c) = graph.get(t).forall(p => healthy(p, c))
  def ready(t, c) = all {
    s.up, c == s.candidate, prerequisites(t, c),
    targets.forall(p => slot(p).pending == 0 or slot(p).pending == s.candidate),
    t != 5 or (s.approval == c and s.unexpired and s.evidence == s.approvedEvidence)
  }

  // Both durable intent and the actual activation revalidate the graph.
  // A completed target is never activated a second time for the same plan.
  action transition(t, c, completing, bypassGate) = {
    val x = slot(t)
    val revised = if (completing)
      { active: c, pending: 0, observed: 0, config: false, service: false, fresh: false }
    else { ...x, pending: c }
    all {
      x.active != c, x.pending == (if (completing) c else 0),
      (ready(t, c) and not(s.retained.contains(t))) or bypassGate,
      s' = { ...s,
        slots: s.slots.set(t, revised),
        last: { target: t, request: c, selected: s.candidate, approval: s.approval,
                writers: targets.map(p => slot(p).pending),
                evidence: s.evidence, approvedEvidence: s.approvedEvidence, unexpired: s.unexpired,
                qa: healthy(1, c), eu: healthy(2, c), us: healthy(3, c), preprod: healthy(4, c) }
      }
    }
  }
  action start(t, c) = transition(t, c, false, false)
  action finish(t, c) = transition(t, c, true, false)
  action approve(c) = all {
    s.up, c == s.candidate, healthy(4, c), slot(5).active != c,
    s' = { ...s, approval: c, approvedEvidence: s.evidence, unexpired: true }
  }
  // The same approval action with a short TTL in the real journal replay.
  action approveShort(c) = approve(c)
  action expireApproval = all {
    s.unexpired, s' = { ...s, unexpired: false }
  }

  // A valid report may concern an old deployment. An incorrect target digest
  // or an expired report is retained for diagnostics and cannot open an edge.
  action observe(t, c, matches, sameService) = all {
    slot(t).active != 0,
    s' = { ...s, evidence: if (t == 4) s.evidence + 1 else s.evidence,
           slots: s.slots.set(t,
      { ...slot(t), observed: c, fresh: true, config: matches, service: sameService }) }
  }
  action health(t, c) = observe(t, c, true, true)
  action wrongConfig(t, c) = observe(t, c, false, true)
  action replacedService(t, c) = observe(t, c, true, false)
  action expire(t) = s' = { ...s, slots: s.slots.set(t, { ...slot(t), fresh: false }) }
  action supersede = all {
    s.up, s.candidate == 1,
    // Replacement discards old receipts and health. Outstanding write
    // intents survive until independently drained, including on other targets.
    s' = { ...s, candidate: 2, approval: 0, approvedEvidence: 0, unexpired: false,
           slots: targets.mapBy(t => { active: 0, pending: slot(t).pending, observed: 0,
                                      config: false, service: false, fresh: false }) }
  }
  // A DNS edit after a healthy QA and both staging sites. The reviewer
  // explicitly pins the prior QA and US receipts. Neither is a new write
  // authorization, a confirmation or a green probe in review 2.
  action retargetEu = all {
    s.up, s.candidate == 1, healthy(1, 1), healthy(2, 1), healthy(3, 1),
    slot(4).active == 0, slot(5).active == 0, targets.forall(t => slot(t).pending == 0),
    s' = { ...s, candidate: 2, retained: Set(1, 3),
      approval: 0, approvedEvidence: 0, unexpired: false,
      slots: targets.mapBy(t =>
        { active: 0, pending: 0, observed: 0, config: false, service: false, fresh: false })
    }
  }
  action confirm(t, c, matches, bypass) = all {
    s.retained.contains(t), ready(t, c), matches or bypass,
    s' = { ...s, retained: s.retained.exclude(Set(t)), matchedRegistry: matches,
           slots: s.slots.set(t, { ...slot(t), active: c }) }
  }
  action revalidate(t, c) = confirm(t, c, true, false)
  action wrongRegistry(t, c) = confirm(t, c, false, false)

  // Discarding a superseded intent requires proof of executor and API drain.
  action abandon(t) = all {
    s.up, slot(t).pending != 0, slot(t).pending != s.candidate,
    s' = { ...s, slots: s.slots.set(t, { ...slot(t), pending: 0 }) }
  }
  action crash = all { s.up, s' = { ...s, up: false } }
  action recover = all { not(s.up), s' = { ...s, up: true } }

  action step = {
    nondet t = targets.oneOf()
    nondet c = Set(1, 2).oneOf()
    any {
      start(t, c), finish(t, c), approve(c), health(t, c), wrongConfig(t, c), replacedService(t, c),
      expire(t), expireApproval, supersede, retargetEu, revalidate(t, c), wrongRegistry(t, c),
      abandon(t), crash, recover
    }
  }

  // Independent edge oracle. The graph and the admission algorithm may change
  // without silently changing which predecessors must have been observed.
  val ordered = all {
    (s.last.target == 2 or s.last.target == 3).implies(s.last.qa),
    (s.last.target == 4).implies(s.last.eu and s.last.us),
    (s.last.target == 5).implies(s.last.preprod and s.last.approval == s.last.request)
  }
  val current = s.last.request == s.last.selected
  val exactApproval = (s.last.target == 5).implies(
    s.last.unexpired and s.last.approvedEvidence == s.last.evidence)
  val noWriteOnRetention = s.retained.forall(t => slot(t).active == 0 and slot(t).pending == 0)
  val drained = s.last.writers.subseteq(Set(0, s.last.request))
  val safe = ordered and current and drained and exactApproval and noWriteOnRetention and s.matchedRegistry

  action mutantStep = any { step, transition(4, 1, false, true) }

  // Exercise each missing condition without allowing a skipped predecessor
  // or absent approval to explain the resulting counterexample.
  // Even QA with no predecessors must wait for an older EU writer.
  action mutantDrain = any {
    start(2, 1), supersede,
    all { s.candidate == 2, slot(2).pending == 1, transition(1, 2, false, true) }
  }
  action mutantRefresh = any {
    approve(1), health(4, 1),
    all { s.approval == 1, s.unexpired, healthy(4, 1), transition(5, 1, false, true) }
  }
  // Admit only when the EU Service UID is the sole missing prerequisite.
  action mutantService = any {
    replacedService(2, 1),
    all { healthy(3, 1), slot(2).observed == 1, slot(2).config, slot(2).fresh,
          not(slot(2).service), transition(4, 1, false, true) }
  }
  action mutantRetention = any {
    retargetEu, all { s.retained.contains(1), transition(1, 2, false, true) }
  }
  action mutantReadback = any { retargetEu, confirm(1, 2, false, true) }
  action mutantExpiry = any {
    approve(1), start(5, 1), expireApproval,
    all { s.approval == 1, s.approvedEvidence == s.evidence, healthy(4, 1),
          transition(5, 1, true, true) }
  }

  run supersededWriterTest = checkpoint(1).then(start(2, 1)).then(supersede)
    .then(transition(1, 2, false, true)).expect(current and ordered and not(drained))
  run staleRegistryTest = checkpoint(3).then(retargetEu)
    .then(confirm(1, 2, false, true)).expect(not(s.matchedRegistry))
  run retainedIsNotAnIntentTest = checkpoint(3).then(retargetEu)
    .then(transition(1, 2, false, true)).expect(not(noWriteOnRetention))
  run replacedServiceTest = checkpoint(3).then(replacedService(2, 1))
    .then(transition(4, 1, false, true)).expect(not(ordered))
  run replacedApprovalTest = checkpoint(4).then(approve(1)).then(health(4, 1))
    .then(transition(5, 1, false, true)).expect(ordered and not(exactApproval))
  run expiredAtCommitTest = checkpoint(4).then(approve(1)).then(start(5, 1)).then(expireApproval)
    .then(transition(5, 1, true, true)).expect(ordered and not(exactApproval))
  run missingPeerTest = checkpoint(2).then(transition(4, 1, false, true)).expect(not(ordered))
  run stalePeerTest = checkpoint(3).then(start(4, 1)).then(expire(2))
    .then(transition(4, 1, true, true)).expect(not(ordered))
  run skippedPreprodTest = checkpoint(3).then(transition(5, 1, false, true)).expect(not(ordered))
  run noApprovalTest = checkpoint(4).then(transition(5, 1, false, true)).expect(not(ordered))
  run staleExecutorTest = init.then(start(1, 1)).then(supersede)
    .then(transition(1, 1, true, true)).expect(not(current))
}
