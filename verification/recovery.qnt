// One interrupted upgrade, three independent CI attempts, one immutable
// logical binding. Clock and independent signatures abstract to booleans.
// An external observer reports the stored revision. Only the native CAS can
// consume it. This model does not assert that a provider really revoked access.
module recovery {
  var s: {
    online: bool, active: int, retired: Set[int], logical: int,
    drained: bool, held: bool, reviewed: bool, dual: bool, exact: bool,
    fresh: bool, freshAtIssue: bool, issued: bool, claimed: bool, writes: int, rv: int,
    observedRV: int, lastClaimExact: bool
  }

  action init = s' = {
    online: true, active: 1, retired: Set(), logical: 1,
    drained: false, held: false, reviewed: false, dual: false, exact: false,
    fresh: true, freshAtIssue: true, issued: false, claimed: false, writes: 0, rv: 1,
    observedRV: 0, lastClaimExact: true
  }

  action crash = all { s.online, s' = { ...s, online: false } }
  action restart = all { not(s.online), s' = { ...s, online: true } }

  action halt(stopped, revoked, pending, bypass) = {
    val verified = stopped == 1 and revoked == 1 and pending == 0
    all {
      s.online, s.active != 0, verified or bypass,
      s' = { ...s, retired: s.retired.union(Set(s.active)), active: 0,
              held: true, drained: verified, reviewed: false, dual: false, exact: false,
              issued: false, claimed: false, writes: 0, observedRV: 0 }
    }
  }
  action stop(stopped, revoked, pending) = halt(stopped, revoked, pending, false)
  action review = all { s.online, s.held, s' = { ...s, reviewed: true } }

  action issue(actor, dual, exact, fresh, bypass) = all {
    s.online, s.held, s.reviewed, actor.in(1.to(3)), not(actor.in(s.retired)),
    (dual and exact and fresh) or bypass,
    s' = { ...s, active: actor, held: false, dual: dual, exact: exact, fresh: fresh,
           logical: if (exact) s.logical else actor, observedRV: s.rv, freshAtIssue: fresh, issued: true }
  }
  action resume(actor) = issue(actor, true, true, true, false)
  action wrongSigner(actor) = issue(actor, false, true, true, false)
  action wrongRevision(actor) = issue(actor, true, false, true, false)
  action expired(actor) = issue(actor, true, true, false, false)
  action authorize(actor) = all {
    s.online, s.active == actor, actor != 0, s.fresh, s' = s
  }

  // The remaining native CAS steps have separate platform tests. Arbitrary
  // writes by other domains can advance the shared resourceVersion.
  action drift = all { s.rv < 4, s' = { ...s, rv: s.rv + 1 } }
  action expire = s' = { ...s, fresh: false }
  action consume(ignoreVersion) = all {
    s.online, s.issued, s.fresh, s.rv < 4,
    s.rv == s.observedRV or ignoreVersion,
    s' = { ...s, claimed: true, writes: s.writes + 1, rv: s.rv + 1,
           lastClaimExact: s.rv == s.observedRV }
  }
  action claim = consume(false)
  action step = {
    nondet actor = 1.to(3).oneOf()
    any {
      crash, restart, stop(1, 1, 0), stop(0, 1, 0), stop(1, 0, 0), stop(1, 1, 1),
      review, resume(actor), wrongSigner(actor), wrongRevision(actor), expired(actor),
      authorize(actor), drift, expire, claim
    }
  }
  val safe = and {
    s.logical == 1,
    not(s.active.in(s.retired)),
    s.held implies (s.active == 0 and s.drained),
    s.issued implies (s.reviewed and s.drained and s.dual and s.exact and s.freshAtIssue and s.active > 0),
    s.claimed implies (s.issued and s.writes == 1 and s.lastClaimExact)
  }

  action mutantStep = any { step, halt(1, 0, 0, true) }
  action mutantApproval = any { step, issue(2, false, true, true, true) }
  action mutantRevision = any { step, issue(2, true, false, true, true) }
  action mutantExpiry = any { step, issue(2, true, true, false, true) }
  action mutantClaim = any { step, consume(true) }

  run lostResponseTest = init.then(stop(1,1,0)).then(review).then(resume(2))
    .then(claim).then(crash).then(restart).then(claim.fail())
  run concurrentWriteTest = init.then(stop(1,1,0)).then(review).then(resume(2))
    .then(drift).then(claim.fail())
  run credentialExpiryTest = init.then(stop(1,1,0)).then(review).then(resume(2))
    .then(expire).then(claim.fail())
  run twoClaimsTest = init.then(stop(1,1,0)).then(review).then(resume(2))
    .then(claim).then(consume(true)).expect(not(safe))
}
