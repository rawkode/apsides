import { equal, ok } from "node:assert/strict";
import { candidate, fixtures, type Lab, read, stable, start, status } from "./lab.ts";
import type { Adapter } from "./replay.ts";

// The gateway forwards each probe to one of two loopback HTTPS backends.
// Acceptance, observed request split and fresh policy approval are distinct.
export function routing(lab: Lab): Adapter {
  const s = {
    revision: 1,
    accepted: 1,
    probed: 1,
    candidate: 0,
    serving: 0,
    since: start,
    stableReady: true,
    candidateReady: true,
    sequence: 0,
    now: start,
    approval: 0,
    deadline: 0,
    decision: "",
    next: "",
    observations: [] as number[],
    shifts: [] as number[],
    recovery: "",
    failedInFlight: 0,
  };
  const blue = lab.service(() => s.stableReady ? new Response(stable) : status(503));
  // Keep eight failing requests physically in flight across the rollback.
  // The old backend can finish them after the new route is acknowledged.
  const inFlight = Promise.withResolvers<void>();
  const release = Promise.withResolvers<void>();
  let waiting = 0;
  let pending: Promise<Response[]> | undefined;
  const green = lab.service(async (path) => {
    if (path === "/delayed") {
      if (++waiting === 8) inFlight.resolve();
      await release.promise;
    }
    return s.candidateReady ? new Response(candidate) : status(503);
  });
  const gateway = lab.service(async (path, method) => {
    if (method === "GET") {
      if (path === "/delayed" && s.serving === 100 && !s.candidateReady) return await green(path);
      const slot = Number(path.slice(1));
      if (!Number.isInteger(slot) || slot < 0 || slot > 99) return status(404);
      return await (slot < s.serving ? green : blue)("/");
    }
    if (method !== "POST") return status(405);
    if (path === "/ack/" + s.revision) {
      s.accepted = s.revision;
      s.serving = s.candidate;
      if (s.serving === 0 && pending) {
        release.resolve();
        for (const response of await pending) {
          equal(response.status, 503);
          s.failedInFlight++;
        }
        pending = undefined;
      }
      return status(204);
    }
    if (path.startsWith("/ack/")) return status(409);
    if (s.revision >= 6 || !s.stableReady) return status(409);
    if (await read(blue, "/ready") !== stable) return status(409);
    let next = 0;
    if (path !== "/abort") {
      if (
        !s.candidateReady || s.accepted !== s.revision || s.probed !== s.revision ||
        s.approval !== s.revision || s.now >= s.deadline
      ) return status(409);
      const initial = s.candidate === 0 && s.decision === "switch-green";
      if (initial && path === "/switch") next = 100;
      else if (initial && path === "/advance") next = 5;
      else if (s.decision === "advance" && path === "/advance") {
        const step = new Map([[5, 25], [25, 50], [50, 100]]).get(s.candidate);
        if (!step || String(step) !== s.next) return status(409);
        next = step;
      } else return status(409);
    }
    if (next === s.candidate) return status(409);
    if (path === "/abort" && !s.candidateReady && s.serving === 100) {
      equal((await green("/ready")).status, 503);
      const envelope = {
        sequence: String(++s.sequence),
        observedAt: String(s.now),
        asOf: String(s.now),
        expiresAt: String(s.now + 300),
      };
      const direct = s.shifts[0] === 100;
      const result = direct
        ? await lab.handlers.run("blue-green", {
          ...fixtures["blue-green"].input,
          ...envelope,
          active: "green",
          greenReady: "false",
          smokePassed: "false",
        })
        : await lab.handlers.run("canary", {
          ...fixtures.canary.input,
          ...envelope,
          weight: "100",
          stableWeight: "0",
          liveStableRequests: "0",
          candidateRequests: "20000",
          candidateErrors: "2000",
          dwellSeconds: String(s.now - s.since),
        });
      equal(result.decision, direct ? "rollback-blue" : "abort");
      s.recovery = result.decision;
      pending = Promise.all(Array.from({ length: 8 }, () => gateway("/delayed")));
      await Promise.race([
        inFlight.promise,
        pending.then(() => {
          throw new Error("load did not overlap abort");
        }),
      ]);
    }
    s.revision++;
    s.candidate = next;
    s.shifts.push(next);
    return status(204);
  });

  async function probe() {
    let greenRequests = 0;
    // Exactly one request per slot, bounded to ten in flight.
    for (let n = 0; n < 100; n += 10) {
      const replies = await Promise.all(Array.from({ length: 10 }, (_, i) => read(gateway, "/" + (i + n))));
      for (const digest of replies) {
        ok(digest === candidate || digest === stable);
        if (digest === candidate) greenRequests++;
      }
    }
    return greenRequests;
  }

  return {
    state: () => s,
    evidence: () => {
      if (s.recovery) {
        equal(s.failedInFlight, 8);
        equal(s.observations.at(-1), 0);
        equal(s.probed, s.revision);
      }
      return {
        weights: s.shifts,
        observedGreenPer100: s.observations,
        lastRevision: s.revision,
        recovery: s.recovery,
        failedInFlight: s.failedInFlight,
      };
    },
    close: () => release.resolve(),
    async step(command, revision = 0, weight = -1) {
      switch (command) {
        case "unhealthy":
          s.candidateReady = false;
          s.approval = 0;
          return true;
        case "healthy":
          s.candidateReady = true;
          return true;
        case "loseStable":
          s.stableReady = false;
          return true;
        case "restoreStable":
          s.stableReady = true;
          return true;
        case "expire":
          s.now += 300;
          return true;
        case "acknowledge":
        case "switch":
        case "advance":
        case "abort": {
          const path = command === "acknowledge" ? "/ack/" + revision : "/" + command;
          const response = await gateway(path, "POST");
          if (response.status === 409) return false;
          equal(response.status, 204);
          return true;
        }
        case "probe": {
          if (revision !== s.revision || s.accepted !== revision) return false;
          const observed = await probe();
          if (observed !== weight || observed !== s.candidate) return false;
          s.probed = revision;
          s.since = s.now;
          s.observations.push(observed);
          return true;
        }
        case "analyze": {
          if (!s.candidateReady || revision !== s.revision || s.probed !== revision) return false;
          if (revision === 1 && !s.observations.length) {
            const baseline = await probe();
            equal(baseline, 0);
            s.observations.push(baseline);
          }
          equal(await read(green, "/smoke"), candidate);
          // Quint abstracts a passing dwell. Advance a synthetic clock
          // for this specific revision. The rate and latency window is
          // synthetic, separate from the real 100-request split above.
          s.now = Math.max(s.since + 300, s.now);
          const envelope = {
            sequence: String(++s.sequence),
            observedAt: String(s.now),
            asOf: String(s.now),
            expiresAt: String(s.now + 300),
          };
          const result = s.candidate === 0
            ? await lab.handlers.run("blue-green", { ...fixtures["blue-green"].input, ...envelope })
            : await lab.handlers.run("canary", {
              ...fixtures.canary.input,
              ...envelope,
              weight: String(s.candidate),
              stableWeight: String(100 - s.candidate),
              dwellSeconds: String(s.now - s.since),
              candidateRequests: String(s.candidate * 200),
              liveStableRequests: String((100 - s.candidate) * 200),
            });
          ok(result.decision && ["switch-green", "advance", "complete"].includes(result.decision));
          s.decision = result.decision;
          s.next = result.nextWeight ?? "none";
          s.approval = revision;
          s.deadline = Number(result.expiresAt);
          return true;
        }
        default:
          throw new Error("unsupported routing command");
      }
    },
  };
}
