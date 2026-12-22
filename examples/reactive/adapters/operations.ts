import { deepStrictEqual, equal } from "node:assert/strict";
import { candidate, type Endpoint, fixtures, type Lab, post, read, start, status } from "./lab.ts";

// 7. Independent PR inventory and ingress. Each reviewed preview is
// restricted to this synthetic repository, PR number and lifecycle.
export async function previews(lab: Lab) {
  const current = new Map([
    [142, { lifecycle: 3, open: true, trusted: true }],
    [143, { lifecycle: 1, open: true, trusted: true }],
    [144, { lifecycle: 1, open: true, trusted: false }],
  ]);
  const inventory = lab.service((path) => Response.json(current.get(Number(path.slice(1))) ?? null));
  const routes = new Map<string, { uid: number; backend: Endpoint }>();
  const expected = new Map<string, number>();
  let sequence = 0;
  const ingress = lab.service(async (path) => {
    const route = routes.get(path);
    return route ? await route.backend("/") : status(404);
  });
  const owner = lab.service(async (path, method) => {
    const match = /^\/shop-(142|143|144)-([134])$/.exec(path);
    if (!match || method !== "POST") return status(405);
    const pr = Number(match[1]);
    const lifecycle = Number(match[2]);
    const live = JSON.parse(await read(inventory, "/" + pr));
    if (!live) return status(409);
    const revision = ++sequence;
    const result = await lab.handlers.run("preview", {
      ...fixtures.preview.input,
      pr: String(pr),
      lifecycle: String(lifecycle),
      sequence: String(revision),
      currentLifecycle: String(live.lifecycle),
      state: live.open ? "open" : "closed",
      trusted: String(live.trusted),
    });
    const active = current.get(pr);
    if (
      !active || active.lifecycle !== lifecycle || active.open !== live.open || !active.trusted ||
      result.pr !== String(pr) || result.lifecycle !== String(lifecycle) ||
      result.subjectDigest !== candidate || start >= Number(result.expiresAt)
    ) return status(409);
    const existing = routes.get(path);
    if (existing && existing.uid !== expected.get(path)) return status(409);
    if (result.decision === "present" && result.profile === "restricted") {
      if (!existing) {
        const uid = revision;
        expected.set(path, uid);
        routes.set(path, { uid, backend: lab.service(() => new Response(path + "/" + candidate)) });
      }
      return status(204);
    }
    if (result.decision === "absent" && existing && !live.open && live.lifecycle === lifecycle) {
      routes.delete(path);
      expected.delete(path);
      return status(204);
    }
    return status(409);
  });
  const a = "/shop-142-3", b = "/shop-143-1";
  await Promise.all([post(owner, a), post(owner, b)]);
  equal(new Set(expected.values()).size, 2);
  await post(owner, "/shop-144-1", 409);
  equal(await read(ingress, a), a + "/" + candidate);
  const peer = await read(ingress, b);
  current.set(142, { lifecycle: 3, open: false, trusted: true });
  await post(owner, a); // a periodic reconcile catches the missed close
  equal((await ingress(a)).status, 404);
  current.set(142, { lifecycle: 4, open: true, trusted: true });
  const replacement = "/shop-142-4";
  await post(owner, replacement);
  await post(owner, a, 409);
  equal(await read(ingress, replacement), replacement + "/" + candidate);
  current.set(142, { lifecycle: 4, open: false, trusted: true });
  const route = routes.get(replacement);
  if (!route) throw new Error("missing preview");
  route.uid++; // simulate a replacement under the same route name
  await post(owner, replacement, 409);
  equal(await read(ingress, b), peer);
  deepStrictEqual([...routes.keys()].sort(), [replacement, b].sort());
  return { survivingRoutes: [...routes.keys()].sort(), blocked: ["fork", "stale-close", "replaced-uid"] };
}

// 8. The lab alone owns the active listener pool. The scaling handler
// supplies only a proposed size, never a pod or endpoint name.
export async function capacity(lab: Lab) {
  const pool: Endpoint[] = [];
  const add = () => {
    const index = pool.length;
    const backend: Endpoint = lab.service(() =>
      pool[index] === backend ? new Response("ready-" + index) : status(410)
    );
    pool.push(backend);
  };
  add();
  add();
  let mode = "fixed";
  let now = start;
  let lastChange = Number(fixtures.capacity.input.lastChange);
  const history = [pool.length];
  const scaler = lab.service(async (path, method) => {
    if (path !== "/reconcile" || method !== "POST") return status(405);
    const result = await lab.handlers.run("capacity", {
      ...fixtures.capacity.input,
      current: String(pool.length),
      mode,
      sequence: String(now - start + 1),
      observedAt: String(now),
      asOf: String(now),
      expiresAt: String(now + 60),
      lastChange: String(lastChange),
    });
    const size = Number(result.replicas);
    if (
      mode !== "fixed" || result.decision !== "propose" ||
      !Number.isInteger(size) || size < 2 || size > 6
    ) return status(409);
    while (pool.length < size) add();
    pool.length = size;
    history.push(size);
    lastChange = now;
    return status(204);
  });
  now = Number(fixtures.capacity.input.peakStart) - 200;
  await post(scaler, "/reconcile");
  const warmed = [...pool];
  const ready = await Promise.all(pool.map((endpoint) => read(endpoint)));
  deepStrictEqual(ready, ["ready-0", "ready-1", "ready-2", "ready-3", "ready-4"]);
  now = Number(fixtures.capacity.input.peakEnd);
  mode = "hpa";
  await post(scaler, "/reconcile", 409);
  equal(pool.length, 5);
  mode = "fixed";
  now++;
  await post(scaler, "/reconcile");
  deepStrictEqual(history, [2, 5, 2]);
  for (const retired of warmed.slice(pool.length)) equal((await retired("/")).status, 410);
  return { activeListeners: history, hpaWriteBlocked: true, readyBeforePeak: ready.length };
}
