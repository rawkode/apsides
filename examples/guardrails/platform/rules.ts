import { Deployment, resourcePolicy, resourcesOf } from "@apsides/kubernetes";
import type { LabelSelector } from "@apsides/kubernetes/meta/v1.ts";
import { NetworkPolicy } from "@apsides/kubernetes/networking.k8s.io/v1.ts";

// An empty NetworkPolicy selector covers the whole namespace. Match the
// declared Pod labels, including expressions on keys that may be absent.
function selects(selector: LabelSelector, labels: Readonly<Record<string, string>>) {
  if (!Object.entries(selector.matchLabels ?? {}).every(([key, value]) =>
    Object.hasOwn(labels, key) && labels[key] === value)) return false;
  return (selector.matchExpressions ?? []).every(({key, operator, values = []}) => {
    const present = Object.hasOwn(labels, key);
    switch (operator) {
      case "In": return present && values.includes(labels[key]!);
      case "NotIn": return !present || !values.includes(labels[key]!);
      case "Exists": return present;
      case "DoesNotExist": return !present;
      default: throw new Error("unsupported NetworkPolicy selector operator");
    }
  });
}

// Keep this file and its own lock in the platform team's protected checkout.
export default [
  resourcePolicy("platform/no-automatic-token", Deployment, ({ desired, deny }) => {
    if (desired.spec?.template.spec?.automountServiceAccountToken !== false) {
      deny("spec.template.spec.automountServiceAccountToken", "disable automatic API credentials");
    }
  }),
  // This static site needs no outbound connections. NetworkPolicy grants
  // are additive, so checking just one default-deny object is insufficient.
  resourcePolicy("platform/site-egress", Deployment, ({desired, resources, deny}) => {
    const labels = desired.spec?.template.metadata?.labels ?? {};
    const policies = resourcesOf(resources, NetworkPolicy).filter(({metadata, spec}) =>
      metadata.namespace === desired.metadata.namespace && selects(spec?.podSelector ?? {}, labels));
    const path = "spec.template.metadata.labels";
    if (policies.some(({spec}) => spec?.egress?.length)) {
      deny(path, "a matching NetworkPolicy permits outbound traffic");
    } else if (!policies.some(({spec}) => spec?.policyTypes?.includes("Egress"))) {
      deny(path, "select the site with an explicit Egress policy and no outbound rules");
    }
  }),
];
