// Exercise the same TypeScript language service used for TSX in an editor.
// The project lives outside the workspace and has no installed dependencies.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import ts from "typescript";
import { previewEdits } from "./authoring-preview.ts";

const crd = "https://raw.githubusercontent.com/cloudnative-pg/cloudnative-pg/v1.30.0/config/crd/bases/postgresql.cnpg.io_clusters.yaml";
const cnpg = 'import { Cluster, type ClusterSpec } from "./.aps/crds/cnpg.ts";\n';
const apps = 'import { Deployment } from "@apsides/kubernetes/apps/v1.ts";\n';
const volume = 'import type { Volume } from "@apsides/kubernetes/core/v1.ts";\n';
const net = 'import { NetworkPolicy } from "@apsides/kubernetes/networking.k8s.io/v1.ts";\n';
const policy = 'import { resourcePolicy, resourcesOf, policies, policyProfiles, matchesSelector } from "@apsides/kubernetes";\n';
const scaling = 'import { HorizontalPodAutoscaler } from "@apsides/kubernetes/autoscaling/v2.ts";\n';
const http = 'import { HttpService, httpService, type HttpServiceProps } from "@apsides/kubernetes";\n';
const release = 'import values from "./editor.values.json";\n';
const metadata = 'metadata={{ name: "test", namespace: "default" }}';

function verify(project: string) {
  const config = join(project, "tsconfig.json");
  const file = ts.readConfigFile(config, ts.sys.readFile);
  assert.equal(file.error, undefined);
  // Editors may use TypeScript 6 or 7 even when the compiler is pinned
  // to 5.x. Both reject baseUrl. SDK paths resolve from tsconfig.json.
  assert(!Object.hasOwn(file.config.compilerOptions, "baseUrl"));
  const parsed = ts.parseJsonConfigFileContent(file.config, ts.sys, project, undefined, config);
  assert.deepEqual(parsed.errors, []);
  const probe = join(project, "editor-probe.tsx");
  const values = join(project, "editor.values.json");
  const configData = JSON.stringify({image: "repo@sha256:" + "a".repeat(64), replicas: 2});
  let version = 0;
  let source = "";
  const service = ts.createLanguageService({
    ...ts.sys,
    fileExists: name => name === values || ts.sys.fileExists(name),
    readFile: name => name === values ? configData : ts.sys.readFile(name),
    getCurrentDirectory: () => project,
    getCompilationSettings: () => parsed.options,
    getScriptFileNames: () => [...parsed.fileNames, probe],
    getScriptVersion: name => name === probe ? String(version) : "0",
    getScriptSnapshot(name) {
      const text = name === probe ? source : name === values ? configData : ts.sys.readFile(name);
      return text === undefined ? undefined : ts.ScriptSnapshot.fromString(text);
    },
    getDefaultLibFileName: ts.getDefaultLibFilePath,
    useCaseSensitiveFileNames: () => ts.sys.useCaseSensitiveFileNames,
  });
  function document(text: string) {
    version++;
    source = text.replace("/*cursor*/", "");
    return text.indexOf("/*cursor*/");
  }
  function diagnostics(text: string) {
    document(text);
    return [...service.getSyntacticDiagnostics(probe), ...service.getSemanticDiagnostics(probe)].map(d => d.code);
  }
  try {
    assert.deepEqual(service.getCompilerOptionsDiagnostics().map(d => d.code), []);
    assert.deepEqual(service.getSemanticDiagnostics(join(project, "program.tsx")).map(d => d.code), []);
    assert.deepEqual(diagnostics(release + http + 'import { pinnedImage } from "@apsides/kubernetes";\n' +
      'const image: HttpServiceProps["image"] = pinnedImage(values.image);'), []);
    assert.deepEqual(diagnostics(release + volume + 'import { pinnedImage } from "@apsides/kubernetes";\n' +
      'const model = {name: "model", image: {reference: pinnedImage(values.image), pullPolicy: "IfNotPresent"}} satisfies Volume;'), []);
    assert(diagnostics(volume + 'const model: Volume = {name: "model", image: {reference: 42}};').includes(2322));
    assert(diagnostics(release + 'const replicas: number = values.image;').includes(2322));
    assert.deepEqual(diagnostics(http + 'const replicas: HttpServiceProps["replicas"] = "external";'), []);
    assert(diagnostics(http + 'const replicas: HttpServiceProps["replicas"] = "3";').includes(2322));
    assert(diagnostics(release + "values.unknown;").includes(2339));
    assert.deepEqual(diagnostics(cnpg + `const spec: ClusterSpec = { instances: 1, storage: { size: "1Gi" } };
      export default <Cluster ${metadata} spec={spec} />;`), []);
    const completed: Record<string, readonly string[]> = {};
    for (const [label, text, expected] of [
      ["spec", cnpg + "const spec: ClusterSpec = { /*cursor*/ };", ["instances", "storage", "imageName"]],
      ["storage", cnpg + "const spec: ClusterSpec = { storage: { /*cursor*/ } };", ["size", "storageClass", "resizeInUseVolumes"]],
      ["jsx-storage", cnpg + `const x = <Cluster ${metadata} spec={{ storage: { /*cursor*/ } }} />;`, ["size", "storageClass"]],
      ["pod", apps + `const x = <Deployment ${metadata} spec={{template: {spec: { /*cursor*/ }}}} />;`, ["containers", "securityContext", "serviceAccountName"]],
      ["image-volume", volume + 'const data: Volume = {name: "model", image: { /*cursor*/ }};', ["reference", "pullPolicy"]],
      ["network", net + `const x = <NetworkPolicy ${metadata} spec={{ /*cursor*/ }} />;`, ["podSelector", "egress", "ingress", "policyTypes"]],
      ["lifecycle", apps + "const x = <Deployment /*cursor*/ />;", ["metadata", "spec", "deletionPolicy", "rolloutOn"]],
      ["http", http + "const x = <HttpService /*cursor*/ />;", ["containerPort", "readinessPath", "resources", "rolloutOn"]],
      ["release", release + "values./*cursor*/", ["image", "replicas"]],
      ["http-requests", http + "const x = <HttpService resources={{requests: {/*cursor*/}}} />;", ["cpu", "memory"]],
      ["http-deployment", http + "declare const config: HttpServiceProps; httpService(config).deployment.spec./*cursor*/", ["replicas", "template", "strategy"]],
      ["policy", policy + "policies./*cursor*/", ["podSecurity", "leastPrivilege", "pinnedImages", "serviceSelectors",
        "replicaOwnership", "disruptionBudgets"]],
      ["profile", policy + "policyProfiles./*cursor*/", ["application", "production"]],
      ["selector", policy + "matchesSelector({ /*cursor*/ }, {});", ["matchLabels", "matchExpressions"]],
      ["horizontal-scaling", scaling + `const x = <HorizontalPodAutoscaler ${metadata} spec={{ /*cursor*/ }} />;`,
        ["minReplicas", "maxReplicas", "scaleTargetRef", "metrics"]],
      ["typed-deployment-policy", policy + apps +
        'resourcePolicy("platform/redundancy", Deployment, ({desired}) => { desired.spec?./*cursor*/ });',
        ["replicas", "strategy", "template"]],
      ["typed-crd-policy", policy + cnpg +
        'resourcePolicy("platform/storage", Cluster, ({desired}) => { desired.spec?.storage./*cursor*/ });',
        ["size", "storageClass", "resizeInUseVolumes"]],
      ["related-crd", policy + apps + cnpg +
        'resourcePolicy("platform/data", Deployment, ({resources}) => { resourcesOf(resources, Cluster)[0]?.spec?.storage./*cursor*/ });',
        ["size", "storageClass", "resizeInUseVolumes"]],
    ] as const) {
      const position = document(text);
      const result = service.getCompletionsAtPosition(probe, position, {});
      const names = new Set(result?.entries.map(entry => entry.name));
      for (const name of expected) assert(names.has(name), `${label} missing completion for ${name}`);
      assert(!names.has("apsDefinitelyNotAField"));
      completed[label] = expected;
    }
    const position = document(cnpg + 'const x: ClusterSpec = { storage: { si/*cursor*/ze: "1Gi" } };');
    const hover = service.getQuickInfoAtPosition(probe, position);
    assert.match(ts.displayPartsToString(hover?.documentation), /Size of the storage/);
    for (const [source, file] of [
      [http + "declare const service: HttpService/*cursor*/Props;", ".aps/sdk/http-service.ts"],
      [cnpg + "declare const database: Cluster/*cursor*/Spec;", ".aps/crds/cnpg.ts"],
    ] as const) {
      const definitions = service.getDefinitionAtPosition(probe, document(source));
      assert(definitions?.some(d => resolve(d.fileName) === resolve(project, file)), `missing definition in ${file}`);
    }
    assert(diagnostics(cnpg + "const x: ClusterSpec = { apsDefinitelyNotAField: true };").includes(2353));
    assert(diagnostics(cnpg + 'const x: ClusterSpec = { instances: "wrong" };').includes(2322));
    assert(diagnostics(net + `const x = <NetworkPolicy ${metadata} spec={{ podSelector: {}, ingresss: [] }} />;`).some(code => [2353, 2561].includes(code)));
    assert(diagnostics('import { Namespace } from "@apsides/kubernetes/core/v1.ts";\n' +
      `const x = <Namespace ${metadata} />;`).includes(2322));
    assert(diagnostics("Bun.env.HOME").length > 0);
    assert(diagnostics(http + 'const x = <HttpService image="repo:latest" />;').includes(2322));
    assert(diagnostics(policy + cnpg +
      'resourcePolicy("platform/crd", Cluster, ({desired}) => { desired.spec?.unknownField; });').includes(2339));
    assert(diagnostics(policy + apps +
      'resourcePolicy("platform/immutable", Deployment, ({desired}) => { desired.metadata.name = "changed"; });').includes(2540));
    assert(diagnostics(policy + apps +
      'resourcePolicy("platform/data", Deployment, ({resources}) => { resourcesOf(resources, Deployment)[0]?.rolloutOn; });').includes(2339));
    return { status: "passed", typescript: ts.version, completions: completed, hoverDocumentation: true };
  } finally {
    service.dispose();
  }
}

const [flag, argument, ...extra] = process.argv.slice(2);
assert(argument && !extra.length && (flag === "--aps" || flag === "--project"), "expected --aps PATH or --project DIRECTORY");
if (flag === "--project") {
  console.log(JSON.stringify(verify(resolve(argument))));
} else {
  const root = mkdtempSync(join(tmpdir(), "aps-authoring-editor-"));
  try {
    const aps = resolve(argument);
    const project = join(root, "project");
    execFileSync(aps, ["init", "--directory", project], { timeout: 120_000 });
    // A first-time user should have a complete, policy-compliant workload
    // before fetching any extra schemas or creating external inputs.
    const artifact = join(root, "artifact");
    execFileSync(aps, ["compile", "--source", "program.tsx", "--output", artifact], { cwd: project });
    const plan = JSON.parse(readFileSync(join(artifact, "ir.json"), "utf8"));
    assert.equal(plan.resources.length, 3);
    const config = plan.resources.find((item: { kind: string }) => item.kind === "ConfigMap");
    const app = plan.resources.find((item: { kind: string }) => item.kind === "Deployment");
    const ref = app.desired.spec.template.spec.containers[0].env[0].valueFrom.configMapKeyRef;
    assert.equal(ref.name, config.name);
    assert.equal(config.desired.data[ref.key], "info");
    assert.equal(plan.inputs.length, 1);
    assert.equal(plan.inputs[0].managedResourceId, config.id);
    assert.equal(plan.reactions.length, 1);
    assert.deepEqual(plan.reactions[0].inputs, [plan.inputs[0].id]);
    assert.equal(plan.reactions[0].target, app.id);
    const lint = JSON.parse(execFileSync(aps, ["lint", "--artifact", artifact, "--profile", "production"],
      { cwd: project, encoding: "utf8" }));
    assert.equal(lint.status, "passed");
    previewEdits(aps, project, artifact, root);
    execFileSync(aps, ["crds", "fetch", "--url", crd, "--kind", "Cluster", "--version", "v1",
      "--output", ".aps/crds/cnpg.ts"], { cwd: project, timeout: 120_000 });
    console.log(JSON.stringify(verify(project)));
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}
