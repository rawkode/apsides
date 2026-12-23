import { test } from "bun:test";
// Scenarios 1–4. Every write below affects a local object in this test.
import { deepStrictEqual, equal, notEqual } from "node:assert/strict";
import { createHash } from "node:crypto";
import { allowDryRun } from "../dry-run.ts";
import { decide as normalize } from "../handlers/config.ts";
import type { Data } from "../handlers/data.ts";
import { decide as promote } from "../handlers/promotion.ts";
import { decide as burn } from "../handlers/slo.ts";
import { decide as verify } from "../handlers/supply-chain.ts";
import { candidate, capture, fixtures, matches, other, start } from "./observations.ts";

// A content fingerprint for the simulation. The actual native revision
// format belongs to the controller.
function hash(data: Data) {
  return createHash("sha256").update(JSON.stringify(Object.entries(data).sort())).digest("hex");
}

type Workload = {
  uid: string;
  output?: { revision: string; flags: Data };
  template?: string;
  serving: string[];
  checkpoints: number;
  writes: number;
};

function reconcile(cluster: Workload, source: Data | undefined, pinnedUid: string) {
  if (!source || cluster.uid !== pinnedUid) return "blocked";
  const revision = hash(source);
  if (cluster.output?.revision !== revision) {
    try {
      cluster.output = { revision, flags: normalize(source) };
      cluster.checkpoints++;
    } catch {
      return "invalid";
    }
  }
  const desired = hash(cluster.output.flags);
  if (cluster.template !== desired) {
    cluster.template = desired;
    cluster.writes++;
  }
  return cluster.serving.length === 2 && cluster.serving.every((replica) => replica === desired)
    ? "ready"
    : "rolling";
}

test("1 · effective flags change once, survive invalid edits and converge across restart", () => {
  const { input, result } = fixtures.config;
  const old = { ...input, checkout: "off" };
  const before = hash(normalize(old));
  const cluster: Workload = {
    uid: "deployment-1",
    output: { revision: hash(old), flags: normalize(old) },
    template: before,
    serving: [before, before],
    checkpoints: 0,
    writes: 0,
  };
  const desired = hash(result);
  notEqual(before, desired);
  equal(reconcile(cluster, input, "deployment-1"), "rolling");
  cluster.serving[0] = desired;
  equal(reconcile(cluster, input, "deployment-1"), "rolling");
  cluster.serving[1] = desired;
  equal(reconcile(cluster, input, "deployment-1"), "ready");
  const equivalent = { ...input, checkout: "TRUE", recommendations: "false" };
  equal(reconcile(cluster, equivalent, "deployment-1"), "ready");
  equal(cluster.checkpoints, 2);
  equal(cluster.writes, 1);
  const restarted = structuredClone(cluster);
  equal(reconcile(restarted, equivalent, "deployment-1"), "ready");
  equal(reconcile(restarted, { ...input, checkout: "invalid" }, "deployment-1"), "invalid");
  equal(reconcile(restarted, undefined, "deployment-1"), "blocked");
  equal(reconcile(restarted, old, "deployment-2"), "blocked");
  deepStrictEqual(restarted, cluster);
});

type Request = typeof fixtures.promotion.input;

// The Git owner holds the verified release receipts, scheduled observations,
// protected request and branch head separately from the handler's proposal.
// A single atomic map update models a commit with an idempotency key.
class ReleaseOwner {
  generation = 7;
  head = 100;
  metrics = { ...fixtures.slo.input };
  registry = { ...fixtures["supply-chain"].input };
  request: Request = { ...fixtures.promotion.input };
  readonly commits = new Map<string, { request: Request; wave: string }>();

  review() {
    return {
      head: this.head,
      metrics: capture(this.metrics, burn(this.metrics), this.generation),
      registry: capture(this.registry, verify(this.registry), this.generation),
      promotion: capture(this.request, promote(this.request), this.generation),
    };
  }

  merge(review: ReturnType<ReleaseOwner["review"]>, now: number, loseAck = false) {
    const id = this.request.source + "/" + this.request.occurrenceId;
    const previous = this.commits.get(id);
    if (previous) {
      return hash(previous.request) === hash(this.request) &&
          hash(previous.request) === hash(review.promotion.input)
        ? "already-merged"
        : "quarantine";
    }
    const current = this.review();
    if (
      review.head !== current.head ||
      !matches(review.metrics, current.metrics, now) ||
      !matches(review.registry, current.registry, now) ||
      !matches(review.promotion, current.promotion, now)
    ) return "hold";
    if (
      !allowDryRun(this.metrics, review.metrics.result, {
        sequence: this.metrics.sequence,
        subjectDigest: candidate,
      }, now)
    ) return "hold";
    if (
      this.registry.subjectDigest !== candidate || current.registry.result.decision !== "eligible" ||
      this.request.subjectDigest !== candidate || current.promotion.result.decision !== "propose" ||
      current.promotion.result.next !== this.request.requested
    ) return "hold";
    this.commits.set(id, { request: { ...this.request }, wave: this.request.requested });
    this.head++;
    return loseAck ? "unknown" : "merged";
  }
}

test("2 · a stopped or burning metrics feed cannot authorize an old green promotion", () => {
  const owner = new ReleaseOwner();
  const green = owner.review();
  equal(owner.merge(green, Number(owner.metrics.expiresAt)), "hold");
  owner.metrics = { ...owner.metrics, sequence: "22", shortErrors: "100", longErrors: "1000" };
  equal(owner.merge(green, start), "hold");
  equal(owner.merge(owner.review(), start), "hold");
  equal(owner.commits.size, 0);
  owner.metrics = { ...fixtures.slo.input, sequence: "23" };
  equal(owner.merge(owner.review(), start), "merged");
});

test("3 · a revoked digest or expired waiver stops the Git owner despite earlier approval", () => {
  const owner = new ReleaseOwner();
  const approved = owner.review();
  owner.registry = { ...owner.registry, sequence: "18", revoked: "true" };
  equal(owner.merge(approved, start), "hold");
  equal(owner.merge(owner.review(), start), "hold");
  owner.registry = {
    ...owner.registry,
    sequence: "19",
    revoked: "false",
    high: "2",
    exceptionForDigest: candidate,
    exceptionUntil: String(start + 30),
  };
  equal(owner.merge(owner.review(), start), "hold");
  equal(owner.commits.size, 0);
  owner.registry = { ...owner.registry, sequence: "20", exceptionUntil: owner.registry.expiresAt };
  equal(owner.merge(owner.review(), start), "merged");
});

test("4 · stale branch, generation and forged review leave all waves untouched", () => {
  const owner = new ReleaseOwner();
  const first = owner.review();
  owner.head++;
  equal(owner.merge(first, start), "hold");
  const second = owner.review();
  owner.generation++;
  equal(owner.merge(second, start), "hold");
  const review = owner.review();
  const forged = { ...review.promotion, result: { ...review.promotion.result, next: "production" } };
  equal(owner.merge({ ...review, promotion: forged }, start), "hold");
  equal(owner.commits.size, 0);
});

test("4 · wave receipts, replay after lost acknowledgement and separate production approval", () => {
  const owner = new ReleaseOwner();
  owner.request = { ...owner.request, requested: "staging", stgEuDigest: "none", stgUsDigest: "none" };
  const request = owner.review();
  equal(owner.merge(request, start, true), "unknown");
  equal(owner.merge(request, start), "already-merged");
  owner.request = { ...owner.request, requested: "pre-production", stgEuDigest: candidate };
  equal(owner.merge(owner.review(), start), "quarantine");
  owner.request = { ...owner.request, sequence: "38", occurrenceId: "release-38" };
  equal(owner.merge(owner.review(), start), "hold");
  owner.request = { ...owner.request, sequence: "39", occurrenceId: "release-39", stgUsDigest: other };
  equal(owner.merge(owner.review(), start), "hold");
  owner.request = { ...owner.request, sequence: "40", occurrenceId: "release-40", stgUsDigest: candidate };
  equal(owner.merge(owner.review(), start), "merged");
  owner.request = {
    ...owner.request,
    sequence: "41",
    occurrenceId: "release-41",
    requested: "production",
    preprodDigest: candidate,
  };
  equal(owner.merge(owner.review(), start), "hold");
  owner.request = { ...owner.request, sequence: "42", occurrenceId: "release-42", productionApproval: candidate };
  equal(owner.merge(owner.review(), start), "merged");
  deepStrictEqual([...owner.commits.values()].map((item) => item.wave), [
    "staging",
    "pre-production",
    "production",
  ]);
});
