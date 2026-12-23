import {
  Controller, Service, httpService, pinnedImage, policies, policyProfiles, resourcePolicy,
} from "@apsides/kubernetes";
import { DaemonSet, StatefulSet } from "@apsides/kubernetes/apps/v1.ts";
import { CronJob, Job, type JobSpec } from "@apsides/kubernetes/batch/v1.ts";
import { Namespace } from "@apsides/kubernetes/core/v1.ts";
import { NetworkPolicy } from "@apsides/kubernetes/networking.k8s.io/v1.ts";
import { PodDisruptionBudget } from "@apsides/kubernetes/policy/v1.ts";
import release from "./release.values.json";

const namespace = "workload-kinds";
const image = pinnedImage(release.image);
const resources = { requests: { cpu: "10m", memory: "16Mi" }, limits: { memory: "64Mi" } };

// Reuse the HTTP Pod template and Service selector with two other controllers.
const site = (name: string, servicePort: number) => httpService({
  name, namespace, image, resources, servicePort, containerPort: 8080, readinessPath: "/",
  runAsUser: 101, tmpSize: "32Mi",
});
// A headless Service returns Pod addresses directly, without port translation.
const stable = site("stable-site", 8080);
const local = site("node-site", 80);

// Both checks run the image's own configuration test and exit.
const check = {
  activeDeadlineSeconds: 600, backoffLimit: 1,
  template: {
    metadata: { labels: { "app.kubernetes.io/name": "config-check" } },
    spec: {
      restartPolicy: "Never",
      automountServiceAccountToken: false,
      securityContext: { runAsNonRoot: true, runAsUser: 101, runAsGroup: 101, seccompProfile: { type: "RuntimeDefault" } },
      volumes: [{ name: "tmp", emptyDir: { sizeLimit: "32Mi" } }],
      containers: [{
        name: "check", image, resources, command: ["nginx", "-t", "-q"],
        securityContext: { allowPrivilegeEscalation: false, readOnlyRootFilesystem: true, capabilities: { drop: ["ALL"] } },
        volumeMounts: [{ name: "tmp", mountPath: "/tmp" }],
      }],
    },
  },
} satisfies JobSpec;

const scheduledCheck = resourcePolicy("platform/scheduled-checks", CronJob, ({ desired, deny }) => {
  if (desired.spec?.concurrencyPolicy !== "Forbid") {
    deny("spec.concurrencyPolicy", "prevent simultaneous configuration checks");
  }
  const limit = desired.spec?.jobTemplate.spec?.activeDeadlineSeconds;
  if (limit === undefined || limit <= 0 || limit > 600) {
    deny("spec.jobTemplate.spec.activeDeadlineSeconds", "bound each run to ten minutes");
  }
});

export default (
  <Controller
    id="workload-kinds" namespace={namespace} controlNamespace="apsides-system"
    clusterBinding="local-fixture" policyRef="platform/workloads" enforcement="api-bound"
    policies={[...policyProfiles.production, policies.serviceSelectors, policies.servicePorts, scheduledCheck]}
    budgets={{ maxResources: 12, maxInputs: 4, maxReactions: 4, maxObjectBytes: 65_536,
      maxQueueDepth: 16, maxConcurrentRequests: 2 }}
  >
    <Namespace metadata={{ name: namespace, labels: {
      "pod-security.kubernetes.io/enforce": "restricted",
      "pod-security.kubernetes.io/enforce-version": "v1.34",
    } }} />
    <NetworkPolicy metadata={{ name: "internal-http", namespace }} spec={{
      podSelector: {}, policyTypes: ["Ingress", "Egress"],
      ingress: [{ from: [{ podSelector: {} }], ports: [{ protocol: "TCP", port: 8080 }] }],
      egress: [],
    }} />
    <Service metadata={stable.metadata} spec={{ ...stable.service.spec, clusterIP: "None" }} />
    <StatefulSet metadata={stable.metadata} spec={{
      serviceName: stable.metadata.name, replicas: 2, selector: stable.selector,
      template: stable.deployment.spec.template,
    }} />
    <PodDisruptionBudget metadata={stable.metadata} spec={{ minAvailable: 1, selector: stable.selector }} />
    <Service metadata={local.metadata} spec={{ ...local.service.spec, internalTrafficPolicy: "Local" }} />
    <DaemonSet metadata={local.metadata} spec={{
      selector: local.selector, template: local.deployment.spec.template,
    }} />
    <Job metadata={{ name: "config-check-v1-" + image.slice(-16), namespace }} spec={check} />
    <CronJob metadata={{ name: "daily-check", namespace }} spec={{
      schedule: "0 5 * * *", timeZone: "Etc/UTC", suspend: true,
      concurrencyPolicy: "Forbid", startingDeadlineSeconds: 300,
      successfulJobsHistoryLimit: 1, failedJobsHistoryLimit: 2, jobTemplate: { spec: check },
    }} />
  </Controller>
);
