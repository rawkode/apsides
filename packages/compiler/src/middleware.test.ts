import assert from "node:assert/strict";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { spawnSync } from "node:child_process";
import { Deployment, Service, defineDomain } from "../../kubernetes/src/model.ts";
import { extractMiddlewareReferences, lowerMiddlewares } from "./middleware.ts";
import { buildFixtureOutputs, canonicalString, type ProductionIr } from "./fixtures.ts";

const author = `import { Deployment } from "@apsides/kubernetes";
import rollout from "./blue-green.ts";
export const app = <Deployment middleware={{handler:rollout,config:{service:frontend,prometheusUrl:"https://prometheus.example.com"}}} />;`;
const workflow = `import type { MiddlewareContext, DeploymentResource } from "@apsides/kubernetes/middleware";
import type { ResourceRef } from "@apsides/kubernetes";
type Config = {service:ResourceRef<"Service">;prometheusUrl:string};
export default async function rollout(ctx:MiddlewareContext<DeploymentResource,Config>) {
  const {service:serviceRef,prometheusUrl} = ctx.config;
  const service = ctx.resource(serviceRef);
  const [green,blue] = ctx.target.variants("green","blue");
  const active = await service.target([green,blue]);
  const next = active?.id === green.id ? blue : green;
  await next.apply({replicas:active ? 1 : ctx.target.replicas});
  await next.ready();
  await ctx.fetch(\`\${prometheusUrl}/api/v1/query?probe=\${next.revision}\`);
  await next.apply();
  await next.ready();
  await service.routeTo(next);
}`;
const sources = new Map([["program.tsx", author], ["blue-green.ts", workflow]]);
const extracted = extractMiddlewareReferences(sources);
assert.equal(extracted.references.length, 1);
assert.deepEqual(extracted.references[0], {
  source: { file: "program.tsx", line: 3, column: 32 }, site: {file:"program.tsx",line:3,column:20}, module: "blue-green.ts", export: "default",
  variants: ["green", "blue"], egress: [{config:["prometheusUrl"]}], services: [["service"]], serviceReads: [["service"]], applyFields: ["spec.replicas"],
});
assert.doesNotMatch(extracted.sources.get("program.tsx")!, /import rollout/);
assert.match(extracted.sources.get("program.tsx")!, /const rollout = Object.freeze/);
assert.equal(extracted.sources.get("blue-green.ts"), workflow, "runtime source is not executed or rewritten");
const exampleSources = new Map(await Promise.all(["program.tsx", "blue-green.ts", "metrics.ts"].map(async path => [path, await readFile(new URL(`../../../examples/blue-green/${path}`, import.meta.url), "utf8")] as const)));
const example = extractMiddlewareReferences(exampleSources).references[0]!;
assert.deepEqual(example.variants,["green","blue"]);
assert.deepEqual(example.egress,[{config:["prometheus"]}]);
assert.deepEqual(example.services,[["service"],["preview"]]);
assert.deepEqual(example.serviceReads,[["service"],["preview"]]);
assert.deepEqual(example.applyFields,["spec.replicas"]);
assert.equal(extractMiddlewareReferences(new Map([["program.tsx", author.replace("import rollout from", "import { rollout as policy } from").replace("handler:rollout", "handler:policy")], ["blue-green.ts", workflow.replace("export default async function", "export async function")]])).references[0]!.export, "rollout");

for (const [code, diagnostic] of [
  [workflow.replace('"green","blue"', 'ctx.config.key,"blue"'), /literal keys/],
  [workflow.replace('const {service:serviceRef,prometheusUrl}', 'let {service:serviceRef,prometheusUrl}'), /immutable const/],
  [workflow.replace('`${prometheusUrl}/api/v1/query?probe=${next.revision}`', 'ctx.config.dynamicHost()'), /fetch origin/],
  [workflow.replace('await next.apply({replicas:active ? 1 : ctx.target.replicas})', 'await next.apply({image:"unreviewed"})'), /unreviewed fields/],
  [workflow.replace('await next.apply({replicas:active ? 1 : ctx.target.replicas})', 'await next.apply(ctx.config.overrides)'), /literal.*replicas/],
  [workflow.replace('const [green,blue]', 'const alias=ctx; const [green,blue]'), /cannot escape/],
  [workflow.replace('const [green,blue]', 'const fetch=ctx.fetch; const [green,blue]'), /called directly/],
  [workflow.replace('const [green,blue]', 'function nested(ctx:unknown) {} const [green,blue]'), /cannot be shadowed/],
  [workflow.replace('const [green,blue]', 'if(true){ const prometheusUrl="https://other.example.com"; } const [green,blue]'), /cannot be shadowed/],
  [workflow + '\nimport "https://unlocked.example.com/mod.ts";', /locked local modules/],
  [workflow + '\nconst remote=import("./helper.ts");', /dynamic imports/],
] as const) assert.throws(() => extractMiddlewareReferences(new Map([["program.tsx", author], ["blue-green.ts", code]])), diagnostic);
assert.throws(() => extractMiddlewareReferences(new Map([["program.tsx", author.replace("handler:rollout", "handler:async () => {}")], ["blue-green.ts", workflow]])), /directly imported/);
assert.throws(() => extractMiddlewareReferences(new Map([["program.tsx", author.replace("handler:rollout", "handler:local").replace("export const app", "const local = rollout; export const app")], ["blue-green.ts", workflow]])), /directly imported/);
assert.throws(() => extractMiddlewareReferences(new Map([["program.tsx", author]])), /source lock/);
assert.throws(() => extractMiddlewareReferences(new Map([["program.tsx", author.replace('"./blue-green.ts";\n','"./blue-green.ts"; const later = 1;\n')], ["blue-green.ts", workflow]])), /must end their source line/);
const repeated = extractMiddlewareReferences(new Map([["program.tsx",author + '\nexport const second = <Deployment middleware={{handler:rollout,config:{}}} />;'],["blue-green.ts",workflow]]));
assert.equal(repeated.references.length,2);
assert.notDeepEqual(repeated.references[0]!.source,repeated.references[1]!.source);
assert.match(repeated.sources.get("program.tsx")!,/\$middleware: \[/);
assert.throws(() => extractMiddlewareReferences(new Map([["program.tsx", author.replace("export const app =", "const Wrapper=(rollout:unknown)=>")], ["blue-green.ts", workflow]])), /cannot be shadowed/);
assert.throws(() => extractMiddlewareReferences(new Map([["program.tsx", author.replace("export const app =", "const Wrapper=(Deployment:unknown)=>")], ["blue-green.ts", workflow]])), /cannot be shadowed/);

const source = { file: "program.tsx", line: 1, column: 1 };
const domain = defineDomain({ id: "middleware", namespace: "default", controlNamespace: "apsides-system", clusterBinding: "fixture", policyRef: "platform/test", enforcement: "api-bound", budgets: {maxResources:8,maxInputs:8,maxReactions:8,maxObjectBytes:32768,maxQueueDepth:8,maxConcurrentRequests:2}, provenance: {inputs:[{path:"program.tsx",sha256:"a".repeat(64)}]} });
domain.manage(new Deployment({id:"api",metadata:{name:"api",namespace:"default"},spec:{replicas:3,selector:{matchLabels:{app:"api"}},template:{metadata:{labels:{app:"api"}},spec:{containers:[{name:"api",image:`example.invalid/api@sha256:${"a".repeat(64)}`}]}}}}),{source});
domain.manage(new Service({id:"frontend",metadata:{name:"frontend",namespace:"default"},spec:{selector:{app:"api"},ports:[{port:80,targetPort:8080}]}}),{source});
const ir = domain.toIR();
const binding = {target:"api",reference:extracted.references[0]!,config:{service:{$resource:"frontend"},prometheusUrl:"https://PROMETHEUS.example.com"}};
const lowered = lowerMiddlewares(ir,[binding]);
assert.equal(ir.resources.length,2,"lowering leaves the source IR unchanged");
assert.deepEqual(lowered.resources.map(resource=>resource.id).sort(),["api-blue","api-green","frontend"]);
assert.equal(lowered.resources.find(resource=>resource.id==="frontend")!.middlewareSelectorOwner,"api-middleware");
assert.deepEqual(lowered.middlewares![0]!.egress,[{host:"prometheus.example.com",port:443}]);
assert.deepEqual(lowered.middlewares![0]!.services,["frontend"]);
assert.deepEqual(lowered.middlewares![0]!.serviceReads,["frontend"]);
assert.deepEqual(lowered.middlewares![0]!.applyFields,["spec.replicas"]);
assert.equal(lowered.middlewares![0]!.target.id,"api");
assert.equal(lowered.middlewares![0]!.bundleSha256, "", "lowering cannot pretend to have bundled runtime code");
const variant = lowered.resources.find(resource=>resource.id==="api-green")!;
assert.equal(variant.middlewareOwner,"api-middleware");
assert.equal((variant.desired as {spec:{selector:{matchLabels:Record<string,string>}}}).spec.selector.matchLabels["apsides.dev/variant"],"green");
const fixture = buildFixtureOutputs(lowered as unknown as ProductionIr);
for (const resource of [...fixture.fixtureIr.resources.filter(resource=>resource.kind==="Deployment"),fixture.fixtureIr.middlewares![0]!.target]) {
  const containers = (resource.desired as {spec:{template:{spec:{containers:{image:string;imagePullPolicy:string}[]}}}}).spec.template.spec.containers;
  assert.equal(containers[0]!.image,"apsides-fixture:local");
  assert.equal(containers[0]!.imagePullPolicy,"Never");
}
assert.equal(canonicalString(fixture.fixtureIr.middlewares![0]!.variants),canonicalString(lowered.middlewares![0]!.variants));
assert.ok(fixture.overlay.changes.some(change=>change.path.startsWith("/middlewares/0/target/desired/spec/template/spec/containers/")));
assert.throws(()=>lowerMiddlewares(ir,[{...binding,config:{...binding.config,prometheusUrl:"http://prometheus.example.com"}}]),/HTTPS/);
assert.throws(()=>lowerMiddlewares(ir,[{...binding,config:{...binding.config,prometheusUrl:"https://127.0.0.1"}}]),/DNS hostname/);
assert.throws(()=>lowerMiddlewares(ir,[{...binding,config:{...binding.config,service:{$resource:"api"}}}]),/Service/);
assert.throws(()=>lowerMiddlewares(ir,[{...binding,config:{...binding.config,service:{$resource:"frontend",extra:true}}}]),/serialized/);
assert.throws(()=>lowerMiddlewares(ir,[{...binding,reference:{...binding.reference,variants:["green","green"]}}]),/unique/);
const readOnlySources = new Map(sources);
readOnlySources.set("blue-green.ts",workflow.replace("await service.routeTo(next);", ""));
const readOnlyReference = extractMiddlewareReferences(readOnlySources).references[0]!;
assert.deepEqual(readOnlyReference.services,[]);
assert.deepEqual(readOnlyReference.serviceReads,[["service"]]);
const readOnly = lowerMiddlewares(ir,[{...binding,reference:readOnlyReference}]);
assert.equal(readOnly.resources.find(resource=>resource.id==="frontend")!.middlewareSelectorOwner,undefined);
assert.deepEqual(readOnly.middlewares![0]!.services,[]);
assert.deepEqual(readOnly.middlewares![0]!.serviceReads,["frontend"]);

// Prove the public generic JSX signature using an actual imported handler.
const temporary = await mkdtemp(join(tmpdir(),"apsides-middleware-types-"));
try {
  const sdk = new URL("../../kubernetes/src/index.ts",import.meta.url).href;
  const jsx = new URL("../../kubernetes/src/jsx-dev-runtime.ts",import.meta.url).href;
  await writeFile(join(temporary,"deno.json"),JSON.stringify({compilerOptions:{strict:true,jsx:"react-jsxdev",jsxImportSource:"@apsides/kubernetes"},imports:{"@apsides/kubernetes":sdk,"@apsides/kubernetes/jsx-dev-runtime":jsx}}));
  await writeFile(join(temporary,"rollout.ts"),`import type {DeploymentMiddleware,Middleware,DeploymentResource,ResourceRef} from "@apsides/kubernetes";
export type Config={threshold:number;nested?:{enabled:boolean};names?:string[];service?:ResourceRef<"Service">};
const rollout:DeploymentMiddleware<Config>=async ctx=>{
  const value:number=ctx.config.threshold;
  if(ctx.config.nested){
    // @ts-expect-error nested config is deeply frozen in the engine
    ctx.config.nested.enabled=false;
  }
  if(ctx.config.names){
    // @ts-expect-error config arrays are readonly
    ctx.config.names.push("mutation");
  }
  if(ctx.config.service) ctx.resource(ctx.config.service);
  void value;
};
const generic:Middleware<DeploymentResource,Config>=rollout;
void generic;
export default rollout;`);
  await writeFile(join(temporary,"program.tsx"),`import {Deployment} from "@apsides/kubernetes"; import rollout from "./rollout.ts";
const props={metadata:{name:"api",namespace:"default"},spec:{selector:{matchLabels:{app:"api"}},template:{metadata:{labels:{app:"api"}},spec:{containers:[{name:"api",image:"test"}]}}}};
const valid=<Deployment {...props} middleware={{handler:rollout,config:{threshold:1}}}/>;
const plain=<Deployment {...props}/>;
// @ts-expect-error config cannot widen the imported handler contract
const wrong=<Deployment {...props} middleware={{handler:rollout,config:{threshold:"bad"}}}/>;
// @ts-expect-error required config field
const missing=<Deployment {...props} middleware={{handler:rollout,config:{}}}/>;
// @ts-expect-error excess inline option
const extra=<Deployment {...props} middleware={{handler:rollout,config:{threshold:1,extra:true}}}/>;
void [valid,plain,wrong,missing,extra];`);
  const result=spawnSync(process.execPath,["check","--no-lock","--no-npm","--no-remote","--config",join(temporary,"deno.json"),join(temporary,"program.tsx")],{encoding:"utf8"});
  assert.equal(result.status,0,result.stderr);
} finally {await rm(temporary,{recursive:true,force:true});}
console.log("Imported middleware references, finite capabilities, source lowering and generic JSX config contracts passed.");
