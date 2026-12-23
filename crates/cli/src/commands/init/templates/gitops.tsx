import {
  Controller, Deployment, Service, httpService, pinnedImage, policies, policyProfiles, resourcePolicy,
} from "@apsides/kubernetes";
import { Namespace } from "@apsides/kubernetes/core/v1.ts";
import { NetworkPolicy } from "@apsides/kubernetes/networking.k8s.io/v1.ts";
import { PodDisruptionBudget } from "@apsides/kubernetes/policy/v1.ts";
import release from "./release.values.json";

// Keep one stable selector for the Service, budget and network policy.
const namespace = "hello";
const { deployment, service, metadata, selector } = httpService({
  name: "hello",
  namespace,
  image: pinnedImage(release.image),
  replicas: release.replicas,
  containerPort: 8080,
  runAsUser: 101,
  readinessPath: "/",
  tmpSize: "32Mi",
  resources: {
    requests: { cpu: "25m", memory: "32Mi" },
    limits: { memory: "128Mi" },
  },
});

const redundancy = resourcePolicy("site/redundancy", Deployment, ({ desired, deny }) => {
  if ((desired.spec?.replicas ?? 1) < 2) deny("spec.replicas", "run at least two replicas");
});

export default (
  <Controller
    id="hello-gitops"
    namespace={namespace}
    controlNamespace="apsides-system"
    clusterBinding="local"
    policyRef="platform/hello"
    enforcement="api-bound"
    policies={[...policyProfiles.production, policies.serviceSelectors, redundancy]}
    budgets={{
      maxResources: 8, maxInputs: 8, maxReactions: 8, maxObjectBytes: 262_144,
      maxQueueDepth: 32, maxConcurrentRequests: 2,
    }}
  >
    <Namespace metadata={{ name: namespace, labels: {
      "pod-security.kubernetes.io/enforce": "restricted",
      "pod-security.kubernetes.io/enforce-version": "v1.34",
    } }} />
    <Deployment {...deployment} />
    <Service {...service} />
    <PodDisruptionBudget metadata={metadata} spec={{ minAvailable: 1, selector }} />
    <NetworkPolicy metadata={metadata} spec={{
      podSelector: selector,
      policyTypes: ["Ingress", "Egress"],
      // Allow HTTP from Pods in this namespace. The static site needs no egress.
      ingress: [{ from: [{ podSelector: {} }], ports: [{ protocol: "TCP", port: 8080 }] }],
    }} />
  </Controller>
);
