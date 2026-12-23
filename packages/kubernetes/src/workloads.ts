/** Select built-in Pod templates and check who controls their replica counts. */
import type { LabelSelector } from "./api/meta/v1.ts";
import type { PolicyContext, PolicyResource } from "./policies.ts";

export type Fields = Record<string, unknown>;
const record = (value: unknown): value is Fields =>
  value !== null && typeof value === "object" && !Array.isArray(value);
export const fields = (value: unknown): Fields => record(value) ? value : {};
export const list = (value: unknown): unknown[] => Array.isArray(value) ? value : [];

export interface Pod {
  spec: Fields;
  metadata: Fields;
  path: string;
}

/** Match exact built-in GVKs. A CRD can independently be named Deployment. */
export function podOf({apiVersion, kind, desired}: PolicyResource): Pod | undefined {
  const spec = fields(desired.spec);
  let template: Fields;
  let path: string;
  switch (`${apiVersion}/${kind}`) {
    case "v1/Pod": return {spec, metadata: fields(desired.metadata), path: "spec"};
    case "v1/PodTemplate": template = fields(desired.template); path = "template.spec"; break;
    case "batch/v1/CronJob":
      template = fields(fields(fields(spec.jobTemplate).spec).template);
      path = "spec.jobTemplate.spec.template.spec";
      break;
    case "v1/ReplicationController":
    case "apps/v1/Deployment":
    case "apps/v1/DaemonSet":
    case "apps/v1/StatefulSet":
    case "apps/v1/ReplicaSet":
    case "batch/v1/Job":
      template = fields(spec.template); path = "spec.template.spec"; break;
    default: return undefined;
  }
  return {spec: fields(template.spec), metadata: fields(template.metadata), path};
}

export function containers(pod: Pod, visit: (container: Fields, path: string, group: string) => void) {
  for (const group of ["containers", "initContainers", "ephemeralContainers"]) {
    list(pod.spec[group]).forEach((item, index) => visit(fields(item), `${pod.path}.${group}[${index}]`, group));
  }
}

function validSelector(value: unknown): value is LabelSelector {
  if (!record(value) || Object.keys(value).some(k => k !== "matchLabels" && k !== "matchExpressions")) return false;
  const {matchLabels = {}, matchExpressions = []} = value;
  return record(matchLabels) && Object.entries(matchLabels).every(([k, v]) => k && typeof v === "string")
    && Array.isArray(matchExpressions) && matchExpressions.every(expr => {
      if (!record(expr) || typeof expr.key !== "string" || !expr.key.length) return false;
      const {operator, values = []} = expr;
      if (!Array.isArray(values) || !values.every(v => typeof v === "string")) return false;
      switch (operator) {
        case "In": case "NotIn": return values.length > 0;
        case "Exists": case "DoesNotExist": return values.length === 0;
        default: return false;
      }
    });
}

function selects(selector: LabelSelector, labels: Fields) {
  if (!Object.entries(selector.matchLabels ?? {}).every(([key, value]) =>
    Object.hasOwn(labels, key) && labels[key] === value)) return false;
  return (selector.matchExpressions ?? []).every(({key, operator, values = []}) => {
    const present = Object.hasOwn(labels, key);
    const matches = present && values.some(v => v === labels[key]);
    switch (operator) {
      case "In": return matches;
      case "NotIn": return !matches;
      case "Exists": return present;
      case "DoesNotExist": return !present;
      default: return false;
    }
  });
}

/**
 * Match a Kubernetes LabelSelector against an object's labels. An absent
 * selector matches nothing. An empty object matches everything. Pass the
 * API's default explicitly where it differs. Malformed expressions throw.
 */
export function matchesSelector(
  selector: LabelSelector | undefined | null, labels: Readonly<Record<string, string>> = {},
): boolean {
  if (selector == null) return false;
  if (!validSelector(selector)) throw new Error("invalid Kubernetes label selector");
  return selects(selector, labels);
}

function scaler(resource: PolicyResource) {
  return resource.kind === "HorizontalPodAutoscaler"
    && (resource.apiVersion === "autoscaling/v1" || resource.apiVersion === "autoscaling/v2");
}

const scalable = new Set(["apps/v1/Deployment", "apps/v1/StatefulSet", "apps/v1/ReplicaSet", "v1/ReplicationController"]);
function targets(hpa: PolicyResource, workload: PolicyResource) {
  if (!scaler(hpa) || hpa.namespace !== workload.namespace) return false;
  const ref = fields(fields(hpa.desired.spec).scaleTargetRef);
  return ref.apiVersion === workload.apiVersion && ref.kind === workload.kind && ref.name === workload.name;
}

const count = (value: unknown): value is number =>
  typeof value === "number" && Number.isInteger(value) && value >= 0 && value <= 2_147_483_647;

/** Require one replica writer for each built-in HPA in a complete application. */
export function checkReplicaOwnership({resource, resources, deny}: PolicyContext) {
  if (!scaler(resource)) {
    if (scalable.has(`${resource.apiVersion}/${resource.kind}`) &&
        Object.hasOwn(fields(resource.desired.spec), "replicas") && resources.some(hpa => targets(hpa, resource))) {
      deny("spec.replicas", "omit spec.replicas from the autoscaled workload");
    }
    return;
  }
  const target = resources.find(item => targets(resource, item));
  if (!target || !scalable.has(`${target.apiVersion}/${target.kind}`)) {
    deny("spec.scaleTargetRef", "select a built-in scalable workload in this namespace and application");
    return;
  }
  if (resources.some(item => item !== resource && targets(item, target))) {
    deny("spec.scaleTargetRef", "assign only one autoscaler to this target");
  }
  const {minReplicas = 1, maxReplicas} = fields(resource.desired.spec);
  if (!count(minReplicas) || !count(maxReplicas) || maxReplicas < 1 || minReplicas > maxReplicas) {
    deny("spec.maxReplicas", "declare an ordered replica range with a positive upper bound");
  }
}

function budget(resource: PolicyResource) {
  return resource.apiVersion === "policy/v1" && resource.kind === "PodDisruptionBudget";
}

// Kubernetes rounds percentages up for both minAvailable and maxUnavailable.
function quantity(value: unknown, replicas: number) {
  if (count(value)) return value;
  if (typeof value === "string" && /^(?:100|[1-9]?[0-9])%$/.test(value)) {
    return Math.ceil(replicas * Number(value.slice(0, -1)) / 100);
  }
  return undefined;
}

/** One budget per target. Check healthy voluntary evictions at the smallest declared scale. */
export function checkDisruptionBudget({resource, resources, deny}: PolicyContext) {
  if (!budget(resource)) return;
  const spec = fields(resource.desired.spec);
  const selector = spec.selector;
  if (!validSelector(selector) || !(selector.matchExpressions?.length || Object.keys(selector.matchLabels ?? {}).length)) {
    deny("spec.selector", "supply a nonempty selector for one replicated workload");
    return;
  }
  let workload: PolicyResource | undefined;
  let labels: Fields = {};
  for (const item of resources) {
    if (item.namespace !== resource.namespace || item.kind === "PodTemplate") continue;
    const pod = podOf(item);
    if (!pod || !selects(selector, fields(pod.metadata.labels))) continue;
    if (workload || !scalable.has(`${item.apiVersion}/${item.kind}`)) {
      deny("spec.selector", "select only one scalable workload in this namespace");
      return;
    }
    workload = item;
    labels = fields(pod.metadata.labels);
  }
  if (!workload) {
    deny("spec.selector", "no declared workload in this namespace matches the budget");
    return;
  }
  for (const other of resources) {
    if (other === resource || other.namespace !== resource.namespace || !budget(other)) continue;
    const peer = fields(other.desired.spec).selector;
    if (validSelector(peer) && selects(peer, labels)) {
      deny("spec.selector", "multiple disruption budgets select the same Pod template");
      return;
    }
  }

  const target = workload;
  const hpa = resources.find(item => targets(item, target));
  const replicas = (hpa ? fields(hpa.desired.spec).minReplicas : fields(target.desired.spec).replicas) ?? 1;
  if ((spec.minAvailable === undefined) === (spec.maxUnavailable === undefined)) {
    deny("spec", "set exactly one of minAvailable and maxUnavailable");
    return;
  }
  const field = spec.minAvailable === undefined ? "maxUnavailable" : "minAvailable";
  const amount = count(replicas) ? quantity(spec[field], replicas) : undefined;
  if (!count(replicas) || amount === undefined || amount < 1 || amount >= replicas) {
    deny(`spec.${field}`, "keep a healthy replica and allow a voluntary eviction at the minimum replica count");
  }
}
