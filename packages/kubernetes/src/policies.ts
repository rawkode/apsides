/** Synchronous checks over the complete, immutable, desired resource set. */
import type { ApsidesIR, SourceLocation } from "./model.ts";

export type PolicyResource = ApsidesIR["resources"][number];

export interface PolicyContext<Desired = PolicyResource["desired"]> {
  /** The current Kubernetes object, without controller lifecycle props. */
  readonly desired: Desired;
  readonly resource: PolicyResource;
  /** All declarations, including objects declared later in the tree. */
  readonly resources: ApsidesIR["resources"];
  readonly domain: ApsidesIR["domain"];
  /** Reject this object at a Kubernetes field path. Keep messages free of values. */
  deny(path: string, message: string): void;
}

export interface KubernetesPolicy {
  readonly id: string;
  readonly evaluate: (context: PolicyContext) => void;
}

export interface PolicyFinding {
  readonly policy: string;
  readonly resource: string;
  readonly source: SourceLocation;
  readonly path: string;
  readonly message: string;
}

/** Define a reusable resource or inventory rule. Policies must be synchronous. */
export function definePolicy(id: string, evaluate: KubernetesPolicy["evaluate"]): KubernetesPolicy {
  if (typeof id !== "string" || !/^[a-z][a-z0-9./-]{0,95}$/.test(id) || typeof evaluate !== "function") {
    throw new Error("a policy requires a stable lowercase id and a synchronous evaluator");
  }
  return Object.freeze({id, evaluate});
}

/** Evaluate against a synthesized plan. Stop at a bounded number of findings. */
export function evaluatePolicies(ir: ApsidesIR, policies: readonly KubernetesPolicy[]): PolicyFinding[] {
  if (!Array.isArray(policies) || policies.length > 64) throw new Error("expected an array of at most 64 policies");
  const ids = new Set<string>();
  const rules = policies.map((policy: KubernetesPolicy) => {
    const rule = definePolicy(policy.id, policy.evaluate);
    if (ids.has(rule.id)) throw new Error(`duplicate policy id: ${rule.id}`);
    ids.add(rule.id);
    return rule;
  });
  const findings: PolicyFinding[] = [];
  for (const resource of ir.resources) {
    for (const rule of rules) {
      const result = rule.evaluate(Object.freeze({
        desired: resource.desired, resource, resources: ir.resources, domain: ir.domain,
        deny(path: string, message: string) {
          if (typeof path !== "string" || !path || path.length > 256 || typeof message !== "string" ||
              !message || message.length > 512 || /[\u0000-\u001f]/.test(path + message)) {
            throw new Error(`${rule.id} requires a short field path and message`);
          }
          if (findings.length < 128) findings.push({policy: rule.id, resource: resource.id, source: resource.source, path, message});
        },
      }));
      if (result !== undefined) throw new Error(`${rule.id} must be synchronous and report violations with deny()`);
      if (findings.length === 128) return findings;
    }
  }
  return findings;
}

export function enforcePolicies(ir: ApsidesIR, policies: readonly KubernetesPolicy[]) {
  const findings = evaluatePolicies(ir, policies);
  if (findings.length) {
    throw new Error(findings.slice(0, 20).map(({source, policy, resource, path, message}) =>
      `${source.file}:${source.line}:${source.column} [${policy}] ${resource} ${path}: ${message}`).join("\n"));
  }
}

/** Apply an organizational labeling convention to every managed object. */
export function requireLabels(...keys: string[]): KubernetesPolicy {
  if (!keys.length || keys.some(key => !key || key.length > 253)) throw new Error("supply required label keys");
  return definePolicy("metadata/required-labels", ({desired, deny}) => {
    for (const key of keys) {
      const labels = desired.metadata.labels;
      if (!labels || !Object.hasOwn(labels, key) || !labels[key]?.trim()) {
        deny("metadata.labels", `add a non-empty ${key} label`);
      }
    }
  });
}

type Fields = Record<string, unknown>;
const fields = (value: unknown): Fields =>
  value !== null && typeof value === "object" && !Array.isArray(value) ? value as Fields : {};
const list = (value: unknown): unknown[] => Array.isArray(value) ? value : [];

interface Pod {
  spec: Fields;
  metadata: Fields;
  path: string;
}

/** Match exact built-in GVKs. A CRD can independently be named Deployment. */
function podOf({apiVersion, kind, desired}: PolicyResource): Pod | undefined {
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

function containers(pod: Pod, visit: (container: Fields, path: string, group: string) => void) {
  for (const group of ["containers", "initContainers", "ephemeralContainers"]) {
    list(pod.spec[group]).forEach((item, index) => visit(fields(item), `${pod.path}.${group}[${index}]`, group));
  }
}

const volumeSources = new Set(["configMap", "csi", "downwardAPI", "emptyDir", "ephemeral", "persistentVolumeClaim", "projected", "secret"]);
const allowedProfiles = new Set(["RuntimeDefault", "Localhost"]);
const seLinuxTypes = new Set(["container_t", "container_init_t", "container_kvm_t", "container_engine_t"]);
// Kubernetes 1.34 Pod Security Standards, Baseline sysctls.
const safeSysctls = new Set([
  "kernel.shm_rmid_forced", "net.ipv4.ip_local_port_range", "net.ipv4.ip_unprivileged_port_start",
  "net.ipv4.tcp_syncookies", "net.ipv4.ping_group_range", "net.ipv4.ip_local_reserved_ports",
  "net.ipv4.tcp_keepalive_time", "net.ipv4.tcp_fin_timeout", "net.ipv4.tcp_keepalive_intvl",
  "net.ipv4.tcp_keepalive_probes",
]);

/** Portable hardening checks modelled on Kubernetes Pod Security Standards. */
const podSecurity = definePolicy("security/pods", ({resource, deny}) => {
  const pod = podOf(resource);
  if (!pod) return;
  const {path, spec} = pod;
  const linux = fields(spec.os).name !== "windows";
  const defaults = fields(spec.securityContext);
  for (const key of ["hostNetwork", "hostPID", "hostIPC"]) {
    if (spec[key] === true) deny(`${path}.${key}`, "do not share host namespaces");
  }
  list(defaults.sysctls).forEach((item, index) => {
    const name = fields(item).name;
    if (typeof name !== "string" || !safeSysctls.has(name.replaceAll("/", "."))) {
      deny(`${path}.securityContext.sysctls[${index}].name`, "use only safe Kubernetes sysctls");
    }
  });
  for (const [key, value] of Object.entries(fields(pod.metadata.annotations))) {
    if (key.startsWith("container.apparmor.security.beta.kubernetes.io/") && value !== "runtime/default" &&
        !(typeof value === "string" && /^localhost\/.+/.test(value))) {
      deny(path.replace(/spec$/, "metadata.annotations"), "use a restricted AppArmor profile");
    }
  }
  list(spec.volumes).forEach((volume, index) => {
    const sources = Object.keys(fields(volume)).filter(k => k !== "name" && fields(volume)[k] != null);
    if (sources.length !== 1 || !volumeSources.has(sources[0]!)) {
      deny(`${path}.volumes[${index}]`, "use a restricted volume source such as projected or persistentVolumeClaim");
    }
  });
  function checkContext(ctx: Fields, location: string) {
    if (fields(ctx.windowsOptions).hostProcess === true) deny(location + ".windowsOptions.hostProcess", "disable HostProcess");
    const seLinux = fields(ctx.seLinuxOptions);
    if (seLinux.type && !seLinuxTypes.has(String(seLinux.type))) {
      deny(location + ".seLinuxOptions.type", "use a container SELinux type");
    }
    for (const key of ["user", "role"]) {
      if (seLinux[key]) deny(location + ".seLinuxOptions." + key, "leave the SELinux user and role unset");
    }
    if (ctx.runAsUser === 0) deny(location + ".runAsUser", "do not set UID 0");
    if (ctx.runAsNonRoot === false) deny(location + ".runAsNonRoot", "do not opt out of non-root execution");
    for (const key of ["seccompProfile", "appArmorProfile"]) {
      if (ctx[key] && !allowedProfiles.has(String(fields(ctx[key]).type))) {
        deny(location + "." + key, "use RuntimeDefault or Localhost");
      }
    }
  }
  checkContext(defaults, path + ".securityContext");
  if (!list(spec.containers).length) deny(path + ".containers", "declare at least one container");
  containers(pod, (container, field) => {
    const ctx = fields(container.securityContext);
    const base = field + ".securityContext";
    checkContext(ctx, base);
    if (ctx.privileged === true) deny(base + ".privileged", "disable privileged execution");
    if (ctx.procMount != null && ctx.procMount !== "Default") deny(base + ".procMount", "use the default proc mount");
    list(container.ports).forEach((port, index) => {
      const hostPort = fields(port).hostPort;
      if (hostPort !== undefined && hostPort !== 0) deny(`${field}.ports[${index}].hostPort`, "use a Service instead of a host port");
    });
    const checkHost = (action: Fields, location: string) => {
      for (const key of ["httpGet", "tcpSocket"]) {
        const host = fields(action[key]).host;
        if (host != null && host !== "") deny(`${location}.${key}.host`, "leave the host unset to target the Pod");
      }
    };
    for (const probe of ["readinessProbe", "livenessProbe", "startupProbe"]) {
      checkHost(fields(container[probe]), `${field}.${probe}`);
    }
    for (const hook of ["postStart", "preStop"]) {
      checkHost(fields(fields(container.lifecycle)[hook]), `${field}.lifecycle.${hook}`);
    }
    if (!linux) return;
    if ((ctx.runAsNonRoot ?? defaults.runAsNonRoot) !== true && ctx.runAsNonRoot !== false && defaults.runAsNonRoot !== false) {
      deny(base + ".runAsNonRoot", "set runAsNonRoot on the Pod or container");
    }
    if (!(ctx.seccompProfile ?? defaults.seccompProfile)) deny(base + ".seccompProfile", "set a Pod or container seccomp profile");
    if (ctx.allowPrivilegeEscalation !== false) deny(base + ".allowPrivilegeEscalation", "set to false");
    const caps = fields(ctx.capabilities);
    if (!list(caps.drop).includes("ALL")) deny(base + ".capabilities.drop", "drop ALL capabilities");
    if (list(caps.add).some(cap => cap !== "NET_BIND_SERVICE")) deny(base + ".capabilities.add", "only NET_BIND_SERVICE may be added");
  });
});

/** Check the canonical SHA-256 digest format and reject the all-zero placeholder. */
export function isSha256Digest(value: unknown): value is `sha256:${string}` {
  return typeof value === "string" && /^sha256:[a-f0-9]{64}$/.test(value) && !value.endsWith("0".repeat(64));
}
export type PinnedImage = `${string}@sha256:${string}`;

/** Narrow a configuration value to an image reference with a nonzero digest. */
export function isPinnedImage(value: unknown): value is PinnedImage {
  const parts = typeof value === "string" ? value.split("@") : [];
  const name = parts[0];
  return parts.length === 2 && !!name && !/\s|\/\/|^\/|\/$/.test(name) && isSha256Digest(parts[1]);
}

/** Validate a string from a locked values file before using it in a component. */
export function pinnedImage(value: string): PinnedImage {
  if (!isPinnedImage(value)) throw new Error("expected an image with a non-placeholder sha256 digest");
  return value;
}
const pinnedImages = definePolicy("supply-chain/images", ({resource, deny}) => {
  const pod = podOf(resource);
  if (pod) containers(pod, (c, path) => {
    if (!isPinnedImage(c.image)) deny(path + ".image", "pin a non-placeholder sha256 image digest");
  });
});

// Compare the declared quantities before admission defaults them. Keep
// decimal and binary SI units distinct. Kubernetes rounds positive amounts
// up to nanounits. Floating point loses single bytes above 2^53.
const decimalPowers = new Map<string, number>([
  ["n", -9], ["u", -6], ["m", -3], ["", 0], ["k", 3],
  ["M", 6], ["G", 9], ["T", 12], ["P", 15], ["E", 18],
]);
const binaryUnits = ["Ki", "Mi", "Gi", "Ti", "Pi", "Ei"];
const nano = 1_000_000_000n;
const maxQuantity = ((1n << 63n) - 1n) * nano;

function quantity(value: unknown): bigint | undefined {
  if (typeof value !== "string" && typeof value !== "number") return;
  const text = String(value);
  // Bound the integer conversion and exponentiation on manifest input.
  if (text.length > 128) return;
  const match = /^\+?(\d+(?:\.\d*)?|\.\d+)([eE][+-]?\d+|[numkMGTPE]|[KMGTPE]i)?$/.exec(text);
  if (!match) return;
  const [whole = "", fraction = ""] = match[1]!.split(".");
  const unit = match[2] ?? "";
  const shift = binaryUnits.indexOf(unit) + 1;
  const exponent = shift ? 0 : decimalPowers.get(unit) ?? Number(unit.slice(1));
  const digits = BigInt(whole + fraction) << BigInt(10 * shift);
  if (!digits) return;
  const power = 9 + exponent - fraction.length;
  if (power > 27) return; // At least 10^19 base units, beyond signed 64-bit.
  if (power < 0 && -power >= digits.toString().length) return 1n;
  const amount = power < 0 ? (digits - 1n) / (10n ** BigInt(-power)) + 1n : digits * (10n ** BigInt(power));
  if (amount <= maxQuantity) return amount;
}

export const validMemoryQuantity = (value: unknown) => (quantity(value) ?? 0n) >= nano;

export function checkResources(input: unknown, deny: (path: string, message: string) => void) {
  const budget = fields(input);
  for (const key of ["cpu", "memory"]) {
    const read = (section: "requests" | "limits") => {
      const value = fields(budget[section])[key];
      if (key === "cpu" && section === "limits" && value === undefined) return;
      const amount = quantity(value);
      const path = `${section}.${key}`;
      if (amount === undefined) deny(path, "set a positive Kubernetes quantity");
      else if (key === "cpu" && amount % 1_000_000n !== 0n) deny(path, "specify CPU in whole millicores");
      else if (key === "memory" && amount < nano) deny(path, "set at least one byte of memory. Use Mi for mebibytes");
      else return amount;
    };
    const request = read("requests");
    const limit = read("limits");
    if (request !== undefined && limit !== undefined && limit < request) {
      deny(`limits.${key}`, `set the ${key} limit at least as high as the request`);
    }
  }
}

const resources = definePolicy("reliability/resources", ({resource, deny}) => {
  const pod = podOf(resource);
  if (pod) containers(pod, (c, path, group) => {
    if (group === "ephemeralContainers") return; // Kubernetes forbids resource settings here.
    checkResources(c.resources, (key, message) => deny(`${path}.resources.${key}`, message));
  });
});


const readiness = definePolicy("reliability/readiness", ({resource, deny}) => {
  const pod = podOf(resource);
  if (!pod || resource.apiVersion === "batch/v1") return;
  containers(pod, (c, path, group) => {
    if (group === "containers" && !c.readinessProbe) deny(path + ".readinessProbe", "declare how this container becomes ready for traffic");
  });
});

function selectedPods({resource, resources, desired}: PolicyContext) {
  if (resource.apiVersion !== "v1" || resource.kind !== "Service") return;
  const spec = fields(desired.spec);
  const selector = Object.entries(fields(spec.selector));
  if (spec.type === "ExternalName" || !selector.length) return;
  const pods: Pod[] = [];
  for (const other of resources) {
    if (resource.namespace !== other.namespace || other.kind === "PodTemplate") continue;
    const pod = podOf(other);
    if (!pod) continue;
    const labels = fields(pod.metadata.labels);
    if (selector.every(([key, value]) => Object.hasOwn(labels, key) && labels[key] === value)) pods.push(pod);
  }
  return pods;
}

/** Use for a complete inventory. A Service may have external backends. */
const serviceSelectors = definePolicy("network/service-selectors", context => {
  if (selectedPods(context)?.length === 0) {
    context.deny("spec.selector", "no Pod or workload template in this namespace matches the Service selector");
  }
});

/** Require explicit ports on all selected backends, even for numeric targets.
 * Kubernetes resolves named ports on regular containers and native sidecars. */
const servicePorts = definePolicy("network/service-ports", context => {
  const pods = selectedPods(context);
  if (!pods?.length) return;
  const spec = fields(context.desired.spec);
  const headless = spec.clusterIP === "None";
  const backends = pods.map(pod => {
    const ports: Fields[] = [];
    containers(pod, (container, _, group) => {
      if (group === "containers" || (group === "initContainers" && container.restartPolicy === "Always")) {
        ports.push(...list(container.ports).map(fields));
      }
    });
    return ports;
  });
  list(spec.ports).forEach((item, index) => {
    const service = fields(item);
    const target = service.targetPort ?? service.port;
    for (const ports of backends) {
      const port = ports.find(p => (p.protocol ?? "TCP") === (service.protocol ?? "TCP") &&
        (typeof target === "string" ? p.name : p.containerPort) === target);
      if (!port) {
        const field = service.targetPort === undefined ? "port" : "targetPort";
        context.deny(`spec.ports[${index}].${field}`, "declare the target port and protocol on every selected Pod template");
        return;
      }
      if (headless && port.containerPort !== service.port) {
        context.deny(`spec.ports[${index}].port`, "headless Services send clients to Pod addresses without port translation");
        return;
      }
    }
  });
});

const leastPrivilege = definePolicy("security/rbac", ({resource, desired, deny}) => {
  if (resource.apiVersion !== "rbac.authorization.k8s.io/v1") return;
  if (resource.kind === "Role" || resource.kind === "ClusterRole") {
    list(desired.rules).forEach((item, index) => {
      const rule = fields(item);
      for (const key of ["apiGroups", "resources", "verbs", "nonResourceURLs"]) {
        if (list(rule[key]).some(s => typeof s === "string" && s.includes("*"))) {
          deny(`rules[${index}].${key}`, "enumerate only required permissions");
        }
      }
      if (list(rule.verbs).some(v => v === "bind" || v === "escalate" || v === "impersonate")) {
        deny(`rules[${index}].verbs`, "remove rights to grant or assume another identity");
      }
      if (resource.kind === "ClusterRole" && list(rule.apiGroups).includes("") && !list(rule.resourceNames).length) {
        const verbs = list(rule.verbs);
        const writes = verbs.some(v => ["create", "update", "patch", "delete", "deletecollection"].includes(String(v)));
        list(rule.resources).forEach((target, i) => {
          if (target === "configmaps" && writes) {
            deny(`rules[${index}].resources[${i}]`, "scope ConfigMap writes to named resources or isolate the operator installer");
          }
          if (target === "secrets" && (writes || verbs.some(v => v === "get" || v === "list" || v === "watch"))) {
            deny(`rules[${index}].resources[${i}]`, "limit Secret access to named resources in a namespace");
          }
        });
      }
    });
  }
  if (resource.kind === "RoleBinding" || resource.kind === "ClusterRoleBinding") {
    const role = fields(desired.roleRef);
    if (role.kind === "ClusterRole" && role.name === "cluster-admin") deny("roleRef.name", "use a narrowly scoped role");
    list(desired.subjects).forEach((item, index) => {
      const subject = fields(item);
      if (subject.kind === "Group" && ["system:authenticated", "system:unauthenticated", "system:serviceaccounts"].includes(String(subject.name))) {
        deny(`subjects[${index}].name`, "scope access to named identities");
      }
    });
  }
});

/** Full, lowercase, nonzero Git object ID in SHA-1 or SHA-256 repositories. */
export function isGitObjectId(value: unknown): boolean {
  return typeof value === "string" && /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(value) && !/^0+$/.test(value);
}
const isChartVersion = (value: unknown) => typeof value === "string" &&
  /^v?\d+\.\d+\.\d+(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$/.test(value);

const immutableSources = definePolicy("gitops/sources", ({resource, desired, deny}) => {
  const spec = fields(desired.spec);
  const ref = fields(spec.ref);
  switch (`${resource.apiVersion}/${resource.kind}`) {
    case "source.toolkit.fluxcd.io/v1/OCIRepository":
      if (!isSha256Digest(ref.digest)) deny("spec.ref.digest", "pin the OCI artifact by digest");
      break;
    case "source.toolkit.fluxcd.io/v1/GitRepository":
      if (!isGitObjectId(ref.commit)) deny("spec.ref.commit", "pin the full Git object id");
      break;
    case "helm.toolkit.fluxcd.io/v2/HelmRelease":
      if (spec.chart && !isChartVersion(fields(fields(spec.chart).spec).version)) {
        deny("spec.chart.spec.version", "select an exact chart version");
      }
      break;
    case "source.toolkit.fluxcd.io/v1/HelmChart":
      if (fields(spec.sourceRef).kind === "HelmRepository" && !isChartVersion(spec.version)) {
        deny("spec.version", "select an exact chart version");
      }
      break;
    case "argoproj.io/v1alpha1/Application": {
      const check = (source: unknown, path: string) => {
        const {chart, repoURL, targetRevision} = fields(source);
        const oci = typeof repoURL === "string" && repoURL.startsWith("oci://");
        if (chart ? !isChartVersion(targetRevision) : oci ? !isSha256Digest(targetRevision) : !isGitObjectId(targetRevision)) {
          deny(path + ".targetRevision", chart ? "select an exact chart version" :
            oci ? "pin the OCI artifact by digest" : "pin the full Git object id");
        }
      };
      if (spec.source) check(spec.source, "spec.source");
      list(spec.sources).forEach((source, i) => check(source, `spec.sources[${i}]`));
      break;
    }
  }
});

/** Individual rules are composable. Profiles also run independently via aps lint. */
export const policies = Object.freeze({podSecurity, pinnedImages, resources, readiness, serviceSelectors, servicePorts, leastPrivilege, immutableSources});
export const policyProfiles = Object.freeze({
  security: Object.freeze([podSecurity, leastPrivilege]),
  reliability: Object.freeze([resources, readiness]),
  gitops: Object.freeze([pinnedImages, immutableSources]),
  production: Object.freeze([podSecurity, leastPrivilege, resources, readiness, pinnedImages, immutableSources]),
});
