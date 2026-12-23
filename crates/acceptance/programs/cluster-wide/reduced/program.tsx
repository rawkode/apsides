import { ConfigMap, Controller } from "@apsides/kubernetes";
import { ServiceAccount } from "@apsides/kubernetes/core/v1.ts";

export default (
  <Controller
    id="cluster-wide"
    namespace="default"
    controlNamespace="apsides-system"
    clusterBinding="local-demo"
    policyRef="platform/cluster-wide"
    enforcement="api-bound"
    budgets={{
      maxResources: 16,
      maxInputs: 1,
      maxReactions: 1,
      maxObjectBytes: 262_144,
      maxQueueDepth: 8,
      maxConcurrentRequests: 1,
    }}
  >
    <ConfigMap metadata={{ name: "kept", namespace: "default" }} data={{ kept: "true" }} deletionPolicy="orphan" />
    <ServiceAccount
      metadata={{ name: "widget-reader", namespace: "apsides-acceptance-second" }}
      deletionPolicy="orphan"
    />
  </Controller>
);
