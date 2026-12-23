import assert from "node:assert/strict";
import {
  Controller, HttpService, httpService, policies, policyProfiles, isPinnedImage, pinnedImage,
  type ApsidesIR, type HttpServiceProps,
} from "./index.ts";
import { renderExport } from "./compiler.ts";
import { jsxDEV } from "./jsx-dev-runtime.ts";

const props = {
  name: "site", namespace: "team", runAsUser: 101, containerPort: 8080,
  image: `example.invalid/team/site@sha256:${"a".repeat(64)}`,
  readinessPath: "/ready",
  resources: {requests: {cpu: "25m", memory: "32Mi"}, limits: {memory: "128Mi"}},
} satisfies HttpServiceProps;
assert.equal(pinnedImage(props.image), props.image);
assert(isPinnedImage(`localhost:5000/team/api:v2@sha256:${"b".repeat(64)}`));
for (const invalid of ["repo:latest", "invalid " + props.image, "https://" + props.image,
  "repo@sha256:" + "0".repeat(64), props.image + "@extra"]) {
  assert(!isPinnedImage(invalid));
  assert.throws(() => pinnedImage(invalid), /non-placeholder sha256/);
}
const source = {fileName: "apsides:/source/program.tsx", lineNumber: 13, columnNumber: 5};
const compile = (spec: HttpServiceProps) => renderExport(jsxDEV(Controller, {
  id: "test", namespace: spec.namespace, controlNamespace: "apsides-system",
  clusterBinding: "local", policyRef: "platform/test", enforcement: "api-bound",
  policies: [...policyProfiles.production, policies.serviceSelectors],
  budgets: {maxResources: 4, maxInputs: 4, maxReactions: 4,
    maxObjectBytes: 65_536, maxQueueDepth: 16, maxConcurrentRequests: 2},
  children: jsxDEV(HttpService, spec, undefined, false, source),
}, undefined, false, source), {provenance: {inputs: [{path: "program.tsx", sha256: "a".repeat(64)}]}}) as ApsidesIR;

const ir = compile(props);
assert.deepEqual(ir.resources.map(resource => resource.kind).sort(), ["Deployment", "Service"]);
for (const resource of ir.resources) {
  assert.deepEqual({...resource.source}, {file: "program.tsx", line: 13, column: 5});
}
const {deployment, service, selector} = httpService(props);
assert.deepEqual(deployment.spec.selector, selector);
assert.deepEqual(service.spec.selector, selector.matchLabels);
assert.equal(service.spec.ports[0]?.targetPort, deployment.spec.template.spec.containers[0]?.ports[0]?.name);
assert.equal(deployment.spec.replicas, 2);
const delegated = httpService({...props, replicas: "external"});
assert(!Object.hasOwn(delegated.deployment.spec, "replicas"));
assert.deepEqual(delegated.deployment.spec.template, deployment.spec.template);
assert.deepEqual(delegated.service, service);
assert.equal(deployment.spec.template.spec.automountServiceAccountToken, false);
assert.equal(deployment.spec.template.spec.containers[0]?.securityContext.readOnlyRootFilesystem, true);
assert(!("volumes" in deployment.spec.template.spec));
assert(!("livenessProbe" in deployment.spec.template.spec.containers[0]!));
const extended = httpService({...props, labels: {revision: "b"}, servicePort: 8081, runAsGroup: 102,
  livenessPath: "/live", tmpSize: "64Mi", replicas: 0});
assert.equal(extended.deployment.spec.replicas, 0);
assert.deepEqual(extended.selector, selector);
assert.equal(extended.service.spec.ports[0]?.port, 8081);
assert.equal(extended.deployment.spec.template.spec.securityContext.runAsGroup, 102);
assert.equal(extended.deployment.spec.template.spec.volumes?.[0]?.emptyDir.sizeLimit, "64Mi");
assert.equal(extended.deployment.spec.template.spec.containers[0]?.livenessProbe?.httpGet.path, "/live");
for (const [change, message] of [
  [{containerPort: 0}, /containerPort/],
  [{servicePort: 65_536}, /servicePort/],
  [{name: "BAD"}, /name/],
  [{runAsUser: 0}, /runAsUser/],
  [{image: "site:latest"}, /digest/],
  [{image: `site@sha256:${"0".repeat(64)}`}, /digest/],
  [{readinessPath: "missing-slash"}, /probe paths/],
  [{tmpSize: "0Mi"}, /tmpSize/],
  [{tmpSize: "400m"}, /tmpSize/],
  [{resources: {...props.resources, limits: {memory: "32M"}}}, /limits.memory.*at least/],
  [{resources: {...props.resources, limits: {memory: "32Mi", cpu: ".024"}}}, /limits.cpu.*at least/],
  [{resources: {...props.resources, requests: {cpu: "500u", memory: "16Mi"}}}, /requests.cpu.*millicores/],
  [{labels: {"app.kubernetes.io/name": "someone-else"}}, /selector/],
] as const) {
  assert.throws(() => compile({...props, ...change} as HttpServiceProps), message);
}
// @ts-expect-error Reject a mutable image before the program runs.
const mutable: HttpServiceProps = {...props, image: "example.invalid/site:latest"};
// @ts-expect-error Require a Kubernetes quantity string.
const invalid: HttpServiceProps = {...props, resources: {...props.resources, limits: {memory: 128}}};
console.log("HTTP service authoring and policy tests passed");
