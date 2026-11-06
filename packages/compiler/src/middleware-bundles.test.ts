import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { fileURLToPath } from "node:url";
import { compileApsides, prepareMiddlewareBundles, prepareMiddlewareSource } from "./compiler.ts";
import { extractMiddlewareReferences } from "./middleware.ts";

const sources = new Map(await Promise.all(["program.tsx", "blue-green.ts", "metrics.ts"].map(async path => [path, await readFile(new URL(`../../../examples/blue-green/${path}`, import.meta.url), "utf8")] as const)));
const references = extractMiddlewareReferences(sources).references;
const prepared = await prepareMiddlewareSource(sources,"program.tsx");
assert.equal(prepared.ir.middlewares!.length,1);
assert.equal(prepared.ir.resources.filter(resource=>resource.kind==="Deployment").length,2);
assert.equal(prepared.ir.resources.filter(resource=>resource.kind==="Service" && "middlewareSelectorOwner" in resource).length,2);
assert.equal(prepared.bundles.size,1);
assert.ok(!Object.hasOwn(prepared.ir,"middlewareDrafts"));
assert.equal(prepared.ir.middlewares![0]!.bundleSha256,prepared.bundles.get(prepared.ir.middlewares![0]!.id)!.sha256);
const config = (prepared.ir.middlewares![0] as unknown as {config:Record<string,unknown>}).config;
assert.deepEqual(config.maxErrorRate,{$number:"3f847ae147ae147b"});
for (const value of [-0,1e20,1e-7,Number.MIN_VALUE,Number.MAX_VALUE,Number.MAX_SAFE_INTEGER+1]) {
  const numeric = new Map(sources);
  numeric.set("program.tsx",sources.get("program.tsx")!.replace(/maxErrorRate:\s*0\.01/,`maxErrorRate: ${Object.is(value,-0)?"-0":value}`));
  const result = await prepareMiddlewareSource(numeric,"program.tsx");
  const bytes=new Uint8Array(8);
  new DataView(bytes.buffer).setFloat64(0,value,false);
  const hex=Array.from(bytes,byte=>byte.toString(16).padStart(2,"0")).join("");
  assert.deepEqual((result.ir.middlewares![0] as unknown as {config:Record<string,unknown>}).config.maxErrorRate,{$number:hex});
}
const forged = new Map(sources);
forged.set("program.tsx",sources.get("program.tsx")!.replace(/maxErrorRate:\s*0\.01/,'maxErrorRate: ({$number:"3f847ae147ae147b"} as unknown as number)'));
await assert.rejects(prepareMiddlewareSource(forged,"program.tsx"),/reserved resource or numeric markers/);
const nested = new Map(sources);
nested.set("blue-green.ts",sources.get("blue-green.ts")!.replace("type Config = {", "type Config = { values?: {scalar:number;items:readonly number[]};"));
nested.set("program.tsx",sources.get("program.tsx")!.replace(/maxErrorRate:\s*0\.01/,'values: {scalar:0,items:[0,-0,0.01,Number.MIN_VALUE,Number.MAX_VALUE,Number.MAX_SAFE_INTEGER+1]}, maxErrorRate: 0.01'));
const nestedPrepared=await prepareMiddlewareSource(nested,"program.tsx");
const nestedConfig=(nestedPrepared.ir.middlewares![0] as unknown as {config:Record<string,unknown>}).config;
assert.deepEqual(nestedConfig.values,{scalar:0,items:[0,{$number:"8000000000000000"},{$number:"3f847ae147ae147b"},{$number:"0000000000000001"},{$number:"7fefffffffffffff"},{$number:"4340000000000000"}]});
for (const key of ["$number","$resource"]) {
  const collision=new Map(nested);
  collision.set("program.tsx",nested.get("program.tsx")!.replace("scalar:0",`scalar: ({${JSON.stringify(key)}:"forged",extra:true} as unknown as number)`));
  await assert.rejects(prepareMiddlewareSource(collision,"program.tsx"),/reserved resource or numeric markers/);
}
const repeatedProgram=`import {Controller,Deployment} from "@apsides/kubernetes";
import rollout from "./rollout.ts";
const spec={replicas:3,selector:{matchLabels:{app:"example"}},template:{metadata:{labels:{app:"example"}},spec:{containers:[{name:"app",image:"example:v1"}]}}};
export default <Controller id="repeated" namespace="default" controlNamespace="control" clusterBinding="cluster" policyRef="policy" enforcement="api-bound" budgets={{maxResources:8,maxInputs:8,maxReactions:8,maxObjectBytes:262144,maxQueueDepth:8,maxConcurrentRequests:2}}>
  <Deployment id="first" metadata={{name:"first",namespace:"default"}} spec={spec} middleware={{handler:rollout,config:{replicas:1}}}/>
  <Deployment id="second" metadata={{name:"second",namespace:"default"}} spec={spec} middleware={{handler:rollout,config:{replicas:2}}}/>
</Controller>;`;
const repeatedHandler=`import type {MiddlewareContext,DeploymentResource} from "@apsides/kubernetes";
export default async function rollout(ctx:MiddlewareContext<DeploymentResource,{replicas:number}>){const [candidate]=ctx.target.variants("candidate"); await candidate.apply({replicas:ctx.config.replicas}); await candidate.ready();}`;
const repeatedPrepared=await prepareMiddlewareSource(new Map([["program.tsx",repeatedProgram],["rollout.ts",repeatedHandler]]),"program.tsx");
assert.deepEqual(repeatedPrepared.ir.middlewares!.map(middleware=>middleware.source.line),[5,6]);
assert.equal(repeatedPrepared.ir.middlewares![0]!.source.column,repeatedProgram.split("\n")[4]!.indexOf("middleware=")+1);
assert.equal(repeatedPrepared.ir.middlewares![1]!.source.column,repeatedProgram.split("\n")[5]!.indexOf("middleware=")+1);
const first = await prepareMiddlewareBundles(sources,references);
const second = await prepareMiddlewareBundles(sources,references);
assert.deepEqual(first,second,"the complete runtime closure is independently reproducible");
const bundle = first.get("blue-green.ts")!;
assert.equal(bundle.sha256,createHash("sha256").update(bundle.code).digest("hex"));
assert.match(bundle.code,/export/);
assert.doesNotMatch(bundle.code,/@apsides\/kubernetes/,"type-only SDK dependencies are erased");
const unavailable = new Map(sources);
unavailable.set("blue-green.ts",sources.get("blue-green.ts")!.replace("const service =", "Deno.env.get('FORBIDDEN'); const service ="));
await assert.rejects(prepareMiddlewareBundles(unavailable,references),/deno failed/);
const globals = new Map(sources);
globals.set("blue-green.ts",sources.get("blue-green.ts")!.replace("const service =", "new SharedArrayBuffer(1); const service ="));
await assert.rejects(prepareMiddlewareBundles(globals,references),/SharedArrayBuffer/);
for (const operation of ["Date.now()", "new Date()", "Math.random()", "Math['random']()", "const { random } = Math", "const math = Math", "Intl.DateTimeFormat()", "new WeakRef({})", "new FinalizationRegistry(() => {})", "globalThis['Date'].now()", "const key='Date'; globalThis[key].now()", "performance.now()", "Temporal.Now.instant()", "crypto.randomUUID()"] as const) {
  const nondeterministic = new Map(sources);
  nondeterministic.set("blue-green.ts",sources.get("blue-green.ts")!.replace("const service =",`${operation}; const service =`));
  await assert.rejects(prepareMiddlewareBundles(nondeterministic,references),/durable replay does not provide/,operation);
}
const temporary = await mkdtemp(join(tmpdir(),"apsides-middleware-source-"));
try {
  const output = join(temporary,"compiled");
  await compileApsides(fileURLToPath(new URL("../../../examples/blue-green/program.tsx",import.meta.url)),output);
  const emitted=JSON.parse(await readFile(join(output,"ir.json"),"utf8")) as {middlewares:{id:string;bundleSha256:string}[]};
  assert.equal(emitted.middlewares.length,1);
  const middleware=emitted.middlewares[0]!;
  assert.equal(createHash("sha256").update(await readFile(join(output,"middlewares",`${middleware.id}.js`))).digest("hex"),middleware.bundleSha256);
} finally {await rm(temporary,{recursive:true,force:true});}
console.log("Middleware runtime modules are separately sandbox-typechecked, deterministically bundled and digest-bound.");
