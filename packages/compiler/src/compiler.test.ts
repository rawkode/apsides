import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { compileApsides } from "./compiler.ts";
import { evaluate, isolation } from "./evaluate.ts";
import { buildFixtureOutputs } from "./fixtures.ts";

const root = await mkdtemp(join(tmpdir(), "apsides-source-tests-"));
const digest = (value: string): string => createHash("sha256").update(value).digest("hex");
let sequence = 0;

const valid = `import { ConfigMap, Controller, Deployment, useResourceRef, useSecret } from "@apsides/kubernetes";
const Workload = () => {
  const config = useResourceRef("ConfigMap");
  const secret = useSecret({id:"secret",name:"secret"});
  return <>
    <ConfigMap id="config" ref={config} metadata={{name:"config",namespace:"workload"}} data={{mode:"test"}} />
    <Deployment id="api" metadata={{name:"api",namespace:"workload"}} rolloutOn={[config.data,secret.data]} spec={{selector:{matchLabels:{app:"api"}},template:{metadata:{labels:{app:"api"}},spec:{containers:[{name:"api",image:"example.invalid/api@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}]}}}} />
  </>;
};
export default () => {
  return <Controller id="test" namespace="workload" controlNamespace="apsides-system" clusterBinding="fixture" policyRef="platform/test" enforcement="api-bound" budgets={{maxResources:8,maxInputs:8,maxReactions:8,maxObjectBytes:32768,maxQueueDepth:8,maxConcurrentRequests:2}}><Workload /></Controller>;
};
`;

type Dependency = {path:string;source:string;declared:boolean};
const plain = (message: string): string => message.replaceAll(/\x1b\[[0-9;]*m/g, "");
const rejectsWith = (operation: Promise<unknown>, diagnostic: RegExp, label: string, forbidden?: RegExp): Promise<void> => assert.rejects(operation, (error: unknown) => {
  assert.ok(error instanceof Error, `${label} must reject with an Error`);
  assert.match(plain(error.message), diagnostic, `${label} must be rejected with its diagnostic`);
  if (forbidden) assert.doesNotMatch(plain(error.message), forbidden, `${label} diagnostic must not match ${forbidden}`);
  return true;
});
const fixture = async (source: string, lockDigest = digest(source), dependencies: readonly Dependency[] = []): Promise<{sourcePath:string;output:string}> => {
  const id = sequence++;
  const directory = join(root, `case-${id}`);
  await import("node:fs/promises").then(fs => fs.mkdir(directory));
  const sourcePath = join(directory, "source.tsx");
  await writeFile(sourcePath, source);
  for (const dependency of dependencies) await writeFile(join(directory, dependency.path), dependency.source);
  const inputs = [{path:"source.tsx",sha256:lockDigest}, ...dependencies.filter(dependency => dependency.declared).map(dependency => ({path:dependency.path,sha256:digest(dependency.source)}))].sort((left, right) => left.path < right.path ? -1 : 1);
  const lock = { entry: "source.tsx", inputs, schemaVersion: "apsides.dev/source-lock/v1" };
  await writeFile(join(directory, "apsides.lock.json"), `${JSON.stringify(lock,null,2)}\n`);
  return {sourcePath,output:join(directory,"out")};
};

try {
  const setup = 'const label = "🚀";\n';
  const source = setup + 'JSON.stringify({label})';
  assert.equal(await evaluate(source, setup.length), '{"label":"🚀"}');
  for (const boundary of [NaN, -1, 0, 0.5, source.length, source.length + 1]) {
    await assert.rejects(evaluate(source, boundary), /invalid isolated evaluator setup boundary/);
  }
  await assert.rejects(evaluate(setup + 'while (true) {}', setup.length),
    (error: unknown) => (error as {message?: string})?.message === "interrupted");
  const first = await fixture(valid); const second = await fixture(valid);
  await compileApsides(first.sourcePath, first.output);
  await compileApsides(second.sourcePath, second.output);
  const files = (await readdir(first.output)).sort();
  assert.deepEqual(files, ["build-inputs.json","evaluate.mjs","fixture-catalogue.json","fixture-coverage.json","fixture-ir.json","fixture-overlay.json","fixtures.json","ir.json","program.mjs","program.mjs.map","source-map.json"]);
  for (const file of files) assert.equal(await readFile(join(first.output,file),"utf8"), await readFile(join(second.output,file),"utf8"), `${file} must be reproducible across output paths`);

  const inputs = JSON.parse(await readFile(join(first.output,"build-inputs.json"),"utf8"));
  assert.equal(inputs.reproducibility.observedEqual, true);
  assert.equal(inputs.reproducibility.constrainedInputProof, true);
  assert.equal(inputs.toolchain.ses.version, "2.4.1");
  assert.match(inputs.toolchain.ses.bundleSha256, /^[0-9a-f]{64}$/);
  assert.equal(inputs.evaluation.sandbox.engine, "SES");
  assert.equal(inputs.evaluation.runtime, "QuickJS-Wasm");
  assert.equal(inputs.evaluation.isolation.hostCallbacks, false);
  assert.equal(inputs.evaluation.isolation.moduleLoader, false);
  assert.equal(inputs.evaluation.isolation.memoryLimitBytes, 128 * 1024 * 1024);
  assert.equal(inputs.evaluation.isolation.setupDeadlineMs, 15_000);
  assert.equal(inputs.evaluation.isolation.deadlineMs, 10_000);
  assert.deepEqual(inputs.evaluation.isolation, isolation);
  const evaluationSource = await readFile(join(first.output, inputs.evaluation.entryIdentity), "utf8");
  assert(evaluationSource.slice(inputs.evaluation.setupCodeUnits).startsWith("const compartment = new Compartment"));
  assert.equal(inputs.toolchain.bun.version, Bun.version);
  assert.equal(inputs.typecheck.engine, "typescript");
  assert.deepEqual(inputs.evaluation.sandbox.endowments, ["buildContext"]);
  assert.equal(inputs.evaluation.sandbox.moduleLoader, false);
  assert.equal(inputs.evaluation.sandbox.lockdown.localeTaming, "safe");
  assert.equal(inputs.evaluation.sandbox.lockdown.errorTaming, "safe");
  assert.equal(inputs.compilerClosure.schemaVersion, "apsides.dev/compiler-closure/v4");
  assert.deepEqual(inputs.compilerClosure.authoringCompiler.sdk, inputs.sdk);
  assert.deepEqual(inputs.compilerClosure.authoringCompiler.toolchain, inputs.toolchain);
  assert.equal(inputs.compilerClosure.nativeCompiler, null, "native packaging must finalize the compiler closure");
  assert.match(inputs.compilerClosureDigest, /^sha256:[0-9a-f]{64}$/);
  assert.equal(inputs.bundleSha256, digest(await readFile(join(first.output,"program.mjs"),"utf8")));
  assert.equal(inputs.evaluationSourceSha256, digest(evaluationSource));
  assert.notEqual(inputs.evaluationBundleSha256, digest(await readFile(join(first.output,"program.mjs"),"utf8")), "evaluation identity must not alias the emitted ESM bundle");
  assert.equal(inputs.evaluation.entryIdentity, "evaluate.mjs");
  assert.deepEqual(inputs.evaluation.environment, { TZ: "UTC", LANG: "C", LC_ALL: "C" });
  assert.deepEqual(inputs.toolchain.bun.cachePolicy, { variable: "BUN_INSTALL_CACHE_DIR", lifetime: "per-process", shared: false });
  assert.deepEqual(inputs.compilerClosure.authoringCompiler.toolchain.bun, inputs.toolchain.bun);
  assert.ok(inputs.toolchain.compilerFiles.some((f: { path: string }) => f.path === "@apsides/compiler/bun-child.ts"));
  assert.ok(!JSON.stringify(inputs).includes("apsides-bun-"));
  assert.equal(inputs.typecheck.status, "passed");
  assert.match(inputs.toolchain.bun.executableSha256, /^[0-9a-f]{64}$/);
  assert.match(inputs.sdk.sha256, /^[0-9a-f]{64}$/);

  const production = JSON.parse(await readFile(join(first.output,"ir.json"),"utf8"));
  const fixtureIr = JSON.parse(await readFile(join(first.output,"fixture-ir.json"),"utf8"));
  const fixtures = JSON.parse(await readFile(join(first.output,"fixtures.json"),"utf8"));
  const overlay = JSON.parse(await readFile(join(first.output,"fixture-overlay.json"),"utf8"));
  const coverage = JSON.parse(await readFile(join(first.output,"fixture-coverage.json"),"utf8"));
  assert.equal(production.testOnly, false);
  assert.equal(fixtureIr.testOnly, true);
  assert.equal(fixtures.productionReady, false);
  assert.equal(fixtures.inputs.length, 1, "observed Secret fixture is generated from IR");
  assert.equal(fixtures.inputs[0].data.value, "synthetic-secret-secret");
  assert.equal(fixtures.workloadSubstitutions[0].containers[0].imagePullPolicy, "Never");
  assert.equal(overlay.preservation.compilerVerified, true);
  assert.equal(coverage.summary.requiredCases, 29, "coverage contains only mode-applicable core scenarios plus one mutation check per reaction");
  const managedCoverage = coverage.reactions.find((reaction: {id:string}) => reaction.id === "rollout-managed-config-api");
  const observedCoverage = coverage.reactions.find((reaction: {id:string}) => reaction.id === "rollout-secret-api");
  assert.deepEqual(managedCoverage.cases.map((entry: {scenario:string}) => entry.scenario).sort(), ["accepted-write-restart","field-conflict","initial-evaluation","irrelevant-change","managed-drift-repair","managed-missing","managed-read-denial","managed-unavailable","out-of-scope-change","reaction-contribution-removed","rollout-readiness","same-value-replay"]);
  assert.ok(!managedCoverage.cases.some((entry: {scenario:string}) => entry.scenario === "projected-change"), "managed data drift must not be represented as an observed input change");
  assert.deepEqual(managedCoverage.cases.find((entry: {scenario:string}) => entry.scenario === "managed-drift-repair").applicability, {inputModes:["managed"],inputIds:["managed-config"],managedResourceIds:["config"]});
  assert.deepEqual(observedCoverage.cases.find((entry: {scenario:string}) => entry.scenario === "projected-change").applicability, {inputModes:["observed"],inputIds:["secret"],managedResourceIds:[]});
  const consumesSecret = structuredClone(production);
  const consumer = consumesSecret.resources.find((resource: {id:string}) => resource.id === "api");
  consumer.desired.spec.template.spec.containers = [
    {name:"api",image:"example.invalid/api",env:[{name:"URI",valueFrom:{secretKeyRef:{name:"secret",key:"uri"}}}]},
    {name:"sidecar",image:"example.invalid/sidecar",env:[{name:"USER",valueFrom:{secretKeyRef:{name:"secret",key:"username"}}}]},
  ];
  const beforeFixtures = JSON.stringify(consumesSecret);
  const consumed = buildFixtureOutputs(consumesSecret);
  assert.deepEqual(Object.keys(consumed.fixtures.inputs[0]?.data ?? {}).sort(), ["uri","username","value"]);
  assert.equal(consumed.fixtures.inputs[0]?.data?.uri, "synthetic-secret-secret");
  assert.equal(JSON.stringify(consumesSecret), beforeFixtures, "fixture seeds do not mutate production IR");
  consumer.namespace = "other";
  assert.deepEqual(Object.keys(buildFixtureOutputs(consumesSecret).fixtures.inputs[0]?.data ?? {}), ["value"]);
  const prepared = structuredClone(production);
  const preparedPod = prepared.resources.find((resource: {id:string}) => resource.id === "api").desired.spec.template.spec;
  preparedPod.initContainers = [{name:"prepare",image:"example.invalid/api",env:[{name:"TOKEN",valueFrom:{secretKeyRef:{name:"secret",key:"token"}}}]}];
  const preparedOutputs = buildFixtureOutputs(prepared);
  assert.deepEqual(preparedOutputs.fixtures.workloadSubstitutions[0]?.containers.map(container => container.name), ["prepare","api"]);
  assert.ok(Object.hasOwn(preparedOutputs.fixtures.inputs[0]?.data ?? {}, "token"));
  const forced = structuredClone(production);
  forced.resources.find((resource: {id:string}) => resource.id === "api").force = true;
  const forcedCoverage = buildFixtureOutputs(forced).coverage;
  assert.ok(forcedCoverage.reactions.every(reaction => reaction.cases.some(entry => entry.scenario === "forced-field-conflict")));
  assert.ok(forcedCoverage.reactions.every(reaction => !reaction.cases.some(entry => entry.scenario === "field-conflict")));
  const mixed = structuredClone(production);
  mixed.reactions = [{ ...mixed.reactions[0], id: "mixed-rollout", inputs: ["managed-config", "secret"] }];
  const mixedCoverage = buildFixtureOutputs(mixed).coverage;
  assert.equal(mixedCoverage.summary.requiredCases, 21, "mixed reactions retain common, observed, managed, and mutation cases");
  const mixedReaction = mixedCoverage.reactions[0];
  assert.ok(mixedReaction);
  assert.deepEqual(mixedReaction.cases.find((entry: {scenario:string}) => entry.scenario === "initial-evaluation")?.applicability, {inputModes:["managed","observed"],inputIds:["managed-config","secret"],managedResourceIds:["config"]});
  assert.deepEqual(mixedReaction.cases.find((entry: {scenario:string}) => entry.scenario === "projected-change")?.applicability, {inputModes:["observed"],inputIds:["secret"],managedResourceIds:[]});
  assert.deepEqual(mixedReaction.cases.find((entry: {scenario:string}) => entry.scenario === "managed-drift-repair")?.applicability, {inputModes:["managed"],inputIds:["managed-config"],managedResourceIds:["config"]});
  const emptyManaged = structuredClone(production);
  emptyManaged.resources.find((resource: {id:string}) => resource.id === "config").desired.data = {};
  emptyManaged.reactions = [emptyManaged.reactions.find((reaction: {id:string}) => reaction.id === "rollout-managed-config-api")];
  const emptyManagedReaction = buildFixtureOutputs(emptyManaged).coverage.reactions[0];
  assert.ok(emptyManagedReaction);
  const emptyManagedCases = emptyManagedReaction.cases;
  assert.ok(!emptyManagedCases.some((entry: {scenario:string}) => entry.scenario === "managed-drift-repair"), "empty managed data has no owned value that can prove repair");
  assert.deepEqual(emptyManagedCases.filter((entry: {scenario:string}) => entry.scenario.startsWith("managed-")).map((entry: {scenario:string}) => entry.scenario), ["managed-missing","managed-read-denial","managed-unavailable"]);
  assert.ok(coverage.reactions.every((reaction: {source:{file:string}}) => reaction.source.file === "source.tsx"));
  assert.notEqual(overlay.productionIrSha256, overlay.fixtureIrSha256);

  // Filenames and source text in a ConfigMap are data, even when they
  // resemble syntax that the isolated evaluator refuses to execute.
  const literalData = {
    title: "🌱 développement",
    "import.sh": "#!/bin/sh\ncd /etc/tartan/disks\n./import.sh\n",
    "index.html": "<!-- import('example') -->\n<!-->\\<!-- / -->",
    "test.js": "import /* example */ ('x'); eval('example'); import.meta.url",
    "windows": "C:\\import.sh",
  };
  const sourceWithData = valid.replace('mode:"test"', () =>
    '...' + JSON.stringify(literalData) + ', page: `<!-- ${["Config", "Map"].join("")} -->`');
  const dataProgram = await fixture(sourceWithData);
  await compileApsides(dataProgram.sourcePath, dataProgram.output);
  const dataIr = JSON.parse(await readFile(join(dataProgram.output, "ir.json"), "utf8"));
  const configData = dataIr.resources.find((r: {id: string}) => r.id === "config").desired.data;
  assert.deepEqual(configData, {...literalData, page: "<!-- ConfigMap -->"});
  const dynamic = await fixture(sourceWithData.replace("return <Controller", "import('./source.tsx'); return <Controller"));
  await rejectsWith(compileApsides(dynamic.sourcePath, dynamic.output),
    /runtime imports are not declared build inputs/, "executable import alongside literal data");
  const rawText = await fixture(valid.replace('mode:"test"', 'mode:String.raw`import.sh`'));
  await rejectsWith(compileApsides(rawText.sourcePath, rawText.output), /SES_IMPORT_REJECTED/,
    "tagged templates with observable raw escapes retain the SES restriction");

  const badLock = await fixture(valid, "0".repeat(64));
  await rejectsWith(compileApsides(badLock.sourcePath,badLock.output), /lock digest mismatch/, "lock digest mismatch");
  const typeError = await fixture(valid.replace("const Workload = () => {", "const Workload = () => {\n  const broken: string = 1;"));
  await rejectsWith(compileApsides(typeError.sourcePath,typeError.output), /TS2322 \[ERROR\]: Type 'number' is not assignable to type 'string'\.[\s\S]*source\.tsx:3:\d+/, "type error");
  // Check both layers. Even a TypeScript cast cannot confer host authority.
  const evaluation = (message: string): RegExp => new RegExp(String.raw`isolated evaluation failed: TypeError: ${message}`);
  for (const [name, expression, diagnostic] of [
    ["clock", "Date.now()", evaluation(String.raw`secure mode Calling %SharedDate%\.now\(\) throws`)],
    ["random", "Math.random()", evaluation(String.raw`secure mode %SharedMath%\.random\(\) throws`)],
    ["Bun ambient authority", "Bun.env.HOME", /TS\d+ .*Cannot find name 'Bun'/],
    ["filesystem read", "(globalThis as any).Bun.file('/etc/hosts')", evaluation(".*file.*undefined")],
    ["network access", "(globalThis as any).fetch('https://example.invalid/')", evaluation(".*not a function")],
    ["network socket", "(globalThis as any).Bun.connect({hostname:'127.0.0.1',port:9})", evaluation(".*connect.*undefined")],
    ["dynamic module loading", "import('./source.tsx')", /runtime imports are not declared build inputs/],
    ["WebAssembly", "(globalThis as any).WebAssembly.compile(new Uint8Array())", evaluation(".*compile.*undefined")],
    ["CompressionStream", "new (globalThis as any).CompressionStream('gzip')", evaluation(".*not a function")],
    ["ReadableStream", "new (globalThis as any).ReadableStream()", evaluation(".*not a function")],
    ["constructor escape", "({}).constructor.constructor('return globalThis')()", evaluation(String.raw`Function\.prototype\.constructor is not a valid constructor\.`)],
    ["prototype mutation", "Array.prototype.push = () => 0", evaluation(".*read.only.*push.*")],
  ] as const) {
    const item = await fixture(valid.replace("return <Controller", `${expression}; return <Controller`));
    await rejectsWith(compileApsides(item.sourcePath,item.output), diagnostic, name);
  }
  const dom = await fixture('/// <reference lib="dom" />\n' + valid);
  await rejectsWith(compileApsides(dom.sourcePath, dom.output), /lib\.dom\.d\.ts/, "ambient declarations outside the closed ES library");
  const dependency = {path:"dependency.ts",source:'export const declared = "present";\n'};
  const importsDependency = `import { declared } from "./dependency.ts";\nif (declared !== "present") throw new Error("dependency differs");\n${valid}`;
  const declared = await fixture(importsDependency, digest(importsDependency), [{...dependency,declared:true}]);
  await compileApsides(declared.sourcePath,declared.output);
  const undeclared = await fixture(importsDependency, digest(importsDependency), [{...dependency,declared:false}]);
  // The diagnostic names the missing module and the importing source line,
  // and the build stops at typecheck, before evaluation.
  await rejectsWith(compileApsides(undeclared.sourcePath,undeclared.output), /TS2307 \[ERROR\]: Cannot find module '[^'\n]*\/dependency\.ts'[^\n]*\n\s+at [^\n]*\/source\.tsx:1:\d+/, "undeclared import", /error: Uncaught/);
  // Handler chaining compiles end to end: a handler output's `.changed`
  // type-checks as an <On trigger> and the output itself as an <On inputs>
  // entry, and both lower to that output's Output-mode input.
  const chained = `import { Controller, On, useConfigMap, useHandlerOutput } from "@apsides/kubernetes";
const Chain = () => {
  const settings = useConfigMap({ name: "settings" });
  const raw = useHandlerOutput({ id: "raw-flags", name: "raw-flags" });
  const derived = useHandlerOutput({ id: "derived", name: "derived" });
  return <>
    <On id="fetch-raw" trigger={settings.changed} handler="./a.ts#fetchRaw" inputs={[settings]} egress={["flags.example.com"]} outputs={[raw]} />
    <On id="derive" trigger={raw.changed} handler="./b.ts#derive" inputs={[raw]} outputs={[derived]} />
  </>;
};
export default () => {
  return <Controller id="chain" namespace="workload" controlNamespace="apsides-system" clusterBinding="fixture" policyRef="platform/test" enforcement="api-bound" budgets={{maxResources:8,maxInputs:8,maxReactions:8,maxObjectBytes:32768,maxQueueDepth:8,maxConcurrentRequests:2}}><Chain /></Controller>;
};
`;
  const chainModules = [
    {path:"a.ts",source:"export async function fetchRaw(): Promise<void> {}\n",declared:true},
    {path:"b.ts",source:"export async function derive(): Promise<void> {}\n",declared:true},
  ];
  const chain = await fixture(chained, digest(chained), chainModules);
  await compileApsides(chain.sourcePath,chain.output);
  const chainIR = JSON.parse(await readFile(join(chain.output,"ir.json"),"utf8"));
  const rawInput = chainIR.inputs.find((input: {mode:string;managedResourceId?:string}) => input.mode === "output" && input.managedResourceId === "raw-flags");
  assert.ok(rawInput, "the upstream output has an Output-mode input");
  const derive = chainIR.handlers.find((handler: {id:string}) => handler.id === "derive");
  assert.equal(derive.trigger.input, rawInput.id, "the downstream trigger is the upstream output's Output-mode input");
  assert.deepEqual(derive.inputs, [rawInput.id], "the downstream reads the upstream output");
  assert.deepEqual(derive.outputs, ["derived"]);
  assert.deepEqual(chainIR.handlers.find((handler: {id:string}) => handler.id === "fetch-raw").outputs, ["raw-flags"]);
  const looped = chained.replace("trigger={raw.changed} handler=\"./b.ts#derive\" inputs={[raw]}", "trigger={derived.changed} handler=\"./b.ts#derive\" inputs={[raw, derived]}");
  assert.notEqual(looped, chained, "the self-trigger rewrite applies");
  const loop = await fixture(looped, digest(looped), chainModules);
  await rejectsWith(compileApsides(loop.sourcePath,loop.output), /handler derive may not trigger on or read its own output \(source\.tsx:8:\d+\)/, "self-triggering handler");
  const tamed = await fixture(valid.replace("return <Controller", "if ('b'.localeCompare('a') <= 0 || new Error().stack !== '') throw new Error('unsafe SES taming'); return <Controller"));
  await compileApsides(tamed.sourcePath,tamed.output);
  console.log("Apsides source build passed: locked snapshots, TypeScript typecheck, declared-input closure and denied capabilities with their diagnostics, two-build/two-evaluation equality, source maps, generated fixtures, preservation diff, and scenario coverage.");
} finally { await rm(root,{recursive:true,force:true}); }
