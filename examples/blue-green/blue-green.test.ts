import blueGreen from "./blue-green.ts";
import type { DeploymentResource, DeploymentVariant, MiddlewareContext, ResourceRef, ServiceHandle } from "@apsides/kubernetes";

type Config = { service: ResourceRef<"Service">; preview: ResourceRef<"Service">; prometheus: string; maxErrorRate: number; minRequests: number };

function fixture(active: "green" | "blue" | undefined, responses: unknown[] = [], status = 200) {
  const calls: string[] = [];
  const ref = {} as ResourceRef<"Service">;
  const previewRef = {} as ResourceRef<"Service">;
  const variant = (id: "green" | "blue"): DeploymentVariant => ({
    id, name: `deploy-${id}`, revision: `revision-${id}`,
    async apply(overrides) { calls.push(`${id}.apply:${overrides?.replicas ?? "desired"}`); },
    async ready() { calls.push(`${id}.ready`); },
  });
  const green = variant("green"), blue = variant("blue");
  const service: ServiceHandle = {
    async target(candidates) { calls.push("service.target"); return candidates.find(item => item.id === active); },
    async routeTo(target) { calls.push(`service.route:${target.id}`); },
  };
  const preview: ServiceHandle = {
    async target() { throw new Error("unexpected preview target lookup"); },
    async routeTo(target) { calls.push(`preview.route:${target.id}`); },
  };
  const ctx = {
    config: { service: ref, preview: previewRef, prometheus: "https://prometheus.example.com", maxErrorRate: 0.01, minRequests: 100 },
    target: { replicas: 3, variants: () => [green, blue] },
    resource: (reference: ResourceRef<"Service">) => reference === ref ? service : preview,
    async sleep(ms: number) { calls.push(`sleep:${ms}`); },
    async fetch(url: string) {
      calls.push(`fetch:${decodeURIComponent(url)}`);
      return { ok: status >= 200 && status < 300, status, json: async () => responses.shift(), text: async () => "" };
    },
  } as unknown as MiddlewareContext<DeploymentResource, Config>;
  return { calls, ctx };
}

function sample(value: string): unknown {
  return { status: "success", data: { resultType: "vector", result: [{ value: [1, value] }] } };
}

function assert(condition: boolean, message: string): void {
  if (!condition) throw new Error(message);
}

Deno.test("bootstrap applies the requested size and routes without a preview", async () => {
  const { ctx, calls } = fixture(undefined);
  await blueGreen(ctx);
  assert(calls.join(",") === "service.target,green.apply:desired,green.ready,service.route:green", calls.join(","));
});

Deno.test("invalid thresholds fail before a Deployment is touched", async () => {
  for (const [minRequests, maxErrorRate] of [[0, 0.01], [1.5, 0.01], [Number.MAX_SAFE_INTEGER + 1, 0.01], [NaN, 0.01], [100, -1], [100, 2], [100, NaN], [100, Infinity]]) {
    const { ctx, calls } = fixture(undefined);
    const invalid = { ...ctx, config: { ...ctx.config, minRequests: minRequests!, maxErrorRate: maxErrorRate! } };
    let failed = false;
    try { await blueGreen(invalid); } catch { failed = true; }
    assert(failed && calls.length === 0, calls.join(","));
  }
});

Deno.test("passing preview is scaled and ready before production switches", async () => {
  for (const rate of ["0.005", "0.01"]) {
    const { ctx, calls } = fixture("green", [sample(rate)]);
    await blueGreen(ctx);
    assert(calls[1] === "blue.apply:1" && calls[2] === "blue.ready" && calls[3] === "preview.route:blue", calls.join(","));
    assert(calls[4] === "sleep:120000", calls.join(","));
    assert(calls[5]?.includes('deployment="deploy-blue",revision="revision-blue"'), calls.join(","));
    assert(calls[5]?.includes(" >= 100)"), calls.join(","));
    assert(calls.slice(-3).join(",") === "blue.apply:desired,blue.ready,service.route:blue", calls.join(","));
  }
});

Deno.test("bad or missing metrics leave production on its current variant", async () => {
  const malformed = [
    sample("0.05"), sample("1.5"), sample("-1"), sample("NaN"), sample("Infinity"), sample(""), sample(" "),
    null, { status: "error" }, { status: "success", data: { resultType: "scalar", result: [] } },
    { status: "success", data: { resultType: "vector", result: [] } },
    { status: "success", data: { resultType: "vector", result: [{ value: [1, "0"] }, { value: [1, "0"] }] } },
    { status: "success", data: { resultType: "vector", result: [{ value: [0, "0"] }] } },
    { status: "success", data: { resultType: "vector", result: [{ value: [1, null] }] } },
  ];
  for (const [response, status] of [...malformed.map(value => [value, 200] as const), [sample("0"), 503] as const]) {
    const { ctx, calls } = fixture("green", [response], status);
    let failed = false;
    try { await blueGreen(ctx); } catch { failed = true; }
    assert(failed, "expected preview to fail");
    assert(!calls.some(call => call.startsWith("service.route:")), calls.join(","));
    assert(!calls.includes("blue.apply:desired"), calls.join(","));
  }
});
