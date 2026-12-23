import { test } from "bun:test";
// Scenarios 11–12. Tabletop models only. There is no database, DNS,
// webhook receiver, command execution or production transition here.
import { deepStrictEqual, equal, ok } from "node:assert/strict";
import { decide as failover } from "../handlers/failover.ts";
import { decide as workflow } from "../handlers/workflow.ts";
import { capture, fixtures, matches, type Review, start } from "./observations.ts";

type Region = "east" | "west";

// A toy storage service checks the issuing region and epoch again at
// commit. Neither an expired lease nor a handler decision creates a fence.
class Regions {
  primary: Region = "east";
  epoch = 1;
  quorum = false;
  blocked = false;
  lagSeconds = 10;
  pending = new Set<string>();
  commits: Region[] = [];

  token() {
    return this.primary + "/" + this.epoch;
  }

  begin(token: string) {
    if (this.blocked || token !== this.token() || this.pending.has(token)) return false;
    this.pending.add(token);
    return true;
  }

  finish(token: string) {
    if (!this.pending.delete(token) || this.blocked || token !== this.token()) return false;
    this.commits.push(this.primary);
    return true;
  }

  review() {
    const input = {
      ...fixtures.failover.input,
      direction: this.primary === "east" ? "failover" : "failback",
      primary: this.primary === "east" ? "failed" : "healthy",
      quorum: String(this.quorum),
      lagSeconds: String(this.lagSeconds),
      fenced: String(this.blocked),
      drained: String(this.pending.size === 0),
    };
    return capture(input, failover(input), this.epoch);
  }

  // Represents a separate operator's tabletop step under an assumed
  // exclusive storage lock. The TypeScript handler cannot invoke it.
  simulateTransfer(proposal: Review, now: number) {
    const current = this.review();
    if (!this.quorum || !this.blocked || this.pending.size !== 0 || !matches(proposal, current, now)) return false;
    // Re-evaluate at consumption. A fresh signature can outlive the
    // remaining recovery budget, including the time needed to transfer.
    const elapsed = Number(current.input.elapsedSeconds) + now - Number(current.input.asOf);
    if (elapsed + Number(current.input.recoveryEstimateSeconds) > 300) return false;
    const required = this.primary === "east" ? "recommend-failover" : "recommend-failback";
    if (proposal.result.decision !== required) return false;
    this.primary = this.primary === "east" ? "west" : "east";
    this.epoch++;
    this.blocked = false;
    return true;
  }
}

test("11 · evidence age counts against the recovery deadline even while the review is fresh", () => {
  for (const age of [150, 151, 200]) {
    const regions = new Regions();
    regions.quorum = true;
    regions.blocked = true;
    const view = regions.review();
    equal(view.result.decision, "recommend-failover");
    equal(regions.simulateTransfer(view, start + age), age === 150);
    equal(regions.primary, age === 150 ? "west" : "east");
  }
});

test("11 · partition, in-flight write, replayed recommendation and failback", () => {
  const regions = new Regions();
  const old = regions.token();
  ok(regions.begin(old));
  const partition = regions.review();
  equal(partition.result.reason, "partition");
  equal(regions.simulateTransfer(partition, start), false);
  regions.quorum = true;
  equal(regions.simulateTransfer(regions.review(), start), false);
  regions.blocked = true;
  equal(regions.simulateTransfer(regions.review(), start), false);
  equal(regions.finish(old), false);
  const reviewed = regions.review();
  equal(regions.simulateTransfer(reviewed, start + 300), false);
  regions.lagSeconds = 31;
  equal(regions.simulateTransfer(reviewed, start), false);
  equal(regions.simulateTransfer(regions.review(), start), false);
  regions.lagSeconds = 10;
  ok(regions.simulateTransfer(regions.review(), start));
  equal(regions.begin(old), false);
  const west = regions.token();
  ok(regions.begin(west));
  ok(regions.finish(west));
  regions.blocked = true;
  equal(regions.simulateTransfer(regions.review(), start), false);
  regions.lagSeconds = 0;
  equal(regions.simulateTransfer(reviewed, start), false);
  ok(regions.simulateTransfer(regions.review(), start));
  // Even the original region's token is stale after the round trip.
  equal(regions.begin(old), false);
  equal(regions.begin(west), false);
  ok(regions.begin(regions.token()));
  ok(regions.finish(regions.token()));
  deepStrictEqual(regions.commits, ["west", "east"]);
});

type Branch = "tests" | "scan";
type Outcome = "succeeded" | "failed";
const branches = ["tests", "scan"] as const;

// A job API that remembers each step key across worker loss. Unresolved
// promises let the test choose exactly which branch completes first.
class Jobs {
  calls = new Map<string, PromiseWithResolvers<Outcome>>();

  start(key: string) {
    if (this.calls.has(key)) throw new Error("duplicate branch launch");
    this.calls.set(key, Promise.withResolvers<Outcome>());
  }

  finish(key: string, outcome: Outcome) {
    const call = this.calls.get(key);
    if (!call) throw new Error("missing branch");
    call.resolve(outcome);
  }
}

class Checkpoint {
  attempts = 0;
  revision = 1;
  states: Record<Branch, "queued" | "running" | Outcome | "unknown"> = { tests: "queued", scan: "queued" };
  resourceOwner = "none";
  branch = "main";
  authenticated = true;

  review() {
    const input = {
      ...fixtures.workflow.input,
      occurrenceId: `run-45-checkpoint-${this.revision}`,
      sequence: String(this.revision),
      attempts: String(this.attempts),
      ...this.states,
      branch: this.branch,
      authenticated: String(this.authenticated),
      temporaryResources: this.resourceOwner === "run-45"
        ? "reversible"
        : this.resourceOwner === "none"
        ? "none"
        : "unknown",
    };
    return capture(input, workflow(input), this.revision);
  }

  dispatch(jobs: Jobs) {
    const decision = this.review().result.decision;
    if (decision !== "fan-out" && decision !== "retry") return false;
    this.attempts++;
    this.resourceOwner = "run-45";
    for (const branch of branches) {
      if (this.states[branch] === "succeeded") continue;
      jobs.start(`${branch}-${this.attempts}`);
      this.states[branch] = "running";
    }
    this.revision++;
    return true;
  }

  // Resume by reading the outstanding job identity. Never launch a second
  // copy just because the worker lost its local promise.
  async observe(jobs: Jobs, branch: Branch) {
    if (this.states[branch] !== "running") return;
    const call = jobs.calls.get(`${branch}-${this.attempts}`);
    this.states[branch] = call ? await call.promise : "unknown";
    this.revision++;
  }

  compensate(review: Review) {
    if (
      !matches(review, this.review(), start) ||
      review.result.decision !== "compensate" || this.resourceOwner !== "run-45"
    ) return false;
    this.resourceOwner = "none";
    this.revision++;
    return true;
  }
}

test("12 · parallel checks resume after one reply, retry only failures and compensate once", async () => {
  const jobs = new Jobs();
  const first = new Checkpoint();
  ok(first.dispatch(jobs));
  deepStrictEqual([...jobs.calls.keys()], ["tests-1", "scan-1"]);
  const completed = first.observe(jobs, "tests");
  jobs.finish("tests-1", "succeeded");
  await completed;
  equal(first.review().result.decision, "wait");

  // Worker dies after one reply. The scan finishes before recovery.
  const persisted = structuredClone(first);
  jobs.finish("scan-1", "failed");
  const recovered = Object.assign(new Checkpoint(), persisted);
  equal(recovered.dispatch(jobs), false);
  await recovered.observe(jobs, "scan");
  for (const attempt of [2, 3]) {
    equal(recovered.review().result.decision, "retry");
    ok(recovered.dispatch(jobs));
    jobs.finish(`scan-${attempt}`, "failed");
    await recovered.observe(jobs, "scan");
  }
  deepStrictEqual([...jobs.calls.keys()], ["tests-1", "scan-1", "scan-2", "scan-3"]);
  const cleanup = recovered.review();
  equal(recovered.dispatch(jobs), false);
  ok(recovered.compensate(cleanup));
  equal(recovered.compensate(cleanup), false);
  equal(recovered.resourceOwner, "none");
});

test("12 · untrusted branches and unknown outcomes cannot cause jobs or unsafe cleanup", async () => {
  const jobs = new Jobs();
  const run = new Checkpoint();
  run.authenticated = false;
  equal(run.dispatch(jobs), false);
  run.authenticated = true;
  run.branch = "other";
  equal(run.dispatch(jobs), false);
  equal(jobs.calls.size, 0);
  run.branch = "main";
  ok(run.dispatch(jobs));
  jobs.calls.delete("scan-1"); // lost read-back, a repeat would be ambiguous
  await run.observe(jobs, "scan");
  equal(run.review().result.decision, "manual");
  equal(run.dispatch(jobs), false);
  equal(run.compensate(run.review()), false);
  equal(run.resourceOwner, "run-45");
});

test("12 · successful parallel branches join only when both results are present", async () => {
  const run = new Checkpoint();
  const jobs = new Jobs();
  ok(run.dispatch(jobs));
  const pending = branches.map((branch) => run.observe(jobs, branch));
  jobs.finish("scan-1", "succeeded");
  await pending[1];
  equal(run.review().result.decision, "wait");
  jobs.finish("tests-1", "succeeded");
  await Promise.all(pending);
  const joined = run.review();
  equal(joined.result.decision, "complete");
  equal(run.compensate(joined), false);
  equal(run.dispatch(jobs), false);
});
