import { test } from "bun:test";
// Scenarios 7–8. Simulated PR inventory, identity registry and fixed scaler.
import { deepStrictEqual, equal, ok } from "node:assert/strict";
import { decide as preview } from "../handlers/preview.ts";
import { decide as capacity } from "../handlers/capacity.ts";
import { candidate, capture, fixtures, matches, type Review, start } from "./observations.ts";

type Pull = { lifecycle: number; state: "open" | "closed"; trusted: boolean };
type Kind = "namespace" | "route" | "certificate";
const owned = ["namespace", "route", "certificate"] as const;

class Provisioner {
  serial = 0;
  readonly current = new Map<number, Pull>();
  readonly inventory = new Map<string, Record<Kind, string>>();
  readonly live = new Map<string, string>();
  readonly volumes = new Set<string>();

  read(pr: number, lifecycle: number, complete = true) {
    // A direct authoritative lookup is independent of list pagination.
    const current = this.current.get(pr);
    const input = {
      ...fixtures.preview.input,
      pr: String(pr),
      lifecycle: String(lifecycle),
      currentLifecycle: String(current?.lifecycle ?? lifecycle),
      currentHead: candidate,
      state: current?.state ?? "unknown",
      inventoryComplete: String(complete),
      trusted: String(current?.trusted === true),
    };
    return capture(input, preview(input), lifecycle);
  }

  reconcile(pr: number, lifecycle: number, proposal: Review) {
    const latest = this.read(pr, lifecycle);
    if (!matches(proposal, latest, start)) return "hold";
    const key = `shop-pr-${pr}-${lifecycle}`;
    const identities = this.inventory.get(key);
    if (identities && !owned.every((kind) => this.live.get(`${key}/${kind}`) === identities[kind])) return "hold";
    if (latest.result.decision === "present") {
      if (identities) return "existing";
      if (owned.some((kind) => this.live.has(`${key}/${kind}`))) return "hold";
      const ids = {
        namespace: `ns-${++this.serial}`,
        route: `rt-${++this.serial}`,
        certificate: `tls-${++this.serial}`,
      };
      this.inventory.set(key, ids);
      for (const kind of owned) this.live.set(`${key}/${kind}`, ids[kind]);
      return "created";
    }
    if (!identities || latest.result.decision !== "absent") return "hold";
    // Simulate an isolated retirement under exclusive ownership. A real
    // provisioner also needs a UID precondition on every API deletion.
    for (const kind of owned) this.live.delete(`${key}/${kind}`);
    this.inventory.delete(key);
    return "retired";
  }
}

test("7 · a missing page cannot retire a live preview, a full relist finds the missed close", () => {
  const p = new Provisioner();
  for (let pr = 42; pr <= 142; pr++) p.current.set(pr, { lifecycle: 3, state: "open", trusted: true });
  p.volumes.add("unrelated-data");
  for (const pr of [141, 142]) equal(p.reconcile(pr, 3, p.read(pr, 3)), "created");
  const firstPage = [...p.current.keys()].slice(0, 100);
  equal(firstPage.includes(142), false);
  equal(p.reconcile(142, 3, p.read(142, 3, false)), "hold");
  equal(p.live.size, 6);
  p.current.set(142, { lifecycle: 3, state: "closed", trusted: true });
  equal(p.reconcile(142, 3, p.read(142, 3)), "retired");
  equal(p.live.size, 3);
  ok([...p.live.keys()].every((key) => key.startsWith("shop-pr-141-3/")));
  ok(p.volumes.has("unrelated-data"));
});

test("7 · replacement UID, old close, concurrent lifecycle and untrusted fork stay isolated", () => {
  const p = new Provisioner();
  p.current.set(142, { lifecycle: 3, state: "open", trusted: true });
  equal(p.reconcile(142, 3, p.read(142, 3)), "created");
  p.current.set(142, { lifecycle: 3, state: "closed", trusted: true });
  const close = p.read(142, 3);
  p.live.set("shop-pr-142-3/route", "replacement-uid");
  equal(p.reconcile(142, 3, close), "hold");
  equal(p.live.size, 3);
  p.current.set(142, { lifecycle: 4, state: "open", trusted: true });
  equal(p.reconcile(142, 4, p.read(142, 4)), "created");
  const before = new Map(p.live);
  equal(p.reconcile(142, 3, close), "hold");
  p.current.set(143, { lifecycle: 1, state: "open", trusted: false });
  equal(p.reconcile(143, 1, p.read(143, 1)), "hold");
  deepStrictEqual(p.live, before);
});

class ScaleOwner {
  mode = "fixed";
  desired = 2;
  ready = 2;
  readyAt = 0;
  quota = 6;
  sampledAt = start;
  lastChange = Number(fixtures.capacity.input.lastChange);
  readonly writes: number[] = [];

  review() {
    const now = this.sampledAt;
    const input = {
      ...fixtures.capacity.input,
      current: String(this.desired),
      mode: this.mode,
      lastChange: String(this.lastChange),
      observedAt: String(now),
      asOf: String(now),
      expiresAt: String(now + 60),
    };
    return capture(input, capacity(input), this.writes.length + 1);
  }

  apply(review: Review, now: number) {
    if (
      !matches(review, this.review(), now) || this.mode !== "fixed" ||
      review.result.decision !== "propose"
    ) return "hold";
    const replicas = Number(review.result.replicas);
    if (!Number.isInteger(replicas) || replicas < 2 || replicas > Math.min(6, this.quota)) return "hold";
    this.writes.push(replicas);
    this.lastChange = now;
    this.desired = replicas;
    this.readyAt = now + 180;
    return "requested";
  }

  available(now: number) {
    if (now >= this.readyAt) this.ready = this.desired;
    return this.ready;
  }
}

test("8 · a missed warmup tick is recovered before demand, readiness lags the request", () => {
  const scaler = new ScaleOwner();
  const peak = Number(fixtures.capacity.input.peakStart);
  const late = peak - 240; // the first six minutes of the lead window were missed
  scaler.sampledAt = late;
  equal(scaler.apply(scaler.review(), late + 10), "requested");
  equal(scaler.available(late), 2);
  equal(scaler.available(peak - 1), 5);
  scaler.sampledAt = peak;
  equal(scaler.apply(scaler.review(), peak), "hold");
  const end = Number(fixtures.capacity.input.peakEnd);
  scaler.sampledAt = end;
  equal(scaler.apply(scaler.review(), end), "requested");
  deepStrictEqual(scaler.writes, [5, 2]);
});

test("8 · quota and HPA handoff veto a previously computed size", () => {
  const scaler = new ScaleOwner();
  const reviewed = scaler.review();
  equal(scaler.apply(reviewed, start + 60), "hold");
  scaler.quota = 4;
  equal(scaler.apply(reviewed, start), "hold");
  scaler.quota = 6;
  scaler.mode = "hpa";
  equal(scaler.apply(reviewed, start), "hold");
  equal(scaler.apply(scaler.review(), start), "hold");
  deepStrictEqual(scaler.writes, []);
});
