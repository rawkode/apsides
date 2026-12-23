/** Exercise every locked program, including target-enriched fleet programs. */
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { typecheck } from "../packages/compiler/src/typecheck.ts";
import "./example-types.ts";

const root = resolve(import.meta.dir, "..");
process.chdir(root);
const aps = resolve(process.env.APSIDES_CLI ?? "target/debug/aps");
const args = process.argv.slice(2);
const api = args[0] === "--api";
if (api) args.shift();
const [flag, output, ...extra] = args;
assert(!flag || (flag === "--output" && output && !extra.length), "expected [--api] [--output FRESH_DIRECTORY]");
mkdirSync("work", {recursive: true});
const work = output ? resolve(output) : mkdtempSync(join(root, "work/examples-"));
if (output) mkdirSync(work);
const json = (path: string) => JSON.parse(readFileSync(path, "utf8"));
const cli = (...args: string[]) => JSON.parse(execFileSync(aps, args, {encoding: "utf8", maxBuffer: 16 << 20}));
const sha = (path: string) => "sha256:" + createHash("sha256").update(readFileSync(path)).digest("hex");
const verified = new Set<string>();
const reports: { program: string; artifact: string; resources: number; handlers: number; passed: number; clusterRequired: number }[] = [];

function expectPolicyDenial(program: string) {
  const project = join(work, "policy-denial");
  mkdirSync(project);
  const source = join(project, "program.tsx");
  const locked = "examples/guardrails/apsides.lock.json";
  writeFileSync(source, readFileSync(program, "utf8").replace("replicas: 2", "replicas: 1")
    .replace("runAsNonRoot: true", "runAsNonRoot: false"));
  writeFileSync(join(project, "apsides.lock.json"), readFileSync(locked));
  writeFileSync(join(project, "rules.ts"), readFileSync("examples/guardrails/rules.ts"));
  writeFileSync(join(project, "release.values.json"), readFileSync("examples/guardrails/release.values.json"));
  execFileSync(aps, ["lock", "--source", source, "--refresh"]);
  assert.equal(json(join(project, "apsides.lock.json")).inputs.length, json(locked).inputs.length);
  const denied = spawnSync(aps, ["check", "--source", source, "--diagnostics"], {encoding: "utf8"});
  assert.equal(denied.status, 1);
  assert.equal(denied.stdout, "");
  assert.match(denied.stderr, /program\.tsx:\d+:\d+ \[platform\/multiple-replicas\].*spec\.replicas/);
  assert.match(denied.stderr, /program\.tsx:\d+:\d+ \[security\/pods\].*runAsNonRoot/);
}

function check(program: string, artifact: string, digest: string) {
  const ir = join(artifact, "ir.json");
  const receipt = cli("check", "--ir", ir);
  assert.equal(receipt.status, "valid");
  assert.equal(receipt.irDigest, digest);
  const verifiedArtifact = cli("verify", "--artifact", artifact);
  assert.equal(verifiedArtifact.status, "integrity-verified");
  assert.equal(verifiedArtifact.irDigest, digest);
  const inputs = json(join(artifact, "source/build-inputs.json"));
  assert.equal(inputs.toolchain.bun.version, Bun.version);
  assert.equal(inputs.typecheck.status, "passed");
  assert.equal(inputs.evaluation.observedEqual, true);
  const plan = json(ir);
  if (program === "examples/waddle-next/program.tsx") {
    const directory = join(work, "flux-release");
    const args = ["render", "--artifact", artifact, "--directory", directory];
    const receipt = cli(...args);
    assert.equal(receipt.irDigest, digest);
    assert.equal(receipt.resources, 1);
    const files = ["kustomization.yaml", "resources.yaml"];
    assert.deepEqual(readdirSync(directory).sort(), files);
    const hashes = () => Object.fromEntries(files.map(name => [name, sha(join(directory, name))]));
    assert.deepEqual(receipt.files, hashes());
    const stream = execFileSync(aps, ["render", "--artifact", artifact]);
    assert.deepEqual(stream, readFileSync(join(directory, "resources.yaml")));
    const duplicate = spawnSync(aps, args, {encoding: "utf8"});
    assert.equal(duplicate.status, 1);
    assert.match(duplicate.stderr, /new directory/);
    assert.deepEqual(receipt.files, hashes());
    const conflict = spawnSync(aps, [...args, "--format", "json"], {encoding: "utf8"});
    assert.notEqual(conflict.status, 0);
    assert.match(conflict.stderr, /cannot be used with/);
  }
  if (program === "examples/guardrails/program.tsx") {
    const rules = "examples/guardrails/platform/rules.ts";
    const lint = cli("lint", "--artifact", artifact, "--profile", "production", "--rules", rules);
    assert.equal(lint.status, "passed");
    assert.equal(lint.irDigest, digest);
    assert.deepEqual(lint.findings, []);
    assert.ok(lint.policies.includes("platform/no-automatic-token"));
    assert.equal(lint.platform.lockDigest, sha("examples/guardrails/platform/apsides.lock.json"));
    const platform = join(work, "platform");
    mkdirSync(platform);
    const stricter = join(platform, "rules.ts");
    writeFileSync(stricter, 'import { requireLabels } from "@apsides/kubernetes";\n' +
      'export default [requireLabels("platform.example/team")];\n');
    execFileSync(aps, ["lock", "--source", stricter]);
    const denied = spawnSync(aps, ["lint", "--artifact", artifact, "--rules", stricter], {encoding: "utf8"});
    assert.equal(denied.status, 1);
    const report = JSON.parse(denied.stdout);
    assert.equal(report.status, "denied");
    assert.equal(report.irDigest, lint.irDigest);
    assert.equal(report.platform.lockDigest, sha(join(platform, "apsides.lock.json")));
    assert.equal(report.findings.length, 5);
    assert.ok(report.findings.every((item: {policy: string}) => item.policy === "metadata/required-labels"));
    const rendered = cli("render", "--artifact", artifact, "--format", "json");
    assert.equal(rendered.items[0].kind, "Namespace");
    assert.equal(rendered.items.length, 5);
    assert.deepEqual(rendered.items.map((obj: unknown) => JSON.stringify(obj)).sort(),
      plan.resources.map((resource: {desired: unknown}) => JSON.stringify(resource.desired)).sort());
    expectPolicyDenial(program);
  }
  if (program === "examples/web-application/program.tsx") {
    const result = spawnSync(aps, ["render", "--artifact", artifact], {encoding: "utf8"});
    assert.equal(result.status, 1);
    assert.equal(result.stdout, "");
    assert.match(result.stderr, /static manifests cannot implement/);
    const directory = join(work, "rejected");
    const staged = spawnSync(aps, ["render", "--artifact", artifact, "--directory", directory], {encoding: "utf8"});
    assert.equal(staged.status, 1);
    assert.match(staged.stderr, /static manifests cannot implement/);
    assert(!existsSync(directory));
  }
  assert.deepEqual(plan.provenance.inputs, inputs.inputs);
  for (const handler of plan.handlers) {
    assert.equal(sha(join(artifact, "controller/src/handlers", handler.id + ".js")), "sha256:" + handler.bundleSha256);
  }
  const results = join(artifact, "../semantic");
  const run = spawnSync(aps, ["test", "--ir", ir, "--output", results], {encoding: "utf8", maxBuffer: 16 << 20});
  if (run.error) throw run.error;
  const test = json(join(results, "results.json"));
  assert.equal(test.irDigest, digest);
  let passed = 0;
  let clusterRequired = 0;
  for (const row of test.results) {
    if (row.status === "passed") {
      passed++;
    } else {
      assert.equal(row.status, "unsupported", row.detail);
      assert.notEqual(row.case.layer, "semantic");
      assert.match(row.detail, /requires a Kubernetes cluster/);
      clusterRequired++;
    }
  }
  assert.equal(run.status, clusterRequired ? 1 : 0, run.stderr);
  if (clusterRequired) assert.match(run.stderr, /required reactor cases need a Kubernetes cluster/);
  const entry = {program, artifact: artifact.slice(work.length + 1), resources: plan.resources.length,
    handlers: plan.handlers.length, passed, clusterRequired};
  verified.add(program);
  reports.push(entry);
  console.log(JSON.stringify(entry));
}

const programs = ["examples", "crates/acceptance/programs"].flatMap(base =>
  readdirSync(base, {recursive: true, encoding: "utf8"}).filter(name => name.endsWith("/program.tsx")).map(name => join(base, name))
).sort();
const fleet = "examples/fleet/program.tsx";
const signals = "examples/fleet/signals/program.tsx";

function checkTargetTypes(plan: { targets: Record<string, {input: unknown}> }) {
  const inputs = Object.values(plan.targets).map(item => item.input);
  assert(inputs.length > 0);
  // Check object literals, including nested fields. A stale editor type
  // should fail for added, missing and changed target fields alike.
  typecheck({
    sources: [
      ["apsides.target.d.ts", readFileSync("examples/fleet/apsides.target.d.ts", "utf8")],
      ["check.ts", `import type { target } from "./apsides.target.ts";
const resolved: (typeof target)[] = ${JSON.stringify(inputs)};`],
    ],
    imports: [], sdk: [], groups: [{roots: ["/source/check.ts"], context: "fleet target editor contract"}],
  });
}

try {
  execFileSync(process.execPath, ["node_modules/typescript/bin/tsc", "-p", "examples"], {stdio: "inherit"});
  for (const program of programs) {
    if (program === fleet || program === signals) continue;
    const artifact = join(work, program.slice(0, -"/program.tsx".length), "artifact");
    const result = cli("compile", "--source", program, "--output", artifact);
    check(program, artifact, result.irDigest);
  }
  const directory = join(work, "fleet");
  const targets = JSON.parse(execFileSync("python3", ["examples/fleet/demo.py", "--aps", aps, "--output", directory], {encoding: "utf8"}));
  checkTargetTypes(json(join(directory, "plan.json")));
  for (const target of Object.keys(targets)) {
    check(fleet, join(directory, target, "artifact"), targets[target].irDigest);
  }
  const catalog = json("examples/fleet/catalog.json");
  catalog.sources.application.lockDigest = sha("examples/fleet/signals/apsides.lock.json");
  const catalogPath = join(directory, "signals.json");
  writeFileSync(catalogPath, JSON.stringify(catalog));
  // Resolving the next catalog requires fresh evidence even if the seven
  // preceding builds took longer than the observation window.
  const capture = join(directory, "signal-environment");
  execFileSync("python3", ["examples/fleet/demo.py", "--fixtures-only", "--output", capture]);
  const plan = cli("fleet", "resolve", "--catalog", catalogPath, "--platform", join(capture, "platform.json"),
    "--snapshots", join(capture, "snapshots"));
  const planPath = join(directory, "signal-plan.json");
  writeFileSync(planPath, JSON.stringify(plan));
  const signal = join(directory, "signals");
  const review = cli("fleet", "compile", "--plan", planPath, "--target", "qa", "--source", signals, "--output", signal);
  check(signals, join(signal, "artifact"), review.irDigest);
  assert.deepEqual([...verified].sort(), programs);
  const report = { programs: programs.length, artifacts: reports.length, passed: reports.reduce((n, r) => n + r.passed, 0),
    clusterRequired: reports.reduce((n, r) => n + r.clusterRequired, 0) };
  writeFileSync(join(work, "examples.json"), JSON.stringify({ ...report, results: reports }, null, 2) + "\n");
  console.log(JSON.stringify(report));
  if (api) execFileSync("python3", ["-B", "compatibility/example_check.py", "--artifacts", work], {stdio: "inherit"});
} finally {
  if (!output) rmSync(work, {recursive: true, force: true});
}
