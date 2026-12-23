/** Exercise every locked program, including target-enriched fleet programs. */
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { typecheck } from "../packages/compiler/src/typecheck.ts";
import { compileSignals, fixtures, signals } from "./example-inputs.ts";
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
const starter = "gitops-starter/program.tsx";
const nativeStarter = "native-starter/program.tsx";
const reports: { program: string; artifact: string; resources: number; handlers: number; passed: number; clusterRequired: number }[] = [];

function checkSiteIsolation(rules: string) {
  const image = json("examples/guardrails/release.values.json").image;
  function site(name: string, namespace = "guardrails") {
    const labels = {site: name};
    return {apiVersion: "apps/v1", kind: "Deployment", metadata: {name, namespace},
      spec: {selector: {matchLabels: labels}, template: {metadata: {labels},
        spec: {automountServiceAccountToken: false, containers: [{name: "site", image}]}}}};
  }
  function network(name: string, namespace: string, spec: object) {
    return {apiVersion: "networking.k8s.io/v1", kind: "NetworkPolicy", metadata: {name, namespace}, spec};
  }
  const items = [
    site("isolated"), site("reopened"), site("unprotected", "other"),
    network("deny", "guardrails", {podSelector: {}, policyTypes: ["Egress"]}),
    // The additional rule defaults to covering egress. NotIn also matches a missing label.
    network("reopen", "guardrails", {egress: [{}], podSelector: {matchExpressions: [
      {key: "site", operator: "In", values: ["reopened"]},
      {key: "exception", operator: "NotIn", values: ["none"]},
    ]}}),
    network("unrelated", "guardrails", {egress: [{}], podSelector: {matchLabels: {site: "other"}}}),
    // With no policyTypes and no egress rules, this only isolates ingress.
    network("ingress", "other", {podSelector: {}, egress: []}),
  ];
  const result = spawnSync(aps, ["lint", "--file", "-", "--profile", "gitops", "--rules", rules],
    {input: JSON.stringify({apiVersion: "v1", kind: "List", items}, null, 2), encoding: "utf8"});
  if (result.error) throw result.error;
  assert.equal(result.status, 1, result.stderr);
  assert.ok(result.stdout.trim(), result.stderr);
  const {status, findings} = JSON.parse(result.stdout);
  assert.equal(status, "denied");
  assert.equal(findings.length, 2);
  for (const finding of findings) {
    assert.equal(finding.policy, "platform/site-egress");
    assert.equal(finding.path, "spec.template.metadata.labels");
    assert.equal(finding.source.file, "<stdin>");
  }
  assert.ok(findings.some((f: {resource: string}) => f.resource.includes("reopened")));
  assert.ok(findings.some((f: {resource: string}) => f.resource.includes("unprotected")));
}

function checkSarif(artifact: string, digest: string) {
  const clean = cli("lint", "--artifact", artifact, "--source-root", "examples/guardrails", "--format", "sarif");
  assert.equal(clean.version, "2.1.0");
  assert.equal(clean.runs[0].properties.apsides.irDigest, digest);
  assert.deepEqual(clean.runs[0].results, []);

  const file = "release #2.yaml";
  const source = `apiVersion: v1
kind: Pod
metadata: { name: api, namespace: staging }
spec:
  containers:
  - name: api
    image: example.invalid/api:latest
`;
  writeFileSync(join(work, file), source);
  const denied = spawnSync(aps, ["lint", "--file", file, "--profile", "gitops", "--format", "sarif"],
    {cwd: work, encoding: "utf8"});
  assert.equal(denied.status, 1);
  assert.ok(denied.stdout.trim(), denied.stderr);
  const [run] = JSON.parse(denied.stdout).runs;
  assert.equal(run.properties.apsides.manifest.digest, sha(join(work, file)));
  assert.equal(run.properties.apsides.status, "denied");
  assert.equal(run.results.length, 1);
  const [finding] = run.results;
  assert.equal(finding.ruleId, "supply-chain/images");
  assert.equal(run.tool.driver.rules[finding.ruleIndex].id, finding.ruleId);
  assert.equal(finding.properties.path, "spec.containers[0].image");
  const location = finding.locations[0].physicalLocation;
  assert.equal(location.artifactLocation.uri, "release%20%232.yaml");
  assert.deepEqual(location.region, {startLine: 7, startColumn: 12});
  assert.ok(!denied.stdout.includes("example.invalid"));
}

function expectPolicyDenial(program: string) {
  const project = join(work, "policy-denial");
  mkdirSync(project);
  const source = join(project, "program.tsx");
  const locked = "examples/guardrails/apsides.lock.json";
  writeFileSync(source, readFileSync(program, "utf8").replace("replicas: 2", "replicas: 1")
    .replace("minAvailable: 1, selector", "minAvailable: 1, selector: {}")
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
  assert.match(denied.stderr, /program\.tsx:\d+:\d+ \[platform\/disruption-budget\].*spec\.selector/);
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
  if ([nativeStarter, "examples/events/program.tsx", "examples/web-application/program.tsx"].includes(program)) {
    const lint = cli("lint", "--artifact", artifact, "--profile", "production");
    assert.equal(lint.status, "passed");
    assert.equal(lint.irDigest, digest);
  }
  if (program === nativeStarter) {
    assert.equal(plan.resources.length, 3);
    assert.equal(plan.inputs.length, 1);
    assert.equal(plan.inputs[0].mode, "managed");
    assert.equal(plan.inputs[0].kind, "ConfigMap");
    assert.equal(plan.inputs[0].name, "hello-config");
    assert.equal(plan.reactions.length, 1);
    assert.deepEqual(plan.reactions[0].inputs, [plan.inputs[0].id]);
  }
  if (program === starter) {
    const lint = cli("lint", "--artifact", artifact);
    assert.equal(lint.status, "passed");
    assert.equal(lint.irDigest, digest);
    const stage = join(work, "gitops-starter", "stage");
    const result = cli("render", "--artifact", artifact, "--directory", stage,
      "--expect-ir-digest", digest, "--profile", "production");
    assert.equal(result.irDigest, digest);
    assert.equal(result.resources, 5);
    assert.deepEqual(result.policy, lint);
    const desired = cli("render", "--artifact", artifact, "--format", "json").items;
    const objects = Object.fromEntries(desired.map((o: {kind: string}) => [o.kind, o]));
    const deployment = objects.Deployment.spec;
    assert.equal(objects.Namespace.metadata.labels["pod-security.kubernetes.io/enforce"], "restricted");
    assert.equal(deployment.replicas, 2);
    assert.deepEqual(objects.Service.spec.selector, deployment.selector.matchLabels);
    assert.deepEqual(objects.PodDisruptionBudget.spec.selector, deployment.selector);
    assert.deepEqual(objects.NetworkPolicy.spec.podSelector, deployment.selector);
    assert.equal(deployment.template.spec.containers[0].image, json(join(work, "gitops-starter/release.values.json")).image);
    const values = join(work, "gitops-starter/release.values.json");
    const copy = readFileSync(values);
    try {
      writeFileSync(values, JSON.stringify({...json(values), replicas: 1}));
      const denied = spawnSync(aps, ["preview", "--source", join(work, starter), "--diagnostics"], {encoding: "utf8"});
      assert.equal(denied.status, 1);
      assert.match(denied.stderr, /program\.tsx:\d+:\d+ \[site\/redundancy\].*spec\.replicas/);
    } finally {
      writeFileSync(values, copy);
    }
  }
  if (program === "examples/waddle-next/program.tsx") {
    const directory = join(work, "flux-release");
    const parameters = join(dirname(program), "publication.parameters.json");
    const args = ["render", "--artifact", artifact, "--directory", directory,
      "--base", artifact, "--parameters", parameters];
    for (const missing of ["--base", "--parameters"]) {
      const partial = args.filter((_, i) => args[i] !== missing && args[i - 1] !== missing);
      const result = spawnSync(aps, partial, {encoding: "utf8"});
      assert.equal(result.status, 2);
      assert.equal(result.stdout, "");
      assert(!existsSync(directory));
    }
    const receipt = cli(...args);
    assert.equal(receipt.irDigest, digest);
    assert.equal(receipt.resources, 1);
    assert.deepEqual(receipt.promotion, {baseIrDigest: digest, parametersDigest: sha(parameters)});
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
  if (program === "examples/autoscaling/program.tsx") {
    const release = cli("render", "--artifact", artifact, "--profile", "application", "--format", "json");
    const resource = (kind: string) => release.items.find((item: {kind: string}) => item.kind === kind);
    const deployment = resource("Deployment");
    assert(!Object.hasOwn(deployment.spec, "replicas"));
    assert.equal(resource("HorizontalPodAutoscaler").spec.scaleTargetRef.name, deployment.metadata.name);
    // Reintroducing a fixed writer or blocking all voluntary evictions must
    // also fail when reviewing rendered manifests without author code.
    deployment.spec.replicas = 3;
    resource("PodDisruptionBudget").spec.minAvailable = "67%";
    const input = JSON.stringify(release, null, 2);
    const denied = spawnSync(aps, ["lint", "--file", "-", "--profile", "application"],
      {input, encoding: "utf8"});
    assert.equal(denied.status, 1, denied.stderr);
    const report = JSON.parse(denied.stdout);
    assert.equal(report.status, "denied");
    assert.deepEqual(report.findings.map((f: {policy: string}) => f.policy).sort(),
      ["availability/disruption-budgets", "availability/replica-ownership"]);
    for (const finding of report.findings) {
      const field = finding.policy === "availability/replica-ownership" ? "replicas" : "minAvailable";
      assert.equal(finding.path, "spec." + field);
      assert.ok(input.split("\n")[finding.source.line - 1]?.includes('"' + field + '"'));
    }
  }
  if (program === "examples/workloads/program.tsx") {
    const lint = cli("lint", "--artifact", artifact, "--profile", "application");
    assert.equal(lint.status, "passed");
    assert.equal(lint.irDigest, digest);
    const project = join(work, "schedule-denial");
    mkdirSync(project);
    for (const file of ["apsides.lock.json", "release.values.json"]) {
      writeFileSync(join(project, file), readFileSync(join(dirname(program), file)));
    }
    const source = join(project, "program.tsx");
    writeFileSync(source, readFileSync(program, "utf8")
      .replace('site("stable-site", 8080)', 'site("stable-site", 80)')
      .replace('concurrencyPolicy: "Forbid"', 'concurrencyPolicy: "Allow"')
      .replace('activeDeadlineSeconds: 600', 'activeDeadlineSeconds: 601'));
    const denied = spawnSync(aps, ["preview", "--source", source, "--diagnostics"], {encoding: "utf8"});
    assert.equal(denied.status, 1);
    assert.equal(denied.stdout, "");
    assert.match(denied.stderr, /\[network\/service-ports\].*spec\.ports\[0\]\.port/);
    assert.match(denied.stderr, /program\.tsx:\d+:\d+ \[platform\/scheduled-checks\].*spec\.concurrencyPolicy/);
    assert.match(denied.stderr, /\[platform\/scheduled-checks\].*spec\.jobTemplate\.spec\.activeDeadlineSeconds/);
  }
  if (program === "examples/guardrails/program.tsx") {
    const rules = "examples/guardrails/platform/rules.ts";
    const lint = cli("lint", "--artifact", artifact, "--profile", "production", "--rules", rules);
    assert.equal(lint.status, "passed");
    assert.equal(lint.irDigest, digest);
    assert.deepEqual(lint.findings, []);
    assert.ok(lint.policies.includes("platform/no-automatic-token"));
    assert.ok(lint.policies.includes("platform/site-egress"));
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
    const blocked = join(work, "blocked-stage");
    const rejected = (reason: RegExp, ...options: string[]) => {
      const result = spawnSync(aps, ["render", "--artifact", artifact, ...options], {encoding: "utf8"});
      assert.equal(result.status, 1);
      assert.equal(result.stdout, "");
      assert.match(result.stderr, reason);
      assert.equal(result.stderr.includes("platform.example/team"), options.includes("--diagnostics"));
      assert(!existsSync(blocked));
    };
    const wrong = "sha256:" + "1".repeat(64);
    rejected(/expected IR digest/, "--expect-ir-digest", wrong, "--directory", blocked);
    rejected(/blocked by Kubernetes policy/, "--rules", stricter, "--expect-ir-digest", digest);
    rejected(/blocked by Kubernetes policy/, "--rules", stricter, "--directory", blocked, "--diagnostics");
    const stage = join(work, "approved-stage");
    const approved = cli("render", "--artifact", artifact, "--directory", stage,
      "--rules", rules, "--expect-ir-digest", digest);
    assert.deepEqual(approved.policy, lint);
    const yaml = join(stage, "resources.yaml");
    const fromFile = cli("lint", "--file", yaml, "--rules", rules);
    assert.equal(fromFile.status, "passed");
    assert.deepEqual(fromFile.policies, lint.policies);
    assert.deepEqual(fromFile.platform, lint.platform);
    assert.equal(fromFile.manifest.digest, sha(yaml));
    assert.deepEqual(fromFile.manifest.normalizations, []);
    checkSiteIsolation(rules);
    checkSarif(artifact, digest);
    const invalid = spawnSync(aps, ["lint", "--file", "-", "--profile", "gitops"],
      {input: "apiVersion: v1\nkind: ConfigMap\nkind: Service\n", encoding: "utf8"});
    assert.equal(invalid.status, 1);
    assert.equal(invalid.stdout, "");
    const rendered = cli("render", "--artifact", artifact, "--format", "json");
    assert.equal(rendered.items[0].kind, "Namespace");
    assert.equal(rendered.items.length, 5);
    assert.deepEqual(rendered.items.map((obj: unknown) => JSON.stringify(obj)).sort(),
      plan.resources.map((resource: {desired: unknown}) => JSON.stringify(resource.desired)).sort());
    expectPolicyDenial(program);
  }
  if (program === "examples/web-application/program.tsx" || program === nativeStarter) {
    const result = spawnSync(aps, ["render", "--artifact", artifact], {encoding: "utf8"});
    assert.equal(result.status, 1);
    assert.equal(result.stdout, "");
    assert.match(result.stderr, /static manifests cannot implement/);
    const directory = join(dirname(artifact), "rejected");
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
      if (row.case.layer === "workload") workloads.add(program);
      else assert.equal(row.case.layer, "api");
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
).concat(starter, nativeStarter).sort();
const fleet = "examples/fleet/program.tsx";
const workloads = new Set<string>();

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
  if (api) execFileSync("python3", ["-B", "compatibility/catalogue.py", "--aps", aps], {stdio: "inherit"});
  execFileSync(process.execPath, ["node_modules/typescript/bin/tsc", "-p", "examples"], {stdio: "inherit"});
  for (const program of programs) {
    if (program === fleet || program === signals) continue;
    const artifact = join(work, program.slice(0, -"/program.tsx".length), "artifact");
    let source = program;
    if (program === starter || program === nativeStarter) {
      source = join(work, program);
      const initialized = cli("init", ...(program === starter ? ["--gitops"] : []), "--directory", dirname(source));
      if (program === starter) assert.equal(initialized.values, "release.values.json");
    }
    const result = cli("compile", "--source", source, "--output", artifact);
    check(program, artifact, result.irDigest);
  }
  const directory = join(work, "fleet");
  const targets = JSON.parse(execFileSync("python3", ["examples/fleet/demo.py", "--aps", aps, "--output", directory], {encoding: "utf8"}));
  checkTargetTypes(json(join(directory, "plan.json")));
  for (const target of Object.keys(targets)) {
    check(fleet, join(directory, target, "artifact"), targets[target].irDigest);
  }
  const signal = compileSignals(aps, directory);
  check(signals, signal.artifact, signal.irDigest);
  // Fail when a new program needs a workload test but lacks a runner.
  assert.deepEqual([...workloads].sort(), [
    ...Object.values(fixtures).map(item => item.source),
    "examples/reactive/program.tsx",
    nativeStarter,
  ].sort());
  assert.deepEqual([...verified].sort(), programs);
  const report = { programs: programs.length, artifacts: reports.length, passed: reports.reduce((n, r) => n + r.passed, 0),
    clusterRequired: reports.reduce((n, r) => n + r.clusterRequired, 0) };
  writeFileSync(join(work, "examples.json"), JSON.stringify({ ...report, results: reports }, null, 2) + "\n");
  console.log(JSON.stringify(report));
  if (api) execFileSync("python3", ["-B", "compatibility/example_check.py", "--artifacts", work], {stdio: "inherit"});
} finally {
  if (!output) rmSync(work, {recursive: true, force: true});
}
