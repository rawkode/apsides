import { Controller, Deployment, Service } from "@apsides/kubernetes";
import { Namespace } from "@apsides/kubernetes/core/v1.ts";
import { NetworkPolicy } from "@apsides/kubernetes/networking.k8s.io/v1.ts";
import { PodDisruptionBudget } from "@apsides/kubernetes/policy/v1.ts";
import { rules } from "./rules.ts";

const namespace = "guardrails";
const labels = { "app.kubernetes.io/name": "site", "app.kubernetes.io/managed-by": "apsides" };
const metadata = { name: "site", namespace, labels };
const selector = { matchLabels: labels };
const httpGet = { path: "/", port: "http" };

export default (
  <Controller
    id="guardrails" namespace={namespace} controlNamespace="apsides-system"
    clusterBinding="local-fixture" policyRef="platform/site" enforcement="api-bound"
    policies={rules}
    budgets={{ maxResources: 8, maxInputs: 4, maxReactions: 4, maxObjectBytes: 65_536,
      maxQueueDepth: 16, maxConcurrentRequests: 2 }}
  >
    <Namespace metadata={{ name: namespace, labels: {
      ...labels,
      "pod-security.kubernetes.io/enforce": "restricted",
      "pod-security.kubernetes.io/enforce-version": "v1.34",
    } }} />
    <Service metadata={metadata} spec={{
      ports: [{ name: "http", port: 80, targetPort: "http" }], selector: labels,
    }} />
    <Deployment metadata={metadata} spec={{
      replicas: 2,
      selector,
      strategy: { type: "RollingUpdate", rollingUpdate: { maxUnavailable: 0, maxSurge: 1 } },
      template: {
        metadata: { labels },
        spec: {
          automountServiceAccountToken: false,
          securityContext: { runAsNonRoot: true, runAsUser: 101, runAsGroup: 101, seccompProfile: { type: "RuntimeDefault" } },
          topologySpreadConstraints: [{
            maxSkew: 1, topologyKey: "kubernetes.io/hostname", whenUnsatisfiable: "ScheduleAnyway", labelSelector: selector,
          }],
          containers: [{
            name: "http",
            image: "docker.io/nginxinc/nginx-unprivileged@sha256:9b87ad3dd9f431c733f19dfb278c7eb3dba9dca381942c79818bb42f1a566a83",
            ports: [{ name: "http", containerPort: 8080 }],
            resources: { requests: { cpu: "25m", memory: "32Mi" }, limits: { memory: "128Mi" } },
            securityContext: { allowPrivilegeEscalation: false, readOnlyRootFilesystem: true, capabilities: { drop: ["ALL"] } },
            readinessProbe: { httpGet, periodSeconds: 5, timeoutSeconds: 2 },
            livenessProbe: { httpGet, periodSeconds: 15, timeoutSeconds: 3 },
            volumeMounts: [{ name: "tmp", mountPath: "/tmp" }],
          }],
          volumes: [{ name: "tmp", emptyDir: { sizeLimit: "32Mi" } }],
        },
      },
    }} />
    <PodDisruptionBudget metadata={metadata} spec={{ minAvailable: 1, selector }} />
    <NetworkPolicy metadata={metadata} spec={{
      // Egress with no rules denies all outbound connections. Kubernetes
      // omits an empty list on readback, so leave it absent on apply too.
      podSelector: selector, policyTypes: ["Ingress", "Egress"],
      ingress: [{ from: [{ podSelector: {} }], ports: [{ protocol: "TCP", port: 8080 }] }],
    }} />
  </Controller>
);
