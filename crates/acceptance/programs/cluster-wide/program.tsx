import { ConfigMap, Controller } from "@apsides/kubernetes";
import { CustomResourceDefinition } from "@apsides/kubernetes/apiextensions.k8s.io/v1.ts";
import { ServiceAccount } from "@apsides/kubernetes/core/v1.ts";
import { ClusterRole, ClusterRoleBinding } from "@apsides/kubernetes/rbac.authorization.k8s.io/v1.ts";
import { PriorityClass } from "@apsides/kubernetes/scheduling.k8s.io/v1.ts";
import { Widget } from "./widget.ts";

const second = "apsides-acceptance-second";
const reader = "apsides-acceptance-widget-reader";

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
    <ServiceAccount metadata={{ name: "widget-reader", namespace: second }} deletionPolicy="orphan" />
    <ConfigMap metadata={{ name: "removed", namespace: second }} data={{ kept: "false" }} deletionPolicy="delete" />
    <CustomResourceDefinition
      metadata={{ name: "widgets.acceptance.apsides.dev" }}
      deletionPolicy="delete"
      spec={{
        group: "acceptance.apsides.dev",
        scope: "Namespaced",
        names: { kind: "Widget", listKind: "WidgetList", plural: "widgets", singular: "widget" },
        versions: [{
          name: "v1",
          served: true,
          storage: true,
          schema: {
            openAPIV3Schema: {
              type: "object",
              properties: { spec: { type: "object", properties: { size: { type: "integer" } } } },
            },
          },
        }],
      }}
    />
    <Widget metadata={{ name: "removed", namespace: second }} deletionPolicy="delete" spec={{ size: 3 }} />
    <PriorityClass
      metadata={{ name: "apsides-acceptance-low" }}
      deletionPolicy="delete"
      value={-10}
      description="Created and deleted by the acceptance suite"
    />
    <ClusterRole
      metadata={{ name: reader }}
      deletionPolicy="delete"
      rules={[{ apiGroups: ["acceptance.apsides.dev"], resources: ["widgets"], verbs: ["get", "list"] }]}
    />
    <ClusterRoleBinding
      metadata={{ name: reader }}
      deletionPolicy="delete"
      roleRef={{ apiGroup: "rbac.authorization.k8s.io", kind: "ClusterRole", name: reader }}
      subjects={[{ kind: "ServiceAccount", name: "widget-reader", namespace: second }]}
    />
  </Controller>
);
