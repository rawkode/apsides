// One coalescing handler, one managed output and one consuming Deployment.
// Raw revisions 1 and 2 normalize to the same enabled flag, 0 disables it,
// 3 is invalid. -1 denotes missing or unknown input.
module snapshot {
  var s: {
    source: int, seen: int, queued: int, checkpoint: int, output: int, deployed: int,
    outputUid: int, deploymentUid: int, up: bool, watching: bool, failed: bool,
    sample: int, subject: int, passing: bool, fresh: bool, recommendation: int,
    last: { outputUid: int, deploymentUid: int, before: int, after: int },
    lastGate: { sample: int, subject: int, passing: bool, fresh: bool, recommendation: int }
  }
  action init = s' = {
    source: 0, seen: 0, queued: -1, checkpoint: 0, output: 0, deployed: 0,
    outputUid: 1, deploymentUid: 1, up: true, watching: true, failed: false,
    sample: 0, subject: 0, passing: false, fresh: false, recommendation: 0,
    last: {outputUid: 1, deploymentUid: 1, before: -1, after: 0},
    lastGate: {sample: 0, subject: 1, passing: true, fresh: true, recommendation: 0}
  }

  action edit(raw) = s' = { ...s, source: raw }
  action disconnect = all {
    s.up, s' = { ...s, watching: false, seen: -1, queued: -1 }
  }
  // Recompute from the latest available level even if several edits were lost.
  action relist = all {
    s.up,
    s' = { ...s, watching: true, seen: s.source,
      queued: if (s.source == s.checkpoint) -1 else s.source,
      failed: s.source == -1 }
  }
  action crash = all {
    s.up, s' = { ...s, up: false, watching: false, seen: -1, queued: -1 }
  }
  action recover = all { not(s.up), s' = { ...s, up: true } }
  action replaceOutput = s' = { ...s, outputUid: 2 }
  action replaceDeployment = s' = { ...s, deploymentUid: 2 }
  // Retry backoff is abstracted. Failure cannot change the committed output.
  action failHandler = all {
    s.up, s.queued != -1, s' = { ...s, failed: true }
  }
  action commitOutput(skipUid) = all {
    s.up, s.watching, s.queued.in(Set(0, 1, 2)), s.outputUid == 1 or skipUid,
    s' = { ...s, checkpoint: s.queued, output: if (s.queued == 0) 0 else 1,
      queued: -1, failed: false, last: { ...s.last, outputUid: s.outputUid } }
  }
  action commit = commitOutput(false)
  action mutate(skipUid, skipDiff) = all {
    s.up, s.watching, s.seen != -1, s.queued == -1, s.outputUid == 1,
    s.deploymentUid == 1 or skipUid, s.deployed != s.output or skipDiff,
    s' = { ...s, deployed: s.output,
      last: { ...s.last, deploymentUid: s.deploymentUid, before: s.deployed, after: s.output } }
  }
  action rollout = mutate(false, false)

  // The independent SLO verifier evaluates sample validity and evidence age at
  // consumption even if the handler has not run since expiry. Candidate is 1.
  action collect(subject, passing) = all {
    s.sample < 2,
    s' = { ...s, sample: s.sample + 1, subject: subject, passing: passing, fresh: true }
  }
  action good = collect(1, true)
  action other = collect(2, true)
  action burn = collect(1, false)
  action expire = s' = { ...s, fresh: false }
  // Arbitrary positive handler advice is possible, including on bad data.
  action recommend = all {
    s.up, s.sample > 0, s' = { ...s, recommendation: s.sample }
  }
  action advance(skipVerifier) = all {
    s.sample > 0, s.recommendation == s.sample,
    skipVerifier or (s.subject == 1 and s.passing and s.fresh),
    s' = { ...s, lastGate: {sample: s.sample, subject: s.subject, passing: s.passing,
                            fresh: s.fresh, recommendation: s.recommendation} }
  }
  action gate = advance(false)

  action step = {
    nondet raw = (-1).to(3).oneOf()
    any {
      edit(raw), disconnect, relist, crash, recover, replaceOutput, replaceDeployment,
      failHandler, commit, rollout, good, other, burn, expire, recommend, gate
    }
  }
  val identity = s.last.outputUid == 1 and s.last.deploymentUid == 1
  val effectiveChange = s.last.before != s.last.after
  val freshEvidence = all {
    s.lastGate.passing, s.lastGate.fresh, s.lastGate.subject == 1,
    s.lastGate.sample == s.lastGate.recommendation
  }
  val safe = identity and effectiveChange and freshEvidence

  action mutantStep = any { step, advance(true) }

  run uidRaceTest = init.then(edit(1)).then(relist).then(replaceOutput)
    .then(commitOutput(true)).expect(not(identity))
  run replacementRolloutTest = init.then(edit(1)).then(relist).then(commit)
    .then(replaceDeployment).then(mutate(true, false)).expect(not(identity))
  run redundantRolloutTest = init.then(mutate(false, true)).expect(not(effectiveChange))
  run staleAdviceTest = init.then(good).then(recommend).then(expire)
    .then(advance(true)).expect(not(freshEvidence))
  run invalidDataTest = init.then(edit(3)).then(relist).then(failHandler)
    .expect(s.failed and s.output == 0 and s.deployed == 0 and safe)
}
