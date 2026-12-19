import { deepStrictEqual, equal, ok, rejects } from "node:assert/strict";
import { createHash, X509Certificate } from "node:crypto";
import lock from "../apsides.lock.json" with { type: "json" };
import fixtures from "../fixtures.json" with { type: "json" };
import type { Data } from "../handlers/data.ts";
import type { compare } from "./engine.ts";
import { decide as config } from "../handlers/config.ts";
import { decide as slo } from "../handlers/slo.ts";
import { decide as supply } from "../handlers/supply-chain.ts";
import { decide as promotion } from "../handlers/promotion.ts";
import { decide as blue } from "../handlers/blue-green.ts";
import { decide as canary } from "../handlers/canary.ts";
import { decide as preview } from "../handlers/preview.ts";
import { decide as capacity } from "../handlers/capacity.ts";
import { decide as incident } from "../handlers/incident.ts";
import { decide as migration } from "../handlers/migration.ts";
import { decide as failover } from "../handlers/failover.ts";
import { decide as workflow } from "../handlers/workflow.ts";

export { fixtures };
export const candidate = fixtures.slo.input.subjectDigest;
export const stable = "sha256:" + "a".repeat(64);
export const start = Number(fixtures.slo.input.asOf);
type Scenario = keyof typeof fixtures;

const policies = {
  config,
  slo,
  "supply-chain": supply,
  promotion,
  "blue-green": blue,
  canary,
  preview,
  capacity,
  incident,
  migration,
  failover,
  workflow,
} satisfies Record<Scenario, (input: Data) => Data>;

function hash(bytes: string) {
  return createHash("sha256").update(bytes).digest("hex");
}

export class Handlers {
  readonly #bundles = new Map<Scenario, string>();
  readonly runs = new Map<Scenario, number>();
  readonly irDigest: string;

  constructor(directory: string, private readonly crossCheck?: typeof compare) {
    const read = (name: string) => Deno.readTextFileSync(directory + "/compiled/" + name);
    const bytes = read("ir.json");
    const ir = JSON.parse(bytes);
    this.irDigest = hash(bytes);
    equal(ir.schemaVersion, "apsides.dev/ir/v2");
    equal(ir.testOnly, false);
    equal(ir.domain.id, "shop-reactive");
    equal(ir.domain.clusterBinding, "stg-eu");
    equal(ir.domain.namespace, "shop-staging");
    equal(ir.reactions.length, 1);
    equal(ir.reactions[0].op, "rollout");
    equal(ir.reactions[0].target, "deployment-shop-reactive");
    deepStrictEqual(ir.reactions[0].inputs, ["config-result"]);
    deepStrictEqual(ir.provenance.inputs, lock.inputs);
    equal(ir.handlers.length, Object.keys(policies).length);
    for (const id of Object.keys(policies) as Scenario[]) {
      const handler = ir.handlers.find((h: { id: string }) => h.id === id);
      equal(handler.timeoutMillis, 1000);
      equal(handler.maxHeapBytes, 8 * 1024 * 1024);
      equal(handler.module, "handlers/" + id + ".ts");
      equal(handler.export, "handle");
      deepStrictEqual(handler.inputs, [id + "-input"]);
      deepStrictEqual(handler.outputs, [id + "-result"]);
      deepStrictEqual(handler.egress, []);
      equal(handler.trigger.input, id + "-input");
      equal(handler.trigger.kind, "input-changed");
      const code = read("controller/src/handlers/" + id + ".js");
      ok(code.length < 100_000);
      equal(hash(code), handler.bundleSha256);
      this.#bundles.set(id, code);
    }
  }

  // The caller must trust the local build. Artifact self-consistency is
  // checked here, while release signature verification belongs to CI.
  async run(id: Scenario, input: Data): Promise<Data> {
    const code = this.#bundles.get(id);
    ok(code);
    // Match compiler_core::digest((id, input)) for flat ConfigMap text.
    // A key list also preserves lexical ordering for numeric-looking names.
    const invocation = "sha256:" + hash(JSON.stringify([id, input], Object.keys(input).sort()));
    this.runs.set(id, (this.runs.get(id) ?? 0) + 1);
    const worker = new Worker(new URL("handler.worker.ts", import.meta.url).href, {
      type: "module",
      deno: { permissions: "none" },
    });
    let watchdog: ReturnType<typeof setTimeout> | undefined;
    try {
      const actual = await new Promise<Data | null>((resolve, reject) => {
        worker.onmessage = (event) => resolve(event.data);
        worker.onerror = (event) => {
          event.preventDefault();
          reject(new Error("isolated worker failed for " + id));
        };
        watchdog = setTimeout(() => reject(new Error("handler deadline")), 3000);
        worker.postMessage({ id, invocation, code, input });
      });
      this.crossCheck?.(id, invocation, input, actual);
      let expected: Data;
      try {
        expected = policies[id](input);
      } catch {
        equal(actual, null);
        throw new InvalidObservation();
      }
      deepStrictEqual(actual, expected, "compiled result differs from local policy for " + id);
      ok(actual);
      return actual;
    } finally {
      clearTimeout(watchdog);
      worker.terminate();
    }
  }
}

export class InvalidObservation extends Error {}

// Every listener binds a random IPv4 loopback port. Each closure owns its
// endpoint and a separate random bearer. Callers may supply only local paths.
export type Endpoint = (path: string, method?: "GET" | "POST" | "DELETE") => Promise<Response>;
export type Service = (path: string, method: string) => Response | Promise<Response>;
export const status = (code: number) => new Response(null, { status: code });

export class Lab {
  readonly handlers: Handlers;
  readonly #tls: { cert: string; key: string };
  readonly #client: Deno.HttpClient;
  readonly #servers: Deno.HttpServer<Deno.NetAddr>[] = [];
  readonly #errors: Error[] = [];
  requests = 0;

  constructor(directory: string, crossCheck?: typeof compare) {
    this.handlers = new Handlers(directory, crossCheck);
    const cert = Deno.readTextFileSync(directory + "/loopback.crt");
    const certificate = new X509Certificate(cert);
    equal(certificate.subject, "CN=reactive-loopback.invalid");
    equal(certificate.checkIP("127.0.0.1"), "127.0.0.1");
    equal(certificate.ca, false);
    this.#tls = { cert, key: Deno.readTextFileSync(directory + "/loopback.key") };
    this.#client = Deno.createHttpClient({ caCerts: [cert], http2: false });
  }

  service(handle: Service): Endpoint {
    const bearer = "Bearer " + crypto.randomUUID();
    const server = Deno.serve({
      ...this.#tls,
      hostname: "127.0.0.1",
      port: 0,
      onListen() {},
      onError: () => {
        this.#errors.push(new Error("loopback service failed"));
        return status(500);
      },
    }, (request) => {
      if (request.headers.get("authorization") !== bearer) return status(403);
      const url = new URL(request.url);
      if (
        url.hostname !== "127.0.0.1" || url.search ||
        request.headers.has("transfer-encoding") || Number(request.headers.get("content-length")) !== 0
      ) {
        return status(400);
      }
      this.requests++;
      return handle(url.pathname, request.method);
    });
    this.#servers.push(server);
    const origin = "https://127.0.0.1:" + server.addr.port;
    return (path, method = "GET") => {
      if (!/^\/[a-zA-Z0-9/-]*$/.test(path)) throw new Error("invalid local path");
      return fetch(origin + path, {
        method,
        client: this.#client,
        headers: { authorization: bearer },
        redirect: "error",
        signal: AbortSignal.timeout(5000),
      });
    };
  }

  async checkIsolation() {
    const endpoint = this.service((path, method) => {
      if (method !== "GET") return status(405);
      return path === "/" ? new Response("ready") : status(404);
    });
    const server = this.#servers.at(-1);
    ok(server);
    const origin = "https://127.0.0.1:" + server.addr.port;
    const options = () => ({ signal: AbortSignal.timeout(5000), redirect: "error" as const });
    // A fresh self-signed certificate must fail without the lab trust anchor.
    await rejects(
      fetch(origin, options()),
      (e: unknown) => e instanceof TypeError && /certificate|unknownissuer/i.test(String(e.cause)),
    );
    const denied = await fetch(origin, { ...options(), client: this.#client });
    equal(denied.status, 403);
    equal(await read(endpoint), "ready");
    await post(endpoint, "/", 405);
    return { untrustedTLS: "rejected", missingCredential: denied.status, writeToReadOnly: 405 };
  }

  async close() {
    await Promise.all(this.#servers.map((server) => server.shutdown()));
    this.#client.close();
    if (this.#errors.length) throw this.#errors[0];
  }
}

export async function read(endpoint: Endpoint, path = "/"): Promise<string> {
  const response = await endpoint(path);
  equal(response.status, 200, "unexpected read response to " + path);
  return await response.text();
}

export async function post(endpoint: Endpoint, path: string, expected = 204) {
  const response = await endpoint(path, "POST");
  await response.body?.cancel();
  equal(response.status, expected, "unexpected write response to " + path + ": " + response.status);
}
