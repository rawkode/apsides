// One authorized partner owns both weights. Requests, controller acceptance
// and real service probes are different observations and may be delayed.
module routing {
  pure val weights = Set(0, 5, 25, 50, 100)
  pure val increments = Map(0 -> 5, 5 -> 25, 25 -> 50, 50 -> 100, 100 -> 100)
  type Decision = {
    previous: int, revision: int, accepted: int, probed: int, window: int,
    stableReady: bool, candidateReady: bool, blueGreen: bool
  }
  var s: {
    stable: int, candidate: int, revision: int, accepted: int, probed: int,
    window: int, stableReady: bool, candidateReady: bool, last: Decision
  }

  // The initial stable route was already observed. A fresh passing window
  // is still required to shift any traffic to the candidate.
  action init = s' = {
    stable: 100, candidate: 0, revision: 1, accepted: 1, probed: 1,
    window: 0, stableReady: true, candidateReady: true,
    last: {previous: 0, revision: 0, accepted: 0, probed: 0, window: 0,
           stableReady: true, candidateReady: true, blueGreen: false}
  }

  action acknowledge(rev) = all {
    s.revision == rev, s' = { ...s, accepted: rev }
  }
  action probe(rev, weight) = all {
    rev == s.revision, s.accepted == rev, weight == s.candidate,
    s' = { ...s, probed: rev }
  }
  // window records a passing analysis with dwell and minimum samples.
  action analyze(rev) = all {
    rev == s.revision, s.probed == rev, s.candidateReady,
    s' = { ...s, window: rev }
  }
  action expire = s' = { ...s, window: 0 }
  action unhealthy = s' = { ...s, candidateReady: false, window: 0 }
  action healthy = s' = { ...s, candidateReady: true }
  action loseStable = s' = { ...s, stableReady: false }
  action restoreStable = s' = { ...s, stableReady: true }

  action change(weight, stable, blueGreen, ignoreEvidence) = {
    val seen = s.accepted == s.revision and s.probed == s.revision
    val mayIncrease = seen and s.window == s.revision and s.candidateReady
    all {
      s.revision < 6, s.stableReady, weight != s.candidate,
      weight == 0 or mayIncrease or ignoreEvidence,
      s' = { ...s, stable: stable, candidate: weight, revision: s.revision + 1,
        last: {
          previous: s.candidate, revision: s.revision, accepted: s.accepted,
          probed: s.probed, window: s.window, stableReady: s.stableReady,
          candidateReady: s.candidateReady, blueGreen: blueGreen
        }
      }
    }
  }
  action advance = {
    val weight = increments.get(s.candidate)
    change(weight, 100 - weight, false, false)
  }
  action switch = all { s.candidate == 0, change(100, 0, true, false) }
  action abort = change(0, 100, false, false)

  action step = {
    nondet rev = 1.to(6).oneOf()
    nondet weight = weights.oneOf()
    any {
      acknowledge(rev), probe(rev, weight), analyze(rev), advance, switch, abort,
      expire, unhealthy, healthy, loseStable, restoreStable
    }
  }

  val totals = s.stable >= 0 and s.candidate.in(weights) and s.stable + s.candidate == 100
  val observed = s.probed <= s.accepted and s.accepted <= s.revision and s.window <= s.probed
  val approvedPath = s.candidate == 0 or
    (if (s.last.blueGreen) s.last.previous == 0 and s.candidate == 100
     else s.candidate == increments.get(s.last.previous))
  val cutover = s.last.stableReady and (s.candidate > 0).implies(all {
    s.last.candidateReady, s.last.window == s.last.revision,
    s.last.accepted == s.last.revision, s.last.probed == s.last.revision
  })
  val safe = totals and observed and approvedPath and cutover

  action mutantStep = any { step, change(5, 95, false, true) }

  run wrongTotalsTest = init.then(analyze(1)).then(change(5, 96, false, false)).expect(not(totals))
  run skippedStepTest = init.then(analyze(1)).then(change(25, 75, false, false)).expect(not(approvedPath))
  run unobservedTest = init.then(analyze(1)).then(advance)
    .then(change(25, 75, false, true)).expect(not(cutover))
  run staleWindowTest = init.then(analyze(1)).then(expire)
    .then(change(5, 95, false, true)).expect(not(cutover))
}
