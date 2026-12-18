import { deepStrictEqual, equal } from "node:assert/strict";
import { Buffer } from "node:buffer";
import { generateKeyPairSync, sign, verify } from "node:crypto";
import { DatabaseSync } from "node:sqlite";
import { allowDryRun } from "../dry-run.ts";
import { candidate, fixtures, type Lab, post, read, stable, start, status } from "./lab.ts";

// 3–4. A fresh registry and local proposal journal per release exercise.
// No signing key, CI access or deployment credential leaves this process.
type Wave = "staging" | "pre-production" | "production";
type Target = "qa" | "stgEu" | "stgUs" | "preprod";

async function release(lab: Lab, fault: "revoked" | "expired" | "success") {
  const { privateKey, publicKey } = generateKeyPairSync("ed25519");
  let revoked = false;
  let corrupt = false;
  let now = start;
  const registry = lab.service(() => {
    const record = JSON.stringify({
      ...fixtures["supply-chain"].input,
      sequence: revoked ? "18" : "17",
      revoked: String(revoked),
    });
    const signature = sign(null, Buffer.from(record), privateKey).toString("base64");
    return Response.json({ record: corrupt ? record + " " : record, signature });
  });
  const attestation = async () => {
    const { record, signature } = JSON.parse(await read(registry));
    if (!verify(null, Buffer.from(record), publicKey, Buffer.from(signature, "base64"))) return false;
    const result = await lab.handlers.run("supply-chain", JSON.parse(record));
    return result.decision === "eligible" && result.subjectDigest === candidate &&
      Number(result.asOf) <= now && now < Number(result.expiresAt);
  };

  const live: Record<Target, string> = { qa: candidate, stgEu: "none", stgUs: "none", preprod: "none" };
  const service = (target: Target) => lab.service(() => Response.json({ target, digest: live[target] }));
  const targets = {
    qa: service("qa"),
    stgEu: service("stgEu"),
    stgUs: service("stgUs"),
    preprod: service("preprod"),
  };
  const probe = async (name: Target) => {
    const reply = JSON.parse(await read(targets[name]));
    equal(reply.target, name);
    return reply.digest;
  };

  const receipts = new DatabaseSync(":memory:");
  try {
    receipts.exec("CREATE TABLE proposals(id TEXT PRIMARY KEY, digest TEXT NOT NULL, wave TEXT UNIQUE NOT NULL)");
    let approvedFor = "none";
    const input = fixtures.promotion.input;
    let sequence = Number(input.sequence);
    let wave: Wave = "staging";
    const key = () => input.source + "/release-" + sequence;
    const latest = () => receipts.prepare("SELECT digest, wave FROM proposals WHERE id=?").get(key());
    const slo = await lab.handlers.run("slo", fixtures.slo.input);
    const reviewer = lab.service(async (path, method) => {
      if (path === "/receipt" && method === "GET") return Response.json(latest() ?? null);
      if (path !== "/propose" || method !== "POST") return status(405);
      const previous = latest();
      if (previous) return status(previous.digest === candidate && previous.wave === wave ? 204 : 409);
      if (!await attestation() || !allowDryRun(fixtures.slo.input, slo, fixtures.slo.input, now)) {
        return status(409);
      }
      const report = {
        ...input,
        requested: wave,
        sequence: String(sequence),
        occurrenceId: "release-" + sequence,
        qaDigest: await probe("qa"),
        stgEuDigest: await probe("stgEu"),
        stgUsDigest: await probe("stgUs"),
        preprodDigest: await probe("preprod"),
        productionApproval: approvedFor,
      };
      const current = await lab.handlers.run("promotion", report);
      if (
        current.decision !== "propose" || current.next !== wave ||
        current.occurrenceId !== report.occurrenceId || current.subjectDigest !== candidate ||
        now >= Number(current.expiresAt)
      ) return status(409);
      receipts.prepare("INSERT INTO proposals VALUES (?, ?, ?)").run(key(), candidate, wave);
      return status(503); // the sink committed, the acknowledgement was lost
    });
    const attempt = async (requested: Wave, permitted = false) => {
      wave = requested;
      sequence++;
      await post(reviewer, "/propose", permitted ? 503 : 409);
      const receipt = JSON.parse(await read(reviewer, "/receipt"));
      deepStrictEqual(receipt, permitted ? { digest: candidate, wave } : null);
      if (permitted) await post(reviewer, "/propose"); // replay of the same occurrence
    };
    equal(await attestation(), true);
    if (fault !== "success") {
      revoked = fault === "revoked";
      if (fault === "expired") now = Number(fixtures.slo.input.expiresAt);
      await attempt("staging");
      equal(receipts.prepare("SELECT COUNT(*) AS n FROM proposals").get()?.n, 0);
      return [];
    }
    corrupt = true;
    await attempt("staging");
    corrupt = false;
    await attempt("staging", true);
    // Reusing an acknowledged request to target the next wave is forbidden.
    wave = "pre-production";
    await post(reviewer, "/propose", 409);
    live.stgEu = candidate;
    await attempt("pre-production");
    live.stgUs = stable;
    await attempt("pre-production");
    live.stgUs = candidate;
    await attempt("production");
    await attempt("pre-production", true);
    live.preprod = candidate;
    await attempt("production");
    approvedFor = candidate;
    await attempt("production", true);
    const waves = receipts.prepare("SELECT wave FROM proposals ORDER BY rowid").all().map((row) => row.wave);
    deepStrictEqual(waves, ["staging", "pre-production", "production"]);
    return waves;
  } finally {
    receipts.close();
  }
}

export async function delivery(lab: Lab) {
  await release(lab, "revoked");
  await release(lab, "expired");
  const proposals = await release(lab, "success");
  return {
    proposals,
    blocked: [
      "revoked",
      "expired",
      "bad-signature",
      "id-reuse",
      "partial-staging",
      "wrong-release",
      "skipped-wave",
      "no-production-approval",
    ],
  };
}
