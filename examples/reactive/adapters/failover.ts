import { deepStrictEqual, equal } from "node:assert/strict";
import { DatabaseSync } from "node:sqlite";
import { fixtures, type Lab, read, start, status } from "./lab.ts";
import type { Adapter } from "./replay.ts";

// Two disposable journals, never a database client for a real cluster.
// The lab fence blocks new admissions. An already accepted write can
// still finish, which is why draining and copying the final row matter.
export function failover(lab: Lab): Adapter {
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
    assessedAt: 0,
    elapsed: 0,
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
          s.now += 300;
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
            sequence: String(s.epoch),
            lagSeconds: "0",
            primary: s.primary === 0 ? "failed" : "healthy",
            direction: s.primary === 0 ? "failover" : "failback",
            quorum: String(!s.partitioned),
            fenced: String(s.fenced),
            drained: String(s.drained),
            observedAt: String(s.now),
            asOf: String(s.now),
            expiresAt: String(s.now + 300),
          };
          const advice = await lab.handlers.run("failover", input);
          equal(advice.decision, "recommend-" + input.direction);
          s.assessment = s.epoch;
          s.assessedAt = s.now;
          s.expiry = Number(advice.expiresAt);
          s.elapsed = Number(input.elapsedSeconds);
          s.estimate = Number(input.recoveryEstimateSeconds);
          return true;
        }
        case "promote": {
          // Separate operator action on this disposable pair. Require
          // zero loss even if the advisory policy allows some lag.
          if (
            s.epoch !== epoch || epoch >= 3 || s.assessment !== epoch || s.partitioned ||
            s.pending || !s.fenced || !s.drained || s.now >= s.expiry ||
            s.elapsed + s.now - s.assessedAt + s.estimate > 300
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
  };
}
