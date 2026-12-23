import {
  Controller, Deployment, Service, httpService, pinnedImage, policyProfiles,
} from "@apsides/kubernetes";
import { HorizontalPodAutoscaler } from "@apsides/kubernetes/autoscaling/v2.ts";
import { Namespace } from "@apsides/kubernetes/core/v1.ts";
import { NetworkPolicy } from "@apsides/kubernetes/networking.k8s.io/v1.ts";
import { PodDisruptionBudget } from "@apsides/kubernetes/policy/v1.ts";
import values from "./release.values.json";

const namespace = "scaling";
const release = values satisfies {
  image: string;
  autoscale: boolean;
  fixedReplicas: number;
  minReplicas: number;
  maxReplicas: number;
};
const { metadata, deployment, service, selector } = httpService({
  name: "site", namespace,
  image: pinnedImage(release.image),
  // Only one writer should set the scale. Never send a default count to the HPA's target.
  replicas: release.autoscale ? "external" : release.fixedReplicas,
  runAsUser: 101, tmpSize: "32Mi", containerPort: 8080, readinessPath: "/",
  resources: { requests: { cpu: "25m", memory: "16Mi" }, limits: { memory: "64Mi" } },
});

export default (
  <Controller
    id="scaling-site" namespace={namespace} controlNamespace="apsides-system"
    clusterBinding="local-fixture" policyRef="platform/scaling" enforcement="api-bound"
    policies={policyProfiles.application}
    budgets={{ maxResources: 8, maxInputs: 4, maxReactions: 4, maxObjectBytes: 65_536,
      maxQueueDepth: 16, maxConcurrentRequests: 2 }}
  >
    <Namespace metadata={{ name: namespace, labels: {
      "pod-security.kubernetes.io/enforce": "restricted",
      "pod-security.kubernetes.io/enforce-version": "v1.34",
    } }} />
    <NetworkPolicy metadata={metadata} spec={{
      podSelector: selector, policyTypes: ["Ingress", "Egress"],
      ingress: [{ from: [{ podSelector: {} }], ports: [{ protocol: "TCP", port: 8080 }] }],
    }} />
    <Service {...service} />
    <Deployment {...deployment} />
    <PodDisruptionBudget metadata={metadata} spec={{ selector, minAvailable: 1 }} />
    {release.autoscale && (
      <HorizontalPodAutoscaler metadata={metadata} spec={{
        scaleTargetRef: { apiVersion: "apps/v1", kind: "Deployment", name: metadata.name },
        minReplicas: release.minReplicas,
        maxReplicas: release.maxReplicas,
        metrics: [{
          type: "Resource",
          resource: { name: "cpu", target: { type: "Utilization", averageUtilization: 65 } },
        }],
      }} />
    )}
  </Controller>
);
