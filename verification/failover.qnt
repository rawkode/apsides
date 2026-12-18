// Research model only. No automation or database access. A zero-loss exercise
// with two regions, two handoffs and at most two commits. Epochs fence ABA.
module failover {
  var s: {
    epoch: int, primary: int, writers: Set[int], pending: int, drained: bool,
    committed: int, copied: int, partitioned: bool, evidence: int,
    last: {drained: bool, evidence: int, epoch: int, committed: int, copied: int}
  }
  action init = s' = {
    epoch: 1, primary: 1, writers: Set(1), pending: 0, drained: false,
    committed: 0, copied: 0, partitioned: false, evidence: 0,
    last: {drained: true, evidence: 0, epoch: 0, committed: 0, copied: 0}
  }

  // A loss of contact (even long enough for lease expiry) cannot withdraw
  // write capability. An independent, enforced fence must do that.
  action partition = s' = { ...s, partitioned: true, evidence: 0 }
  action heal = s' = { ...s, partitioned: false }
  action issue(epoch) = all {
    epoch == s.epoch, s.primary.in(s.writers), s.pending == 0, s.committed < 2,
    s' = { ...s, pending: s.primary }
  }
  action commit = all {
    s.pending != 0,
    s' = { ...s, committed: s.committed + 1, pending: 0, evidence: 0 }
  }
  action replicate = all {
    not(s.partitioned), s' = { ...s, copied: s.committed }
  }
  action fence(epoch) = all {
    epoch == s.epoch, s.primary.in(s.writers),
    s' = { ...s, writers: s.writers.exclude(Set(s.primary)) }
  }
  action drain(epoch) = all {
    epoch == s.epoch, s.writers == Set(), s.pending == 0,
    s' = { ...s, drained: true }
  }
  // An independent assessment covers the final commit position and current
  // epoch. The new primary is a fixed peer, never a handler-selected region.
  action assess(epoch) = all {
    epoch == s.epoch, s.drained, s.copied == s.committed,
    s' = { ...s, evidence: epoch }
  }
  action expire = s' = { ...s, evidence: 0 }
  action handoff(epoch, ignoreFence) = {
    val peer = 3 - s.primary
    all {
      epoch == s.epoch, s.epoch < 3,
      ignoreFence or (s.drained and s.evidence == epoch),
      s' = { ...s, epoch: epoch + 1, primary: peer, writers: s.writers.union(Set(peer)),
             evidence: 0, drained: false,
             last: {drained: s.drained, evidence: s.evidence, epoch: s.epoch,
                    committed: s.committed, copied: s.copied} }
    }
  }
  action promote(epoch) = handoff(epoch, false)
  action step = {
    nondet epoch = 1.to(3).oneOf()
    any {
      issue(epoch), commit, replicate, partition, heal,
      fence(epoch), drain(epoch), assess(epoch), promote(epoch), expire
    }
  }

  val singleWriter = s.writers.size() <= 1 and (s.pending == 0 or s.pending == s.primary)
  val safeTransfer = s.last.drained and s.last.epoch == s.last.evidence
  val noLostCommit = s.last.copied == s.last.committed
  val safe = singleWriter and safeTransfer and noLostCommit

  action mutantStep = any { step, handoff(1, true) }

  run leaseOnlyTest = init.then(partition).then(handoff(1, true)).expect(not(singleWriter))
  run undrainedTest = init.then(issue(1)).then(fence(1))
    .then(handoff(1, true)).expect(not(singleWriter))
  run staleReplicaTest = init.then(issue(1)).then(commit).then(fence(1)).then(drain(1))
    .then(handoff(1, true)).expect(not(noLostCommit))
  run expiredProofTest = init.then(fence(1)).then(drain(1)).then(assess(1)).then(expire)
    .then(handoff(1, true)).expect(not(safeTransfer))
}
