// One authenticated, ordered source lane with id 1..3, a two-receipt cache,
// and at most two attempts per item. A second lane is independent by assumption.
module occurrence {
  pure val ids = Set(1, 2, 3)
  var s: {
    cursor: int, receipts: Set[int], item: int, phase: str, attempts: int,
    inFlight: bool, ledger: int -> int, up: bool
  }

  // Completed-prefix seeds make eviction reachable in a short bounded run.
  action checkpoint(n) = s' = {
    cursor: n, receipts: ids.filter(i => i <= n and i > n - 2),
    item: 0, phase: "idle", attempts: 0, inFlight: false, up: true,
    ledger: ids.mapBy(i => if (i <= n) 1 else 0)
  }
  action init = checkpoint(0)
  action boundedInit = {
    nondet n = 0.to(3).oneOf()
    checkpoint(n)
  }

  // Persist the item before acknowledging it. Never infer admissibility from
  // a cache miss. A source sequence cannot be reset by delivery or eviction.
  action enqueue(i, ignoreCursor) = all {
    s.up, s.phase == "idle", not(i.in(s.receipts)),
    ignoreCursor or i == s.cursor + 1,
    s' = { ...s, item: i, phase: "ready" }
  }
  action accept(i) = enqueue(i, false)

  // Persist a dispatch intent *before* invoking an irreversible operation.
  // The caller cannot tell whether a timed out request will eventually land.
  action dispatch(i, blindRetry) = all {
    s.up, s.item == i, s.attempts < 2, s.phase == "ready" or blindRetry,
    s' = { ...s, attempts: s.attempts + 1, phase: "uncertain", inFlight: true }
  }
  action send(i) = dispatch(i, false)

  // The non-idempotent sink and network survive a crash of the worker.
  action effect(i) = all {
    s.item == i, s.inFlight,
    s' = { ...s, inFlight: false, ledger: s.ledger.set(i, s.ledger.get(i) + 1) }
  }
  // A conclusive negative requires proof of drain as well as absence. No
  // timeout transitions to this state. Exhaustion parks the lane for review.
  action absent(i) = all {
    s.up, s.item == i, s.phase == "uncertain", s.ledger.get(i) == 0,
    s' = { ...s, inFlight: false, phase: if (s.attempts < 2) "ready" else "dead" }
  }
  // The durable cursor and completion receipt advance together, only with
  // positive read-back for exactly this source, sequence and operation.
  action complete(i, assumeSuccess) = all {
    s.up, s.item == i, s.phase == "uncertain",
    assumeSuccess or (s.ledger.get(i) == 1 and not(s.inFlight)),
    s' = { ...s, cursor: i, receipts: s.receipts.filter(k => k > i - 2).union(Set(i)),
           item: 0, phase: "idle", attempts: 0 }
  }
  action confirm(i) = complete(i, false)

  action crash = all { s.up, s' = { ...s, up: false } }
  action recover = all { not(s.up), s' = { ...s, up: true } }
  action step = {
    nondet i = ids.oneOf()
    any { accept(i), send(i), effect(i), absent(i), confirm(i), crash, recover }
  }

  val ordered = s.item == 0 or s.item == s.cursor + 1
  val durable = ids.forall(i => (i <= s.cursor).implies(s.ledger.get(i) == 1))
  val unique = ids.forall(i => s.ledger.get(i) <= 1)
  val bounded = all {
    s.receipts.size() <= 2, s.attempts <= 2,
    s.receipts == ids.filter(i => i <= s.cursor and i > s.cursor - 2),
    s.inFlight.implies(s.phase == "uncertain")
  }
  val safe = ordered and durable and unique and bounded

  action mutantStep = any { step, dispatch(1, true) }

  run retryAfterCrashTest = init.then(accept(1)).then(send(1)).then(effect(1))
    .then(crash).then(recover).then(dispatch(1, true)).then(effect(1)).expect(not(unique))
  run missingCheckpointTest = checkpoint(3).then(enqueue(1, true)).expect(not(ordered))
  run lostReceiptTest = init.then(accept(1)).then(send(1))
    .then(complete(1, true)).expect(not(durable))
  run deadLetterTest = init.then(accept(1)).then(send(1)).then(absent(1))
    .then(send(1)).then(absent(1)).expect(safe and s.phase == "dead" and s.cursor == 0)
}
