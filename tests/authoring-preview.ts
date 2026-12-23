/** Exercise a real, out-of-tree author edit without touching its reviewed lock. */
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";

export function previewEdits(aps: string, project: string, artifact: string, root: string) {
  const source = join(project, "program.tsx");
  const lock = join(project, "apsides.lock.json");
  const original = readFileSync(lock);
  const digest = (bytes: Uint8Array) => "sha256:" + createHash("sha256").update(bytes).digest("hex");
  const cli = (...args: string[]) =>
    execFileSync(aps, args, { cwd: project, encoding: "utf8", maxBuffer: 8 << 20 });

  const canary = "review-local-edit-41";
  const edit = readFileSync(source, "utf8").replace('LOG_LEVEL: "info"', `LOG_LEVEL: "${canary}"`);
  assert(edit.includes(canary));
  writeFileSync(source, edit);
  const files = readdirSync(project).sort();
  const output = cli("preview", "--base", artifact);
  const result = JSON.parse(output);
  assert.equal(result.status, "previewed");
  assert.equal(result.productionReady, false);
  assert.equal(result.policy.status, "passed");
  assert.equal(result.policy.irDigest, result.irDigest);
  assert.equal(result.sourceLock.recordedDigest, digest(original));
  assert.deepEqual(result.sourceLock.changedInputs, ["program.tsx"]);
  assert.equal(result.comparison.desired.headIrDigest, result.irDigest);
  assert.equal(result.comparison.desired.changes.length, 1);
  // ConfigMap data is opaque, even when the author knows the key.
  assert.deepEqual(result.comparison.desired.changes[0].paths, ["/data"]);
  assert(!output.includes(canary));
  assert.deepEqual(readdirSync(project).sort(), files);
  assert.deepEqual(readFileSync(lock), original);
  assert.equal(readFileSync(source, "utf8"), edit);
  for (const command of ["check", "compile", "build"]) {
    const args = [command, "--source", source];
    if (command !== "check") args.push("--output", join(root, "unreviewed-" + command));
    const redacted = spawnSync(aps, args, {cwd: project, encoding: "utf8"});
    assert.equal(redacted.status, 1);
    assert.match(redacted.stderr, /--diagnostics/);
    assert.doesNotMatch(redacted.stderr, /source lock digest mismatch/);
    assert(!redacted.stderr.includes(canary));
    const stale = spawnSync(aps, [...args, "--diagnostics"], {cwd: project, encoding: "utf8"});
    assert.equal(stale.status, 1);
    assert.match(stale.stderr, /source lock digest mismatch/);
  }

  const platform = join(root, "policy");
  mkdirSync(platform);
  const rules = join(platform, "rules.ts");
  writeFileSync(rules, 'import { requireLabels } from "@apsides/kubernetes";\n' +
    'export default [requireLabels("platform.example/team")];\n');
  cli("lock", "--source", rules);
  const denied = spawnSync(aps, ["preview", "--rules", rules], {cwd: project, encoding: "utf8"});
  assert.equal(denied.status, 1);
  const decision = JSON.parse(denied.stdout);
  assert.equal(decision.status, "denied");
  assert.equal(decision.irDigest, result.irDigest);
  assert.equal(decision.policy.status, "denied");
  assert.equal(decision.policy.findings.length, 3);
  assert.equal(decision.policy.platform.lockDigest, digest(readFileSync(join(platform, "apsides.lock.json"))));
  assert.deepEqual(readFileSync(lock), original);
  assert.deepEqual(readdirSync(project).sort(), files);
  assert(!denied.stdout.includes(canary));

  cli("lock", "--source", source, "--refresh");
  assert.equal(digest(readFileSync(lock)), result.sourceLock.candidateDigest);
  const compiled = JSON.parse(cli("compile", "--source", source, "--output", join(root, "reviewed")));
  assert.equal(compiled.irDigest, result.irDigest);
  console.log("Preview, independent policy denial and matching locked compilation passed.");
}
