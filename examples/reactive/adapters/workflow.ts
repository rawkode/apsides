import { deepStrictEqual, equal } from "node:assert/strict";
import { createHmac, randomBytes, timingSafeEqual } from "node:crypto";
import { DatabaseSync } from "node:sqlite";
import { candidate, fixtures, type Lab, post, read, start, status } from "./lab.ts";

// 12. Two hard-coded lab jobs, with a sink receipt per attempt. A new
// coordinator reconstructs its entire observation from a separate service.
// Only in-process state survives the coordinator fault in this drill.
type Outcome = "pass" | "exhaust" | "replaced";

async function run(lab: Lab, outcome: Outcome) {
  const input = fixtures.workflow.input;
  const id = input.source + "/" + input.occurrenceId;
  const key = randomBytes(32);
  const mac = (message: string) => createHmac("sha256", key).update(message).digest();
  const body = JSON.stringify({ id, release: candidate, branch: "main", expiresAt: input.expiresAt });
  const signature = mac(body);
  const db = new DatabaseSync(":memory:");
  try {
    db.exec(`
      CREATE TABLE jobs(branch TEXT, attempt INTEGER, state TEXT, PRIMARY KEY(branch, attempt));
      CREATE TABLE cleanups(owner TEXT PRIMARY KEY);
    `);
    const bothStarted = Promise.withResolvers<void>();
    const finishScan = Promise.withResolvers<void>();
    let authenticated = false;
    let owner = "none";
    const job = (name: string) =>
      db.prepare("SELECT attempt, state FROM jobs WHERE branch=? ORDER BY attempt DESC LIMIT 1").get(name);
    const checkpoint = lab.service(() => {
      const tests = job("tests");
      const scan = job("scan");
      return Response.json({
        tests: tests?.state ?? "queued",
        scan: scan?.state ?? "queued",
        attempts: String(Math.max(Number(tests?.attempt ?? 0), Number(scan?.attempt ?? 0))),
        temporaryResources: owner === "none" ? "none" : owner === id ? "reversible" : "unknown",
      });
    });
    let sequence = Number(input.sequence);
    const review = async () => {
      const checkpointData = JSON.parse(await read(checkpoint));
      const decision = await lab.handlers.run("workflow", {
        ...input,
        ...checkpointData,
        sequence: String(++sequence),
        authenticated: String(authenticated),
      });
      equal(decision.occurrenceId, input.occurrenceId);
      equal(decision.subjectDigest, candidate);
      if (start >= Number(decision.expiresAt)) return "hold";
      return decision.decision;
    };

    const runner = lab.service(async (path, method) => {
      if (method !== "POST" || !authenticated) return status(403);
      if (path === "/cleanup") {
        if (db.prepare("SELECT owner FROM cleanups WHERE owner=?").get(id)) return status(204);
        if (await review() !== "compensate" || owner !== id) return status(409);
        db.prepare("INSERT INTO cleanups VALUES (?)").run(id);
        owner = "none";
        return status(503);
      }
      const command = /^\/(tests|scan)\/([123])$/.exec(path);
      if (!command?.[1]) return status(405);
      const branch = command[1];
      const attempt = Number(command[2]);
      const previous = job(branch);
      if (previous?.attempt === attempt) return status(previous.state === "running" ? 409 : 204);
      if (attempt === 1) {
        if (previous) return status(409);
      } else if (
        branch !== "scan" || previous?.attempt !== attempt - 1 ||
        previous?.state !== "failed" || await review() !== "retry"
      ) return status(409);
      db.prepare("INSERT INTO jobs VALUES (?, ?, 'running')").run(branch, attempt);
      if (attempt === 1) {
        if (job("tests") && job("scan")) bothStarted.resolve();
        await bothStarted.promise;
        if (branch === "scan") await finishScan.promise;
      }
      const result = branch === "scan" && outcome !== "pass" ? "failed" : "succeeded";
      db.prepare("UPDATE jobs SET state=? WHERE branch=? AND attempt=?").run(result, branch, attempt);
      return status(branch === "tests" ? 503 : 204);
    });

    // Authenticate the fixed local webhook. A corrupt request cannot
    // start either branch, even with an authentic signature for a peer.
    authenticated = timingSafeEqual(signature, mac(body + " "));
    equal(await review(), "hold");
    await post(runner, "/tests/1", 403);
    authenticated = timingSafeEqual(signature, mac(body));
    equal(await review(), "fan-out");
    if (outcome !== "pass") owner = id;
    const tests = post(runner, "/tests/1", 503);
    const scan = post(runner, "/scan/1");
    try {
      await tests;
      // The requester loses its reply. Fresh policy workers read the
      // sink's checkpoint while scan is still in flight.
      equal(await review(), "wait");
      await post(runner, "/tests/1");
      await post(runner, "/cleanup", 409);
    } finally {
      finishScan.resolve();
      await Promise.all([tests, scan]);
    }
    if (outcome !== "pass") {
      await post(runner, "/scan/3", 409); // cannot skip an attempt
      for (const attempt of [2, 3]) {
        equal(await review(), "retry");
        await post(runner, "/scan/" + attempt);
      }
    }
    if (outcome === "replaced") owner = "different-owner";
    const decision = await review();
    if (outcome === "exhaust") {
      equal(decision, "compensate");
      await post(runner, "/cleanup", 503);
      await post(runner, "/cleanup");
      equal(owner, "none");
    } else {
      equal(decision, outcome === "pass" ? "complete" : "manual");
      await post(runner, "/cleanup", 409);
      if (outcome === "replaced") equal(owner, "different-owner");
    }
    const jobs = db.prepare("SELECT branch, count(*) AS total FROM jobs GROUP BY branch ORDER BY branch").all();
    const attempts = Object.fromEntries(jobs.map((row) => [row.branch, row.total]));
    deepStrictEqual(attempts, { tests: 1, scan: outcome === "pass" ? 1 : 3 });
    const cleanups = db.prepare("SELECT count(*) AS n FROM cleanups").get()?.n;
    equal(cleanups, outcome === "exhaust" ? 1 : 0);
    return { decision, attempts, cleanups };
  } finally {
    db.close();
  }
}

export async function workflow(lab: Lab) {
  return {
    joined: await run(lab, "pass"),
    exhausted: await run(lab, "exhaust"),
    replaced: await run(lab, "replaced"),
  };
}
