import assert from "node:assert/strict";
import {
  Controller, Deployment, Service, definePolicy, defineResource, evaluatePolicies, matchesSelector, policies, policyProfiles,
  isGitObjectId, isSha256Digest, requireLabels, resourcePolicy, resourcesOf, type ApsidesIR, type KubernetesPolicy,
} from "./index.ts";
import { jsxDEV } from "./jsx-dev-runtime.ts";
import { renderExport } from "./compiler.ts";
import { CronJob } from "./api/batch/v1.ts";
import { HorizontalPodAutoscaler } from "./api/autoscaling/v2.ts";
import { HorizontalPodAutoscaler as CpuAutoscaler } from "./api/autoscaling/v1.ts";
import { PodDisruptionBudget } from "./api/policy/v1.ts";
import { StatefulSet } from "./api/apps/v1.ts";
import { ClusterRole, ClusterRoleBinding } from "./api/rbac.authorization.k8s.io/v1.ts";

assert(isGitObjectId("a".repeat(40)));
assert(isGitObjectId("f".repeat(64)));
assert(isSha256Digest("sha256:" + "a".repeat(64)));
for (const value of ["0".repeat(40), "0".repeat(64), "F".repeat(64), "abc", "", "a".repeat(64) + "\n"]) {
  assert(!isGitObjectId(value));
  assert(!isSha256Digest("sha256:" + value));
}
assert(!isSha256Digest("a".repeat(64)));
assert(!isSha256Digest("sha256:" + "a".repeat(40)));

const context = {provenance: {inputs: [{path: "site.tsx", sha256: "a".repeat(64)}]}};
const domain = {
  id: "site", namespace: "workload", controlNamespace: "apsides-system",
  clusterBinding: "local", policyRef: "platform/site", enforcement: "api-bound",
  budgets: {maxResources: 12, maxInputs: 8, maxReactions: 8, maxObjectBytes: 32_768,
    maxQueueDepth: 16, maxConcurrentRequests: 2},
};
const metadata = {name: "site", namespace: "workload"};
const labels = {app: "site"};
const element = (type: unknown, props: unknown) => jsxDEV(type, props, undefined, false, {
  fileName: "apsides:/source/site.tsx", lineNumber: 9, columnNumber: 3,
});
const compile = (children: unknown, rules: readonly KubernetesPolicy[] = []) =>
  renderExport(element(Controller, {...domain, children, policies: rules}), context) as ApsidesIR;
const good = {
  name: "app", image: "registry.invalid/service@sha256:" + "f".repeat(64),
  readinessProbe: {tcpSocket: {port: 8080}},
  resources: {requests: {cpu: "5m", memory: "16Mi"}, limits: {memory: "64Mi"}},
  securityContext: {allowPrivilegeEscalation: false, capabilities: {drop: ["ALL"], add: ["NET_BIND_SERVICE"]}},
};
const pod = {
  securityContext: {runAsNonRoot: true, seccompProfile: {type: "RuntimeDefault"}},
  containers: [good],
};
const deployment = (spec: unknown = pod, replicas = 2) => element(Deployment, {
  metadata, spec: {replicas, selector: {matchLabels: labels}, template: {metadata: {labels}, spec}},
});
const service = (namespace = "workload") => element(Service, {
  metadata: {...metadata, namespace}, spec: {selector: labels, ports: [{port: 8080}]},
});
const replicas = resourcePolicy("example/replicas", Deployment, ({desired, deny}) => {
  if ((desired.spec?.replicas ?? 1) < 2) deny("spec.replicas", "require redundancy");
});

const rules = [...policyProfiles.production, policies.serviceSelectors, replicas];
const ir = compile([service(), deployment()], rules);
assert.deepEqual(ir, compile([service(), deployment()]), "policies must leave the desired inventory unchanged");
assert.deepEqual(evaluatePolicies(ir, rules), []);
assert.throws(() => compile([service("other"), deployment()], rules), /network\/service-selectors.*spec.selector/);
assert.throws(() => compile(deployment(pod, 1), rules), /site.tsx:9:3 \[example\/replicas\].*spec.replicas/);
assert.throws(() => compile(deployment(), [replicas, replicas]), /duplicate policy/);
assert.throws(() => compile(deployment(), [requireLabels("app")]), /metadata.labels/);
assert.throws(() => compile(deployment(), [definePolicy("acme/async", async () => {})]), /synchronous/);
assert.throws(() => compile(deployment(), [definePolicy("acme/change", ({desired}) => {
  Object.assign(desired.metadata, {name: "mutated"});
})]), TypeError);

const bad = {name: "init", image: "busybox:latest", ports: [{hostPort: 8080, containerPort: 8080}],
  resources: {requests: {cpu: "0", memory: "0Mi"}},
  securityContext: {privileged: true, runAsUser: 0, runAsNonRoot: false,
    capabilities: {add: ["SYS_ADMIN"]}, seccompProfile: {type: "Unconfined"}}};
const invalid = compile(deployment({...pod, hostIPC: true, volumes: [{name: "host", hostPath: {path: "/"}}],
  initContainers: [bad], ephemeralContainers: [bad]}));
const problems = evaluatePolicies(invalid, policyProfiles.production);
for (const path of ["hostIPC", "volumes[0]", "initContainers[0].image", "initContainers[0].ports[0].hostPort",
                    "initContainers[0].securityContext.privileged", "initContainers[0].securityContext.capabilities.add",
                    "initContainers[0].securityContext.capabilities.drop", "initContainers[0].securityContext.seccompProfile",
                    "initContainers[0].securityContext.allowPrivilegeEscalation", "initContainers[0].securityContext.runAsUser",
                    "initContainers[0].securityContext.runAsNonRoot", "initContainers[0].resources.requests.cpu",
                    "initContainers[0].resources.requests.memory", "ephemeralContainers[0].image"]) {
  assert(problems.some(p => p.path === "spec.template.spec." + path), path);
}
assert(!problems.some(p => p.path.includes("ephemeralContainers[0].resources")));
assert(!problems.some(p => p.path.includes("initContainers[0].readinessProbe")));
const withVolume = (image: object) => compile(deployment({...pod, volumes: [
  {name: "scratch", emptyDir: {}}, {name: "models", image},
]}));
assert.deepEqual(evaluatePolicies(withVolume({reference: good.image}), policyProfiles.production), []);
for (const image of [{}, {reference: "registry.invalid/models:latest"}, {reference: "models@sha256:" + "0".repeat(64)}]) {
  for (const profile of [policyProfiles.gitops, policyProfiles.production]) {
    assert.deepEqual(evaluatePolicies(withVolume(image), profile).map(p => [p.policy, p.path]),
      [["supply-chain/images", "spec.template.spec.volumes[1].image.reference"]]);
  }
}
const cron = compile(element(CronJob, {metadata, spec: {
  schedule: "0 * * * *", jobTemplate: {spec: {template: {spec: {containers: [bad]}}}},
}}));
assert(evaluatePolicies(cron, policyProfiles.gitops).some(p =>
  p.path === "spec.jobTemplate.spec.template.spec.containers[0].image"));
assert(!evaluatePolicies(cron, policyProfiles.reliability).some(p => p.policy === "reliability/readiness"));

const descriptor = {plural: "deployments", scope: "Namespaced" as const, schemaSha256: "sha256:" + "3".repeat(64)};
const Other = defineResource<{spec: {region: string}}>({apiVersion: "example.dev/v1", kind: "Deployment", apiResource: descriptor});
const regional = resourcePolicy("acme/region", Other, ({desired, deny}) => {
  if (desired.spec.region !== "eu") deny("spec.region", "expected eu");
});
const other = element(Other, {id: "regional-site", metadata, spec: {region: "na"}});
assert.equal(evaluatePolicies(compile(other), rules).length, 0, "a CRD may have a built-in kind name");
assert.throws(() => compile(other, [regional]), /acme\/region.*spec.region/);
const related = compile([deployment(pod), other]);
const apps = resourcesOf(related.resources, Deployment);
assert(Object.isFrozen(apps));
assert.equal(apps.length, 1);
assert.equal(apps[0]?.apiVersion, "apps/v1");
assert.deepEqual(resourcesOf(related.resources, Other).map(obj => obj.spec.region), ["na"]);
assert.deepEqual(resourcesOf(related.resources, Service), []);
assert.throws(() => resourcesOf(related.resources, (_: { metadata: object }) => null), /Kubernetes resource component/);
assert.throws(() => compile([deployment(pod), other], [resourcePolicy("acme/local", Deployment, ({desired, resources, deny}) => {
  const instances = resourcesOf(resources, Other).filter(obj => obj.metadata.namespace === desired.metadata.namespace);
  if (instances.some(obj => obj.spec.region !== "eu")) deny("metadata.namespace", "expected only regional instances");
})]), /acme\/local.*metadata.namespace/);
const roles = compile([
  element(ClusterRole, {metadata: {name: "role"}, rules: [{verbs: ["*"], apiGroups: ["*"], resources: ["*"]}]}),
  element(ClusterRoleBinding, {metadata: {name: "access"}, roleRef: {kind: "ClusterRole", name: "cluster-admin",
    apiGroup: "rbac.authorization.k8s.io"}, subjects: [{kind: "Group", name: "system:authenticated"}]}),
]);
assert.equal(evaluatePolicies(roles, policyProfiles.security).length, 5);
const delegated = compile(element(ClusterRole, {metadata: {name: "operator"}, rules: [
  {apiGroups: [""], resources: ["configmaps", "services"], verbs: ["watch", "patch"]},
  {apiGroups: [""], resources: ["configmaps", "secrets"], verbs: ["list"]},
  {apiGroups: [""], resources: ["configmaps"], resourceNames: ["release"], verbs: ["create", "patch"]},
  {apiGroups: ["example.org"], resources: ["secrets"], verbs: ["get"]},
  {apiGroups: [""], resources: ["secrets"], resourceNames: [], verbs: ["deletecollection"]},
]}));
assert.deepEqual(evaluatePolicies(delegated, policyProfiles.security).map(f => f.path), [
  "rules[0].resources[0]", "rules[1].resources[1]", "rules[4].resources[0]",
]);
const unsafePod = compile(deployment({
  ...pod, hostNetwork: true,
  securityContext: {...pod.securityContext, sysctls: [{name: "net/ipv4/tcp_syncookies"}, {name: "kernel.msgmax"}]},
  containers: [{...good, startupProbe: {httpGet: {host: "node", port: 8000}},
    lifecycle: {preStop: {tcpSocket: {host: "node", port: 8080}}},
    securityContext: {...good.securityContext, appArmorProfile: {type: "Unconfined"},
      seLinuxOptions: {type: "unconfined_t", user: "root", role: "admin"}}}],
}));
const unsafe = evaluatePolicies(unsafePod, policyProfiles.security).map(p => p.path);
for (const field of ["hostNetwork", "sysctls[1].name", "startupProbe.httpGet.host",
  "lifecycle.preStop.tcpSocket.host", "securityContext.appArmorProfile", "seLinuxOptions.type",
  "seLinuxOptions.user", "seLinuxOptions.role"]) {
  assert(unsafe.some(path => path.endsWith(field)), field);
}
assert.equal(unsafe.length, 8);
const budget = (cpu: string) => evaluatePolicies(compile(deployment({...pod, containers: [{
  ...good, resources: {...good.resources, requests: {...good.resources.requests, cpu}},
}]})), [policies.resources]);
for (const value of ["1", ".5", "100m", "5E-3", "1000u", "1000000n"]) assert.equal(budget(value).length, 0);
for (const value of ["0", "0m", "-1", "1bad", "2e2m", "0e2", "1e999", "1KiB", "0.5m", "1.0001",
  "1e-9999999", "9223372036854775808"]) assert.equal(budget(value).length, 1, value);

function sizing(memory: string, limit: string, cpu = "25m", cpuLimit?: string) {
  const resources = {requests: {memory, cpu}, limits: {memory: limit, ...(cpuLimit === undefined ? {} : {cpu: cpuLimit})}};
  const ir = compile(deployment({...pod, containers: [{...good, resources}]}));
  return evaluatePolicies(ir, [policies.resources]).map(f => f.path.split(".resources.")[1]);
}
assert.deepEqual(sizing("512Mi", ".5Gi", "25m", "0.025"), []);
assert.deepEqual(sizing("1.5G", "15e8", "1000m", "1"), []);
assert.deepEqual(sizing("1G", "1Gi"), []);
assert.deepEqual(sizing("1Gi", "1G", "1", "999m"), ["limits.cpu", "limits.memory"]);
assert.deepEqual(sizing("8Pi", "9007199254740992"), []);
assert.deepEqual(sizing("9007199254740993", "8Pi"), ["limits.memory"]);
assert.deepEqual(sizing("400m", "512Mi"), ["requests.memory"]);
assert.deepEqual(sizing("400Mi", "512Mi", "1", "0"), ["limits.cpu"]);
assert.deepEqual(sizing("400Mi", "512Mi", "3m", "3.1m"), ["limits.cpu"]);
assert.deepEqual(sizing("1", "1e999999999"), ["limits.memory"]);
assert.deepEqual(sizing("1", "1".repeat(10_000)), ["limits.memory"]);

function sources(apiVersion: string, kind: string, plural: string, spec: object) {
  const Source = defineResource<{spec: object}>({apiVersion, kind, apiResource: {...descriptor, plural}});
  return evaluatePolicies(compile(element(Source, {metadata, spec})), policyProfiles.gitops).map(p => p.path);
}
const flux = "source.toolkit.fluxcd.io/v1";
assert.deepEqual(sources(flux, "GitRepository", "gitrepositories", {ref: {commit: "0".repeat(40)}}), ["spec.ref.commit"]);
assert.deepEqual(sources(flux, "GitRepository", "gitrepositories", {ref: {commit: "e".repeat(40)}}), []);
assert.deepEqual(sources(flux, "OCIRepository", "ocirepositories", {ref: {tag: "latest"}}), ["spec.ref.digest"]);
assert.deepEqual(sources(flux, "HelmChart", "helmcharts", {sourceRef: {kind: "HelmRepository"}, version: "1.*"}), ["spec.version"]);
assert.deepEqual(sources("helm.toolkit.fluxcd.io/v2", "HelmRelease", "helmreleases",
  {chart: {spec: {version: "2.3.4-rc.1+build.2"}}}), []);
const argo = "argoproj.io/v1alpha1";
assert.deepEqual(sources(argo, "Application", "applications", {source: {targetRevision: "HEAD"}}), ["spec.source.targetRevision"]);
assert.deepEqual(sources(argo, "Application", "applications", {sources: [
  {targetRevision: "main"}, {chart: "site", targetRevision: "1.2.3"},
  {repoURL: "oci://registry.invalid/app", targetRevision: "sha256:" + "9".repeat(64)},
  {chart: "values", targetRevision: "1.x"}, {targetRevision: "e".repeat(40)},
]}), ["spec.sources[0].targetRevision", "spec.sources[3].targetRevision"]);
const checkService = (port: object, backend: unknown, headless = false) => compile([
  element(Service, {metadata, spec: {selector: labels, ports: [port], ...(headless ? {clusterIP: "None"} : {})}}),
  deployment(backend),
], [policies.serviceSelectors, policies.servicePorts]);
const declared = {...good, ports: [{name: "http", containerPort: 8080}]};
const web = {...pod, containers: [declared]};
checkService({port: 80, targetPort: "http"}, web);
checkService({port: 80, targetPort: 8080, protocol: "TCP"}, web);
checkService({port: 8080}, web, true);
checkService({port: 8080, targetPort: "http"}, web, true);
assert.throws(() => checkService({port: 80, targetPort: "http"}, web, true), /network\/service-ports.*ports\[0\].port.*headless/);
assert.throws(() => checkService({port: 80, targetPort: "https"}, web), /ports\[0\].targetPort/);
assert.throws(() => checkService({port: 8080, protocol: "UDP"}, web), /ports\[0\].port/);
assert.throws(() => checkService({port: 80, targetPort: 8080}, pod), /every selected Pod/);
const proxy = {...declared, name: "proxy"};
checkService({port: 80, targetPort: "http"}, {...pod, initContainers: [{...proxy, restartPolicy: "Always"}]});
assert.throws(() => checkService({port: 80, targetPort: "http"}, {...pod, initContainers: [proxy]}), /every selected Pod/);
const secondDeployment = element(Deployment, {
  metadata: {...metadata, name: "next"}, spec: {selector: {matchLabels: labels}, template: {metadata: {labels}, spec: pod}},
});
assert.throws(() => compile([service(), deployment(web), secondDeployment], [policies.servicePorts]), /every selected Pod/);
// A selector without local backends is reviewed by serviceSelectors.
compile([service("other"), deployment(pod)], [policies.servicePorts]);
assert(!matchesSelector(undefined, labels));
assert(!matchesSelector(null));
assert(matchesSelector({}));
assert(!matchesSelector({matchLabels: {constructor: "x"}}, {}));
const strictSelector = {matchLabels: labels, matchExpressions: [
  {key: "app", operator: "In", values: ["web", "site"]},
  {key: "app", operator: "Exists"},
  {key: "team", operator: "DoesNotExist"},
  {key: "color", operator: "NotIn", values: ["red"]},
]};
assert(matchesSelector(strictSelector, labels));
assert(!matchesSelector(strictSelector, {...labels, team: ""}));
assert(!matchesSelector(strictSelector, {...labels, color: "red"}));
assert(!matchesSelector(strictSelector, {app: "web"}));
for (const expression of [
  {operator: "Contains"}, {operator: "In", values: []}, {operator: "NotIn"},
  {operator: "Exists", values: ["a"]}, {operator: "DoesNotExist", values: ["b"]},
]) assert.throws(() => matchesSelector({matchExpressions: [{key: "app", ...expression}]}, labels), /selector/);

const pdb = (spec: object = {minAvailable: 1}, name = "site", namespace = "workload") =>
  element(PodDisruptionBudget, {metadata: {name, namespace}, spec: {selector: strictSelector, ...spec}});
const available = (...children: unknown[]) => compile(children, policyProfiles.application);
const stateful = element(StatefulSet, {metadata: {...metadata, name: "db"},
  spec: {replicas: 3, serviceName: "db", selector: {matchLabels: labels}, template: {metadata: {labels}, spec: pod}}});
available(pdb(), deployment());
available(stateful, pdb({maxUnavailable: 1}));
for (const field of ["minAvailable", "maxUnavailable"]) {
  for (const value of [1, 2, "1%", "50%", "66%"]) available(pdb({[field]: value}), stateful);
  for (const value of [0, 3, -1, "1", "0%", "67%", "100%", "101%"]) {
    assert.throws(() => available(pdb({[field]: value}), stateful), /healthy replica/);
  }
}
assert.throws(() => available(pdb({}), deployment()), /exactly one/);
assert.throws(() => available(pdb({minAvailable: 1, maxUnavailable: 1}), deployment()), /exactly one/);
assert.throws(() => available(pdb({minAvailable: 1, selector: {}}), deployment()), /nonempty selector/);
assert.throws(() => available(pdb({minAvailable: 1}, "site", "other"), deployment()), /no declared workload/);
assert.throws(() => available(pdb(), stateful, deployment()), /one scalable workload/);
assert.throws(() => available(pdb(), deployment(), pdb({minAvailable: 1}, "other")), /multiple disruption/);
assert.throws(() => available(pdb(), deployment(pod, 1)), /healthy replica/);
// Budgets and Services with external backends remain valid in a partial inventory.
compile([pdb(), service()], policyProfiles.production);

const hpa = (overrides: object = {}, component: unknown = HorizontalPodAutoscaler, name = "site") =>
  element(component, {metadata: {...metadata, name}, spec: {minReplicas: 2, maxReplicas: 8,
    scaleTargetRef: {apiVersion: "apps/v1", kind: "Deployment", name: "site"}, ...overrides}});
const autoscaled = element(Deployment, {metadata, spec: {
  selector: {matchLabels: labels}, template: {metadata: {labels}, spec: pod},
}});
available(pdb(), hpa(), autoscaled);
available(autoscaled, hpa({}, CpuAutoscaler), pdb());
assert.throws(() => available(hpa(), deployment()), /omit spec.replicas/);
assert.throws(() => available(hpa(), deployment(pod, 0)), /omit spec.replicas/);
assert.throws(() => available(hpa(), stateful), /scaleTargetRef/);
assert.throws(() => available(autoscaled, hpa(), hpa({}, CpuAutoscaler, "second")), /only one autoscaler/);
assert.throws(() => available(hpa({minReplicas: 9}), autoscaled), /ordered replica range/);
assert.throws(() => available(hpa({minReplicas: 1}), pdb(), autoscaled), /minimum replica count/);
assert.throws(() => available(hpa(), pdb({maxUnavailable: "51%"}), autoscaled), /minimum replica count/);
console.log("Policy checks passed for typed inventories, Pod templates, RBAC, service routing, autoscaling and disruption budgets.");
