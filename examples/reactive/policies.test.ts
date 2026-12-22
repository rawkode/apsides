import { deepStrictEqual, equal, throws } from "node:assert/strict";
import type { HandlerEvent, HandlerInput } from "@apsides/kubernetes/handler";
import fixtures from "./fixtures.json" with { type: "json" };
import { allowDryRun } from "./dry-run.ts";
import type { Data } from "./handlers/data.ts";
import * as config from "./handlers/config.ts";
import * as slo from "./handlers/slo.ts";
import * as supplyChain from "./handlers/supply-chain.ts";
import * as promotion from "./handlers/promotion.ts";
import * as blueGreen from "./handlers/blue-green.ts";
import * as canary from "./handlers/canary.ts";
import * as preview from "./handlers/preview.ts";
import * as capacity from "./handlers/capacity.ts";
import * as incident from "./handlers/incident.ts";
import * as migration from "./handlers/migration.ts";
import * as failover from "./handlers/failover.ts";
import * as workflow from "./handlers/workflow.ts";

type Scenario = keyof typeof fixtures;
const modules: { [S in Scenario]: { handle: (event: HandlerEvent<`${S}-input`>) => void } } = {
  config,
  slo,
  "supply-chain": supplyChain,
  promotion,
  "blue-green": blueGreen,
  canary,
  preview,
  capacity,
  incident,
  migration,
  failover,
  workflow,
};
const other = "sha256:" + "a".repeat(64);
const candidate = fixtures.slo.input.subjectDigest;

// Only mock the SDK's write boundary. Every test uses the actual export
// compiled by <On>. Missing capabilities (fetch, log) fail the test.
function run<K extends Scenario>(scenario: K, patch: Data = {}, delivery = "delivery-a"): Data {
  const id = `${scenario}-input` as const;
  const data = Object.freeze({ ...fixtures[scenario].input, ...patch });
  const inputs = Object.fromEntries<HandlerInput>([[id, { data }]]) as HandlerEvent<typeof id>["inputs"];
  const result: Record<string, string> = {};
  const handle = modules[scenario].handle;
  const api = Object.freeze({
    writeOutput(output: string, key: string, value: string) {
      equal(output, `${scenario}-result`);
      equal(Object.hasOwn(result, key), false);
      equal(typeof value, "string");
      result[key] = value;
    },
  });
  Object.defineProperty(globalThis, "apsides", { value: api, configurable: true });
  try {
    handle({ id: delivery, trigger: { kind: "input-changed", input: id }, inputs });
  } catch (error) {
    deepStrictEqual(result, {}, "nothing was written before validation failed");
    throw error;
  } finally {
    Reflect.deleteProperty(globalThis, "apsides");
  }
  return result;
}

for (const scenario of Object.keys(fixtures) as Scenario[]) {
  Deno.test(`${scenario} matches its full result on replay and rejects incompatible input`, () => {
    const expected = fixtures[scenario].result;
    deepStrictEqual(run(scenario), expected);
    deepStrictEqual(run(scenario, {}, "rescheduled"), expected);
    throws(() => run(scenario, { schemaVersion: "2" }), /unrecognized/);
    throws(() => run(scenario, { source: "other-tenant" }), /unrecognized/);
    throws(() => run(scenario, { command: "unsupported" }), /unexpected/);
    if (scenario === "config") return;
    throws(() => run(scenario, { sequence: "1e3" }), /invalid/);
    throws(() => run(scenario, { subjectDigest: "latest" }), /digest/);
    const { observedAt, expiresAt } = fixtures[scenario].input;
    equal(run(scenario, { asOf: expiresAt }).decision, "hold");
    equal(run(scenario, { asOf: String(Number(observedAt) - 1) }).decision, "hold");
    equal(run(scenario, { expiresAt: String(Number(observedAt) + 301) }).decision, "hold");
    if ("occurrenceId" in expected) {
      throws(() => run(scenario, { occurrenceId: "untrusted/source" }), /occurrence/);
      const newOccurrence = run(scenario, { occurrenceId: "retry-42" });
      deepStrictEqual(newOccurrence, { ...expected, occurrenceId: "retry-42" });
    }
  });
}

Deno.test("config normalizes equivalent edits and rejects unexpected flags before writing", () => {
  const effective = run("config");
  deepStrictEqual(run("config", { checkout: "TRUE", recommendations: " false " }), effective);
  deepStrictEqual(run("config", { checkout: "off" }), { ...effective, FEATURE_CHECKOUT: "false" });
  throws(() => run("config", { checkout: "true; run" }), /unrecognized/);
  throws(() => config.decide({ schemaVersion: "1", checkout: "off" }), /unexpected/);
});

Deno.test("SLO pairs windows, checks regression and requires samples and dwell", () => {
  const burn = run("slo", { shortErrors: "72", longErrors: "720" });
  equal(burn.decision, "freeze");
  equal(burn.shortBurnMilli, "14400");
  equal(run("slo", { shortErrors: "72", longErrors: "72" }).decision, "hold");
  equal(run("slo", { shortErrors: "21" }).reason, "inconsistent-windows");
  equal(run("slo", { shortRequests: "0", shortErrors: "0" }).shortBurnMilli, "unknown");
  equal(run("slo", { shortRequests: "999" }).reason, "insufficient-samples");
  equal(run("slo", { dwellSeconds: "299" }).reason, "dwell");
  equal(run("slo", { baselineForDigest: other }).reason, "wrong-baseline");
  equal(run("slo", { baselineErrors: "1" }).reason, "release-regression");
  throws(() => run("slo", { shortErrors: "5001" }), /exceed/);
});

Deno.test("SLO compares exact rates even when displayed milli-burn values coincide", () => {
  const small = {
    shortErrors: "1",
    shortRequests: "1000000",
    longErrors: "10",
    longRequests: "10000000",
    baselineErrors: "1",
    baselineRequests: "10000000",
  };
  const result = run("slo", small);
  equal(result.shortBurnMilli, result.baselineBurnMilli);
  equal(result.reason, "release-regression");
  equal(run("slo", { ...small, baselineErrors: "5" }).decision, "proceed");
  const boundary = {
    shortErrors: "144000",
    shortRequests: "10000000",
    longErrors: "288000",
    longRequests: "20000000",
  };
  equal(run("slo", boundary).decision, "freeze");
  const below = run("slo", { ...boundary, shortErrors: "143999" });
  equal(below.shortBurnMilli, "14400");
  equal(below.decision, "hold");
});

Deno.test("stopped publisher blocks the next dry run without an event", () => {
  const { input, result } = fixtures.slo;
  const now = Number(input.expiresAt) - 1;
  equal(allowDryRun(input, result, input, now), true);
  equal(allowDryRun(input, result, input, now + 1), false);
  equal(allowDryRun(input, result, input, NaN), false);
  equal(allowDryRun(undefined, result, input, now), false);
  equal(allowDryRun(input, undefined, input, now), false);
  equal(allowDryRun(input, result, { ...input, sequence: "22" }, now), false);
  equal(allowDryRun(input, result, { ...input, subjectDigest: other }, now), false);
  equal(allowDryRun(input, { ...result, extra: "unexpected" }, input, now), false);
  equal(allowDryRun({ ...input, shortErrors: "5001" }, result, input, now), false);
  equal(allowDryRun({ ...input, longErrors: "200" }, result, input, now), false);
});

Deno.test("a supply exception must cover this digest and the whole decision lifetime", () => {
  const waiver = {
    high: "2",
    exceptionForDigest: candidate,
    exceptionUntil: fixtures["supply-chain"].input.expiresAt,
  };
  equal(run("supply-chain", waiver).decision, "eligible");
  for (
    const patch of [
      { revoked: "true" },
      { signatureValid: "false" },
      { trustedBuilder: "false" },
      { critical: "1" },
      { high: "3" },
      { exceptionForDigest: other },
      { exceptionUntil: String(Number(waiver.exceptionUntil) - 1) },
    ]
  ) equal(run("supply-chain", { ...waiver, ...patch }).decision, "deny");
  equal(run("supply-chain", { verifiedDigest: other }).decision, "hold");
});

Deno.test("promotion enforces both staging receipts, requested wave and digest-specific approval", () => {
  const production = { requested: "production", preprodDigest: candidate };
  equal(run("promotion", { stgEuDigest: "none", stgUsDigest: "none", requested: "staging" }).next, "staging");
  for (
    const patch of [
      { qaDigest: "none" },
      { stgEuDigest: "none" },
      { stgUsDigest: "none" },
      { stgUsDigest: other },
      { slo: "freeze" },
      { testsPassed: "false" },
      { requested: "production" },
      { preprodDigest: candidate },
      production,
      { ...production, productionApproval: other },
      { ...production, productionApproval: candidate, productionDigest: candidate },
    ]
  ) equal(run("promotion", patch).next, "none");
  equal(run("promotion", { ...production, productionApproval: candidate }).next, "production");
});

Deno.test("blue-green requires a verified route, reference and candidate, including after cutover", () => {
  for (
    const patch of [
      { candidateDigest: other },
      { routeAcknowledged: "false" },
      { blueReady: "false" },
      { greenRequests: "999" },
      { blueErrors: "500" },
    ]
  ) equal(run("blue-green", patch).decision, "hold");
  for (const patch of [{ greenReady: "false" }, { smokePassed: "false" }, { greenErrors: "20" }]) {
    equal(run("blue-green", patch).decision, "retain-blue");
    equal(run("blue-green", { ...patch, active: "green" }).decision, "rollback-blue");
  }
  equal(run("blue-green", { active: "green" }).decision, "keep-green");
  // A rise from 0.4% to exactly 0.9% must hit the 0.5 point threshold.
  equal(run("blue-green", { blueErrors: "200", greenErrors: "18" }).decision, "retain-blue");
  equal(run("blue-green", { blueErrors: "200", greenErrors: "17" }).decision, "switch-green");
  throws(() => run("blue-green", { blueErrors: "50001" }), /exceed/);
});

Deno.test("canary advances one verified weight at a time, then completes", () => {
  for (const [weight, nextWeight] of [[5, "25"], [25, "50"], [50, "100"], [100, "none"]] as const) {
    const result = run("canary", {
      weight: String(weight),
      stableWeight: String(100 - weight),
      candidateRequests: String(weight * 200),
      liveStableRequests: String((100 - weight) * 200),
    });
    equal(result.decision, weight === 100 ? "complete" : "advance");
    equal(result.nextWeight, nextWeight);
  }
  throws(() => run("canary", { weight: "75" }), /unrecognized/);
});

Deno.test("canary holds on missing evidence and aborts on measured regression even before dwell", () => {
  for (
    const patch of [
      { stableWeight: "90" },
      { candidateDigest: other },
      { routeAcknowledged: "false" },
      { liveStableRequests: "7000" },
      { dwellSeconds: "299" },
      { stableRequests: "999" },
      { weight: "100", stableWeight: "0", liveStableRequests: "1" },
    ]
  ) equal(run("canary", patch).decision, "hold");
  for (const patch of [{ candidateErrors: "7" }, { candidateP95Ms: "251" }]) {
    const result = run("canary", { ...patch, dwellSeconds: "10" });
    equal(result.decision, "abort");
    equal(result.nextWeight, "0");
  }
  equal(run("canary", { candidateP95Ms: "250" }).decision, "advance");
});

Deno.test("preview decisions cannot substitute a missing page or stale close for authoritative inventory", () => {
  const close = { state: "closed" };
  equal(run("preview", close).decision, "absent");
  equal(run("preview", { leaseUntil: fixtures.preview.input.asOf }).decision, "absent");
  for (
    const patch of [
      { state: "unknown" },
      { ...close, inventoryComplete: "false" },
      { ...close, currentLifecycle: "4" },
      { ...close, currentHead: other },
      { trusted: "false" },
      { profile: "privileged" },
      { quotaAvailable: "false" },
    ]
  ) equal(run("preview", patch).decision, "hold");
  const replacement = run("preview", { lifecycle: "4", currentLifecycle: "4" });
  equal(replacement.decision, "present");
  equal(replacement.lifecycle, "4");
  throws(() => run("preview", { repository: "someone-else" }), /unrecognized/);
});

Deno.test("capacity catches a missed peak tick, keeps the floor and delegates HPA", () => {
  const now = Number(fixtures.capacity.input.asOf);
  const missedTick = { peakStart: String(now - 30) };
  equal(run("capacity", missedTick).replicas, "5");
  equal(run("capacity", { ...missedTick, current: "5" }).decision, "steady");
  equal(run("capacity", { ...missedTick, mode: "hpa" }).replicas, "none");
  equal(run("capacity", { loadRps: "601" }).reason, "capacity-review");
  equal(run("capacity", { loadRps: "600" }).replicas, "6");
  const quiet = { ...missedTick, peakEnd: String(now), loadRps: "0" };
  equal(run("capacity", { ...quiet, current: "0" }).replicas, "2");
  equal(run("capacity", { ...quiet, current: "5", lastChange: String(now - 299) }).reason, "cooldown");
  equal(run("capacity", { ...quiet, current: "5", lastChange: String(now - 300) }).replicas, "2");
  equal(run("capacity", { current: "5", peakStart: String(now + 601) }).reason, "upcoming-peak");
});

Deno.test("incident correlations preserve the case key and suppress repeated remediation", () => {
  const duplicate = run("incident", { alreadyRecorded: "true" });
  equal(duplicate.caseKey, fixtures.incident.input.fingerprint);
  equal(duplicate.decision, "duplicate");
  equal(duplicate.remediation, "none");
  equal(run("incident", { diagnosticsDigest: other }).decision, "hold");
  equal(run("incident", { activeDigest: other }).decision, "hold");
  equal(run("incident", { failures: "249" }).decision, "record");
  equal(run("incident", { rolloutInProgress: "false" }).remediation, "none");
  equal(run("incident", { durationSeconds: "59" }).decision, "hold");
  throws(() => run("incident", { failures: "5001" }), /exceed/);
});

Deno.test("migration checks version, checksum, restore evidence and separate destructive approval", () => {
  const { checksum } = fixtures.migration.input;
  const contract = {
    phase: "contract",
    expansionComplete: "true",
    oldReaders: "0",
    destructiveApproval: checksum,
  };
  equal(run("migration", contract).decision, "propose");
  for (
    const patch of [
      { version: "9" },
      { expansionComplete: "false" },
      { oldReaders: "1" },
      { destructiveApproval: "none" },
      { destructiveApproval: other },
      { restoreTested: "false" },
      { compatible: "false" },
    ]
  ) equal(run("migration", { ...contract, ...patch }).decision, "hold");
  const ledger = { currentVersion: "8", appliedChecksum: checksum };
  equal(run("migration", ledger).decision, "already-applied");
  equal(run("migration", { ...ledger, ambiguous: "true" }).decision, "manual");
  equal(run("migration", { ...ledger, appliedChecksum: other }).decision, "manual");
  equal(run("migration", { appliedChecksum: checksum }).decision, "manual");
});

Deno.test("failover model stops on partitions, unproven drain, excess lag and unsafe failback", () => {
  for (
    const patch of [
      { primary: "unknown" },
      { quorum: "false" },
      { drained: "false" },
      { fenced: "false" },
      { standbyReady: "false" },
      { lagSeconds: "31" },
      { recoveryEstimateSeconds: "271" },
      { primary: "healthy" },
    ]
  ) equal(run("failover", patch).decision, "hold");
  equal(run("failover", { lagSeconds: "30", recoveryEstimateSeconds: "270" }).decision, "recommend-failover");
  const restored = { direction: "failback", primary: "healthy" };
  equal(run("failover", restored).decision, "hold");
  equal(run("failover", { ...restored, lagSeconds: "0" }).decision, "recommend-failback");
});

Deno.test("workflow joins fixed branches, requires safe compensation and replays a checkpoint", () => {
  const start = { attempts: "0", tests: "queued", scan: "queued", temporaryResources: "none" };
  equal(run("workflow", start).decision, "fan-out");
  for (const patch of [{ branch: "other" }, { authenticated: "false" }, { checkpointDigest: other }]) {
    equal(run("workflow", { ...start, ...patch }).decision, "hold");
  }
  equal(run("workflow", { tests: "running" }).decision, "wait");
  equal(run("workflow", { scan: "succeeded" }).decision, "complete");
  equal(run("workflow", { attempts: "2" }).decision, "retry");
  equal(run("workflow", { tests: "unknown" }).decision, "manual");
  equal(run("workflow", { temporaryResources: "unknown" }).decision, "manual");
  equal(run("workflow", { temporaryResources: "none" }).decision, "manual");
  equal(run("workflow", { attempts: "0" }).decision, "manual");
  throws(() => run("workflow", { attempts: "4" }), /invalid/);
});
