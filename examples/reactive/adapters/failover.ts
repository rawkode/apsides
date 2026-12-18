import { deepStrictEqual, equal } from "node:assert/strict";
import { DatabaseSync } from "node:sqlite";
import { fixtures, type Lab, read, start, status } from "./lab.ts";
import type { Adapter } from "./replay.ts";

// Two disposable journals, never a database client for a real cluster.
// The lab fence blocks new admissions. An already accepted write can
// still finish, which is why draining and copying the final row matter.
export function failover(lab: Lab) {
  // Replacing an expired observation does not restart the incident clock.
  const incidentStart = start - Number(fixtures.failover.input.elapsedSeconds);
  const s = {
    epoch: 1,
    primary: 0,
    pending: false,
    partitioned: false,
    fenced: false,
    drained: false,
    assessment: 0,
    now: start,
    expiry: 0,
    sequence: Number(fixtures.failover.input.sequence) - 1,
    assessments: [] as { sequence: number; elapsed: number; decision: string }[],
    estimate: 0,
  };

  function region(index: number) {
    const db = new DatabaseSync(":memory:");
    db.exec("CREATE TABLE journal(position INTEGER PRIMARY KEY, source_epoch INTEGER NOT NULL)");
    const rows = () =>
      db.prepare("SELECT position, source_epoch FROM journal ORDER BY position").all()
        .map((row) => ({ ...row }));
    const endpoint = lab.service((path, method) => {
      if (method === "GET" && path === "/rows") return Response.json(rows());
      if (method !== "POST") return status(405);
      if (path.startsWith("/copy/")) {
        if (s.partitioned || s.primary === index) return status(409);
        const [, , position, epoch] = path.split("/");
        if (Number(position) !== rows().length + 1 || Number(epoch) > s.epoch) return status(409);
        db.prepare("INSERT INTO journal VALUES (?, ?)").run(Number(position), Number(epoch));
        return status(204);
      }
      if (s.primary !== index) return status(409);
      if (path === "/commit" && s.pending) {
        db.prepare("INSERT INTO journal(source_epoch) VALUES (?)").run(s.epoch);
        s.pending = false;
        s.assessment = 0;
      } else if (path === "/issue/" + s.epoch && !s.fenced && !s.pending && rows().length < 2) {
        s.pending = true;
      } else if (path === "/fence/" + s.epoch && !s.fenced) {
        s.fenced = true;
      } else if (path === "/drain/" + s.epoch && s.fenced && !s.pending) {
        s.drained = true;
      } else return status(409);
      return status(204);
    });
    return { endpoint, rows, close: () => db.close() };
  }

  const east = region(0);
  const west = region(1);
  const stores = () => ({ state: s, east: east.rows(), west: west.rows() });
  return {
    state: stores,
    evidence: () => ({
      epoch: s.epoch,
      primary: s.primary === 0 ? "east" : "west",
      east: east.rows(),
      west: west.rows(),
      fenced: s.fenced,
      assessments: s.assessments,
    }),
    close: () => {
      east.close();
      west.close();
    },
    async step(command, epoch = 0) {
      const active = s.primary === 0 ? east : west;
      const peer = s.primary === 0 ? west : east;
      switch (command) {
        case "partition":
          s.partitioned = true;
          s.assessment = 0;
          return true;
        case "heal":
          s.partitioned = false;
          return true;
        case "expire":
          s.now += 60;
          return true;
        case "wait":
          if (!Number.isInteger(epoch) || epoch < 1 || epoch > 300) return false;
          s.now += epoch;
          return true;
        case "commit":
        case "fence":
        case "issue":
        case "drain": {
          const path = command === "commit" ? "/commit" : "/" + command + "/" + epoch;
          const response = await active.endpoint(path, "POST");
          if (response.status === 409) return false;
          equal(response.status, 204);
          return true;
        }
        case "replicate": {
          if (s.partitioned) return false;
          const journal: { position: number; source_epoch: number }[] = JSON.parse(
            await read(active.endpoint, "/rows"),
          );
          for (const row of journal.slice(peer.rows().length)) {
            const response = await peer.endpoint("/copy/" + row.position + "/" + row.source_epoch, "POST");
            equal(response.status, 204);
          }
          deepStrictEqual(JSON.parse(await read(peer.endpoint, "/rows")), journal);
          return true;
        }
        case "assess": {
          if (epoch !== s.epoch || !s.drained || s.partitioned) return false;
          if (await read(active.endpoint, "/rows") !== await read(peer.endpoint, "/rows")) return false;
          const input = {
            ...fixtures.failover.input,
            sequence: String(++s.sequence),
            elapsedSeconds: String(s.now - incidentStart),
            lagSeconds: "0",
            primary: s.primary === 0 ? "failed" : "healthy",
            direction: s.primary === 0 ? "failover" : "failback",
            quorum: String(!s.partitioned),
            fenced: String(s.fenced),
            drained: String(s.drained),
            observedAt: String(s.now),
            asOf: String(s.now),
            expiresAt: String(s.now + 60),
          };
          const advice = await lab.handlers.run("failover", input);
          const decision = advice.decision ?? "";
          const allowed = decision === "recommend-" + input.direction;
          if (!allowed) equal(decision, "hold");
          s.assessments.push({ sequence: s.sequence, elapsed: s.now - incidentStart, decision });
          s.assessment = allowed ? s.epoch : 0;
          s.expiry = Number(advice.expiresAt);
          s.estimate = Number(input.recoveryEstimateSeconds);
          return true;
        }
        case "promote": {
          // Separate operator action on this disposable pair. Require
          // zero loss even if the advisory policy allows some lag.
          if (
            s.epoch !== epoch || epoch >= 3 || s.assessment !== epoch || s.partitioned ||
            s.pending || !s.fenced || !s.drained || s.now >= s.expiry ||
            s.now - incidentStart + s.estimate > 300
          ) return false;
          if (await read(active.endpoint, "/rows") !== await read(peer.endpoint, "/rows")) return false;
          s.primary = 1 - s.primary;
          s.epoch++;
          s.assessment = 0;
          s.fenced = false;
          s.drained = false;
          const stale = await active.endpoint("/issue/" + epoch, "POST");
          equal(stale.status, 409);
          return true;
        }
        default:
          throw new Error("unsupported failover command");
      }
    },
  } satisfies Adapter;
}

// Separate from the shared vectors. Even a still-fresh proof can exceed
// the recovery budget before consumption. Reassessment cannot reset it.
export async function recoveryDeadline(lab: Lab) {
  const pair = failover(lab);
  try {
    equal(await pair.step("fence", 1), true);
    equal(await pair.step("drain", 1), true);
    equal(await pair.step("wait", 150), true);
    equal(await pair.step("assess", 1), true);
    equal(await pair.step("wait", 1), true);
    equal(await pair.step("promote", 1), false);
    equal(await pair.step("assess", 1), true);
    equal(await pair.step("promote", 1), false);
    equal(await pair.step("wait", 149), true);
    equal(await pair.step("assess", 1), true);
    equal(await pair.step("promote", 1), false);
    const result = pair.evidence();
    equal(result.epoch, 1);
    equal(result.fenced, true);
    deepStrictEqual(result.assessments, [
      { sequence: 82, elapsed: 180, decision: "recommend-failover" },
      { sequence: 83, elapsed: 181, decision: "hold" },
      { sequence: 84, elapsed: 330, decision: "hold" },
    ]);
    return result;
  } finally {
    pair.close();
  }
}
