// Scenarios 5–6. Simulated gateway status, synthetic request counts and
// service probes are distinct observations. No HTTP request leaves the test.
import { deepStrictEqual, equal } from "node:assert/strict";
import { decide as blueGreen } from "../handlers/blue-green.ts";
import { decide as canary } from "../handlers/canary.ts";
import { candidate, capture, fixtures, matches, other, type Review, start } from "./observations.ts";

type Weight = 0 | 5 | 25 | 50 | 100;

class Gateway {
  readonly requests: Weight[] = [];
  generation = 1;
  ack = 1;
  observed: Weight;
  servedDigest = candidate;
  tls = true;
  blueReady = true;

  constructor(public desired: Weight) {
    this.observed = desired;
    this.servedDigest = desired === 0 ? other : candidate;
  }

  private request(weight: Weight) {
    this.requests.push(weight);
    this.generation++;
    this.desired = weight;
  }

  get acknowledged() {
    return this.ack === this.generation;
  }

  // Report success only after current acknowledgement AND a separate
  // matching read-back. A failed probe can request a return to retained
  // blue. Do not claim recovery until that new revision is verified.
  verify() {
    if (!this.acknowledged || this.desired !== this.observed) return "waiting";
    if (!this.tls || this.servedDigest !== (this.desired === 0 ? other : candidate)) {
      if (!this.blueReady || this.desired === 0) return "manual";
      this.request(0);
      return "rollback-requested";
    }
    return "verified";
  }

  greenReview() {
    const input = {
      ...fixtures["blue-green"].input,
      blueReady: String(this.blueReady),
      active: this.desired === 0 ? "blue" : "green",
      routeAcknowledged: String(this.acknowledged),
    };
    return capture(input, blueGreen(input), this.generation);
  }

  switchGreen(review: Review, now: number) {
    if (
      this.desired !== 0 || this.verify() !== "verified" || !matches(review, this.greenReview(), now) ||
      review.result.decision !== "switch-green"
    ) return "hold";
    this.request(100);
    return "requested";
  }

  canaryReview(p95: number) {
    const input = {
      ...fixtures.canary.input,
      weight: String(this.desired),
      stableWeight: String(100 - this.desired),
      routeAcknowledged: String(this.acknowledged),
      candidateP95Ms: String(p95),
      candidateRequests: String(this.observed * 200),
      liveStableRequests: String((100 - this.observed) * 200),
    };
    return capture(input, canary(input), this.generation);
  }

  advance(review: Review, currentP95: number, now: number) {
    if (
      !this.blueReady || this.desired === 0 ||
      !matches(review, this.canaryReview(currentP95), now)
    ) return "hold";
    if (review.result.decision === "hold") return "hold";
    if (this.verify() !== "verified") return "unverified";
    if (review.result.decision === "abort") {
      this.request(0);
      return "aborting";
    }
    if (review.result.decision === "complete" && this.desired === 100) return "complete";
    if (review.result.decision !== "advance" || this.desired === 100) return "hold";
    const next = ({ 5: 25, 25: 50, 50: 100 } as const)[this.desired];
    if (review.result.nextWeight !== String(next)) return "hold";
    this.request(next);
    return "requested";
  }
}

Deno.test("5 · gateway acceptance alone cannot confirm cutover or rollback", () => {
  for (const failure of ["wrong-digest", "bad-tls", "healthy"]) {
    const gateway = new Gateway(0);
    const review = gateway.greenReview();
    equal(gateway.switchGreen(review, start), "requested");
    equal(gateway.switchGreen(review, start), "hold");
    equal(gateway.verify(), "waiting");
    gateway.ack = gateway.generation;
    equal(gateway.verify(), "waiting");
    gateway.observed = 100;
    if (failure === "healthy") {
      gateway.servedDigest = candidate;
      equal(gateway.verify(), "verified");
      deepStrictEqual(gateway.requests, [100]);
      continue;
    }
    gateway.tls = failure !== "bad-tls";
    gateway.servedDigest = failure === "wrong-digest" ? other : candidate;
    equal(gateway.verify(), "rollback-requested");
    equal(gateway.verify(), "waiting");
    gateway.ack = gateway.generation;
    gateway.observed = 0;
    gateway.servedDigest = other;
    gateway.tls = true;
    equal(gateway.verify(), "verified");
    deepStrictEqual(gateway.requests, [100, 0]);
  }
});

Deno.test("5 · missing backup or stale review leaves traffic untouched", () => {
  const gateway = new Gateway(0);
  const review = gateway.greenReview();
  equal(gateway.switchGreen(review, start + 300), "hold");
  gateway.blueReady = false;
  equal(gateway.switchGreen(review, start), "hold");
  equal(gateway.switchGreen(gateway.greenReview(), start), "hold");
  deepStrictEqual(gateway.requests, []);
});

Deno.test("6 · canary waits for every traffic step, including the last one", () => {
  // The routing owner established 5% before starting the analysis.
  const gateway = new Gateway(5);
  for (const weight of [25, 50, 100] as const) {
    const review = gateway.canaryReview(210);
    equal(gateway.advance(review, 210, start), "requested");
    equal(gateway.desired, weight);
    equal(gateway.advance(review, 210, start), "hold");
    equal(gateway.advance(gateway.canaryReview(210), 210, start), "hold");
    gateway.ack = gateway.generation;
    equal(gateway.advance(gateway.canaryReview(210), 210, start), "hold");
    gateway.observed = weight;
  }
  equal(gateway.advance(gateway.canaryReview(210), 210, start), "complete");
  deepStrictEqual(gateway.requests, [25, 50, 100]);
});

Deno.test("6 · regression after review invalidates promotion and requires verified abort", () => {
  const gateway = new Gateway(25);
  const review = gateway.canaryReview(210);
  equal(gateway.advance(review, 300, start), "hold");
  equal(gateway.advance(gateway.canaryReview(300), 300, start), "aborting");
  equal(gateway.verify(), "waiting");
  gateway.ack = gateway.generation;
  gateway.observed = 0;
  gateway.servedDigest = other;
  equal(gateway.verify(), "verified");
  deepStrictEqual(gateway.requests, [0]);
});
