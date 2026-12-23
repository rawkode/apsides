import { deepStrictEqual } from "node:assert/strict";
import { fixtures, Lab } from "./lab.ts";
import { compare, done } from "./engine.ts";
import { delivery } from "./delivery.ts";
import { capacity, previews } from "./operations.ts";
import { incidents, migrations } from "./recovery.ts";
import { workflow } from "./workflow.ts";
import { replay } from "./replay.ts";
import { routing } from "./routing.ts";
import { failover, recoveryDeadline } from "./failover.ts";
import { snapshot } from "./snapshot.ts";
import snapshotTraces from "../../../verification/traces/snapshot.json" with { type: "json" };
import routingTraces from "../../../verification/traces/routing.json" with { type: "json" };
import failoverTraces from "../../../verification/traces/failover.json" with { type: "json" };

const [directory, mode] = process.argv.slice(2);
if (!directory || process.argv.length - 2 > 2 || (mode !== undefined && mode !== "--compare")) {
  throw new Error("expected a local fixture directory and optional --compare");
}
const lab = new Lab(directory, mode === "--compare" ? compare : undefined);
async function run() {
  const isolation = await lab.checkIsolation();
  for (const id of Object.keys(fixtures) as (keyof typeof fixtures)[]) {
    deepStrictEqual(await lab.handlers.run(id, fixtures[id].input), fixtures[id].result);
  }
  const traces = {
    snapshot: await replay(lab, snapshotTraces, snapshot),
    routing: await replay(lab, routingTraces, routing),
    failover: await replay(lab, failoverTraces, failover),
  };
  const exercises = {
    delivery: await delivery(lab),
    previews: await previews(lab),
    capacity: await capacity(lab),
    incidents: await incidents(lab),
    migrations: await migrations(lab),
    recoveryDeadline: await recoveryDeadline(lab),
    workflow: await workflow(lab),
  };
  const vectors = Object.values(traces).flat();
  return {
    schemaVersion: 1,
    mode: "loopback-only",
    bun: Bun.version,
    irSha256: lab.handlers.irDigest,
    verified: lab.handlers.runs.size,
    invocations: Object.fromEntries(lab.handlers.runs),
    requests: lab.requests,
    vectors: vectors.length,
    steps: vectors.reduce((n, trace) => n + trace.steps, 0),
    denied: vectors.reduce((n, trace) => n + trace.denied.length, 0),
    isolation,
    traces,
    exercises,
  };
}
const report = await run().finally(() => lab.close());
if (mode === "--compare") done(report);
else console.log(JSON.stringify(report, null, 2));
