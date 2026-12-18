// One shared source. Epoch 1 and 2 stand for distinct approved stable digests.
// Pending writes are persistent reservations, including requests already at the API.
module profile {
  pure val previews = Set(142, 143, 144)
  type Target = {
    life: int, projection: int, verified: bool, approved: int, active: int,
    pending: int, activating: bool
  }
  type Admission = {
    epoch: int, projection: int, approved: int, active: int, activating: bool,
    enrolled: bool, verified: bool, fresh: bool, publisher: int
  }
  var s: {
    epoch: int, members: Set[int], frozen: Set[int], publisher: int,
    targets: int -> Target, last: Admission, fresh: bool, up: bool
  }

  pure def installed(life: int, epoch: int): Target = {
    life: life, projection: epoch, verified: epoch != 0, approved: epoch,
    active: epoch, pending: 0, activating: false
  }

  action init = s' = {
    epoch: 1, members: Set(142, 143), frozen: Set(), publisher: 0,
    targets: previews.mapBy(t => if (t == 144) installed(0, 0) else installed(1, 1)),
    last: {epoch: 1, projection: 1, approved: 1, active: 1, activating: true,
           enrolled: true, verified: true, fresh: true, publisher: 0},
    fresh: true, up: true
  }

  def target(t) = s.targets.get(t)
  def idle(t) = target(t).pending == 0
  def current(t) = target(t).verified and target(t).projection == s.epoch
  val open = s.up and s.publisher == 0
  action update(t, revised) = s' = { ...s, targets: s.targets.set(t, revised) }

  // Retirement includes an authoritative close check. A stale cleanup carries
  // the previous life even if it arrives after the namespace is recreated.
  action retire(t, life) = all {
    open, t.in(s.members), idle(t), target(t).life == life,
    s' = { ...s, members: s.members.exclude(Set(t)) }
  }
  action join(t, bypassFreeze) = all {
    s.up, s.publisher == 0 or bypassFreeze, not(t.in(s.members)), target(t).life < 2,
    s' = { ...s, members: s.members.union(Set(t)),
           targets: s.targets.set(t, installed(target(t).life + 1, 0)) }
  }
  action enroll(t) = join(t, false)

  // Freeze is a durable reservation. Only the reserving publisher may publish.
  // It blocks new admissions, but operations already accepted may still land.
  action freeze(p) = all {
    open, s.epoch == 1,
    s' = { ...s, publisher: p, frozen: s.members }
  }
  action release(p, bypassDrain) = all {
    s.up, s.publisher == p, s.frozen == s.members,
    bypassDrain or s.frozen.forall(t => idle(t)),
    s' = { ...s, epoch: s.epoch + 1, publisher: 0, frozen: Set() }
  }
  action publish(p) = release(p, false)

  // A delayed projection can retain a valid signature after epoch advance.
  // A same-data replacement fails the protected projection UID comparison.
  action project(t) = all {
    t.in(s.members), target(t).verified or target(t).projection == 0,
    update(t, { ...target(t), projection: s.epoch, verified: true })
  }
  action replace(t) = all {
    t.in(s.members), target(t).projection != 0,
    update(t, { ...target(t), verified: false })
  }
  action approve(t) = all {
    open, t.in(s.members), current(t),
    update(t, { ...target(t), approved: s.epoch })
  }

  // Record the facts at admission. A later expiry does not retroactively
  // invalidate a completed write, nor may a later refresh excuse a bad one.
  action request(t, activating, bypassProjection) = {
    val x = target(t)
    all {
      open, t.in(s.members), idle(t), s.fresh,
      current(t) or bypassProjection,
      x.approved == s.epoch, activating or x.active == s.epoch,
      s' = { ...s,
        targets: s.targets.set(t, { ...x, pending: s.epoch, activating: activating }),
        last: { epoch: s.epoch, projection: x.projection, approved: x.approved,
                active: x.active, activating: activating, enrolled: t.in(s.members),
                verified: x.verified, fresh: s.fresh, publisher: s.publisher }
      }
    }
  }
  action activate(t) = request(t, true, false)
  action write(t) = request(t, false, false)
  action finish(t) = {
    val x = target(t)
    all {
      x.pending != 0,
      update(t, { ...x, pending: 0, activating: false,
                  active: if (x.activating) x.pending else x.active })
    }
  }
  action expire = s' = { ...s, fresh: false }
  action refresh = s' = { ...s, fresh: true }
  action crash = all { s.up, s' = { ...s, up: false } }
  // Recovery includes proof the old executor cannot continue.
  action recover = all { not(s.up), s' = { ...s, up: true } }

  action step = {
    nondet t = previews.oneOf()
    nondet p = Set(1, 2).oneOf()
    any {
      retire(t, p), enroll(t), freeze(p), publish(p), project(t), replace(t),
      approve(t), activate(t), write(t), finish(t), expire, refresh, crash, recover
    }
  }

  val membershipFrozen = (s.publisher != 0).implies(s.members == s.frozen)
  val drained = previews.forall(t =>
    idle(t) or (t.in(s.members) and target(t).pending == s.epoch))
  val admitted = all {
    s.last.enrolled, s.last.verified, s.last.fresh, s.last.publisher == 0,
    s.last.epoch == s.last.projection, s.last.epoch == s.last.approved,
    s.last.activating or s.last.active == s.last.epoch
  }
  val safe = membershipFrozen and drained and admitted

  // Mutations bypass real guards and must make a named invariant fail.
  action mutantStep = any { step, release(1, true) }

  run missingDrainTest = init.then(activate(142)).then(freeze(1))
    .then(release(1, true)).expect(not(drained))
  run concurrentEnrollmentTest = init.then(freeze(1))
    .then(join(144, true)).expect(not(membershipFrozen))
  run replacedUidTest = init.then(replace(143))
    .then(request(143, false, true)).expect(not(admitted))
  run unchangedTelemetryTest = init.then(refresh).then(expire).then(refresh)
    .expect(safe and s.epoch == 1 and target(142) == installed(1, 1)
            and target(143) == installed(1, 1))
}
