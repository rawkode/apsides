import { deepStrictEqual, equal } from "node:assert/strict";
import { isDeepStrictEqual } from "node:util";
import { allowDryRun } from "../dry-run.ts";
import type { Data } from "../handlers/data.ts";
import { candidate, fixtures, InvalidObservation, type Lab, post, read, stable, start, status } from "./lab.ts";
import type { Adapter } from "./replay.ts";

const disabled = { ...fixtures.config.result, FEATURE_CHECKOUT: "false" };
const rawInputs = ["off", " On ", "TRUE", "invalid"].map((checkout) => ({ ...fixtures.config.input, checkout }));

export function snapshot(lab: Lab): Adapter {
  const store = {
    source: 0,
    checkpoint: 0,
    outputUid: 1,
    deploymentUid: 1,
    output: disabled as Data,
    deployed: disabled as Data,
    commits: 0,
    rollouts: 0,
    gates: 0,
  };
  const worker = { up: true, watching: true, seen: 0, queued: -1, failed: false };
  const metrics = {
    now: start,
    sequence: 0,
    input: undefined as Data | undefined,
    result: undefined as Data | undefined,
  };
  // The control API and storefront read-back have distinct endpoints.
  const backend = lab.service((path) => path === "/flags" ? Response.json(store.deployed) : status(404));
  const owner = lab.service(async (path, method) => {
    if (method === "GET" && path === "/level") return new Response(String(store.source));
    if (method !== "POST") return status(405);
    if (path === "/commit") {
      const input = rawInputs[worker.queued];
      if (!worker.up || !worker.watching || !input || store.outputUid !== 1) return status(409);
      let flags;
      try {
        flags = await lab.handlers.run("config", input);
      } catch (error) {
        if (error instanceof InvalidObservation) return status(422);
        throw error;
      }
      store.output = flags;
      store.checkpoint = worker.queued;
      store.commits++;
      return status(204);
    }
    if (path === "/rollout") {
      if (
        !worker.up || !worker.watching || worker.seen === -1 || worker.queued !== -1 ||
        store.outputUid !== 1 || store.deploymentUid !== 1 ||
        isDeepStrictEqual(store.output, store.deployed)
      ) return status(409);
      store.deployed = store.output;
      store.rollouts++;
      return status(204);
    }
    if (path === "/gate") {
      if (
        !allowDryRun(metrics.input, metrics.result, {
          subjectDigest: candidate,
          sequence: String(metrics.sequence),
        }, metrics.now)
      ) return status(409);
      store.gates++;
      return status(204);
    }
    return status(404);
  });
  return {
    state: () => ({ ...store, ...worker, metrics }),
    evidence: () => ({
      commits: store.commits,
      rollouts: store.rollouts,
      gates: store.gates,
      checkout: store.deployed.FEATURE_CHECKOUT,
      deploymentUid: store.deploymentUid,
    }),
    async step(command, raw = -1) {
      switch (command) {
        case "edit":
          store.source = raw;
          return true;
        case "disconnect":
        case "crash":
          if (!worker.up) return false;
          worker.up = command === "disconnect";
          worker.watching = false;
          worker.queued = worker.seen = -1;
          return true;
        case "recover":
          if (worker.up) return false;
          worker.up = true;
          return true;
        case "relist":
          if (!worker.up) return false;
          worker.watching = true;
          worker.seen = Number(await read(owner, "/level"));
          worker.queued = worker.seen === store.checkpoint ? -1 : worker.seen;
          worker.failed = worker.seen === -1;
          return true;
        case "replaceDeployment":
          store.deploymentUid++;
          return true;
        case "replaceOutput":
          store.outputUid++;
          return true;
        case "commit": {
          const reply = await owner("/commit", "POST");
          if (reply.status === 409 || reply.status === 422) return false;
          equal(reply.status, 204);
          worker.queued = -1;
          worker.failed = false;
          return true;
        }
        case "failHandler":
          await post(owner, "/commit", 422);
          worker.failed = true;
          return true;
        case "rollout": {
          const reply = await owner("/rollout", "POST");
          if (reply.status === 409) return false;
          equal(reply.status, 204);
          deepStrictEqual(JSON.parse(await read(backend, "/flags")), store.output);
          return true;
        }
        case "expire":
          metrics.now += 300;
          return true;
        case "good":
        case "burn":
        case "other": {
          const subject = command === "other" ? stable : candidate;
          metrics.input = {
            ...fixtures.slo.input,
            sequence: String(++metrics.sequence),
            observedAt: String(metrics.now),
            asOf: String(metrics.now),
            expiresAt: String(metrics.now + 300),
            subjectDigest: subject,
            baselineForDigest: subject,
            ...(command === "burn" ? { shortErrors: "100", longErrors: "1000" } : {}),
          };
          return true;
        }
        case "recommend":
          if (!worker.up || !metrics.input) return false;
          metrics.result = await lab.handlers.run("slo", metrics.input);
          return true;
        case "gate": {
          const reply = await owner("/gate", "POST");
          if (reply.status === 409) return false;
          equal(reply.status, 204);
          return true;
        }
        default:
          throw new Error("unsupported snapshot command");
      }
    },
  };
}
