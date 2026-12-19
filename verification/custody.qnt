// Rollback custody for an upgrade on a protected CI runner. Only the
// preflight and registry guards are modeled. A dispatch is permission to
// attempt the native CAS, not completion of that transaction.
module custody {
  type Admission = { sample: int, ticket: int, issued: int, at: int, until: int }
  type Write = { pin: int, current: int, ticket: int, proof: int, at: int, until: int, baseline: int }

  var s: {
    ticket: int, clock: int, serial: int, issued: int, until: int, sample: int,
    baseline: int, pin: int, last: Admission, writes: int, stored: Write
  }

  // 0 normal, 1 missing predecessor, 2 short window, 3 old trust,
  // 4 old enrollment, 5 approved rebuild, 6 different rebuilt source,
  // 7 wrong reviewer, 8 wrong release, 9 wrong custodian, 10 source only.
  action init = s' = {
    ticket: 1, clock: 0, serial: 0, issued: 0, until: 0, sample: 1,
    baseline: 1, pin: 0, writes: 0,
    last: {sample: 1, ticket: 0, issued: 0, at: 0, until: 0},
    stored: {pin: 0, current: 0, ticket: 0, proof: 0, at: 0, until: 0, baseline: 0}
  }

  action observe(mode) = all {
    s.serial < 4, s.writes == 0,
    s' = { ...s, sample: mode, issued: s.ticket, serial: s.serial + 1, until: s.clock + 2 }
  }
  action tick = all { s.clock < 4, s' = { ...s, clock: s.clock + 1 } }
  action renew = all { s.ticket == 1, s.writes == 0, s' = { ...s, ticket: 2 } }
  action replace = all { s.baseline == 1, s.writes == 0, s' = { ...s, baseline: 3 } }

  val covered = s.sample != 1 and s.sample != 2 and s.sample != 10
  val authentic = s.sample != 8 and s.sample != 9
  val rotated = s.sample.in(3.to(7))
  val rebuilt = s.sample.in(5.to(7)) and s.sample != 6 and s.sample != 7
  val compatible = not(rotated) or rebuilt

  action check(skipRebuild, skipTicket, skipWindow) = all {
    s.writes == 0, s.serial > 0, s.clock < s.until, authentic,
    covered or skipWindow, compatible or skipRebuild, s.issued == s.ticket or skipTicket,
    s' = { ...s, pin: s.serial,
           last: {sample: s.sample, ticket: s.ticket, issued: s.issued, at: s.clock, until: s.until} }
  }
  action preflight = check(false, false, false)

  action commit(skipTime, skipBaseline, skipPin) = all {
    s.writes == 0, s.pin != 0, s.issued == s.ticket, covered, authentic, compatible,
    s.pin == s.serial or skipPin, s.clock < s.until or skipTime, s.baseline == 1 or skipBaseline,
    s' = { ...s, writes: s.writes + 1, baseline: 2,
           stored: {pin: s.pin, current: s.serial, ticket: s.ticket, proof: s.issued,
                    at: s.clock, until: s.until, baseline: s.baseline} }
  }
  action dispatch = commit(false, false, false)
  action step = {
    nondet mode = 0.to(10).oneOf()
    any { observe(mode), tick, renew, replace, preflight, dispatch, s' = s }
  }

  val safe = and {
    s.writes <= 1,
    s.pin != 0 implies (s.last.sample.in(Set(0, 5)) and s.last.ticket == s.last.issued and s.last.at < s.last.until),
    s.writes > 0 implies (s.stored.current == s.stored.pin and s.stored.pin > 0 and
        s.stored.at < s.stored.until and s.stored.ticket == s.stored.proof and
        s.stored.baseline == 1 and s.baseline == 2)
  }

  action mutantStep = any { step, check(true, false, false) }
  action mutantWindow = any { step, check(false, false, true) }
  action mutantTicket = any { step, check(false, true, false) }
  action mutantExpiry = any { step, commit(true, false, false) }
  action mutantBaseline = any { step, commit(false, true, false) }
  action mutantPin = any { step, commit(false, false, true) }
}
