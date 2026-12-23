import { Deployment, policies, policyProfiles, requireLabels, resourcePolicy, resourcesOf } from "@apsides/kubernetes";
import { PodDisruptionBudget } from "@apsides/kubernetes/policy/v1.ts";

// Inferred from Deployment. The same API accepts generated CRD components.
const redundancy = resourcePolicy("platform/multiple-replicas", Deployment, ({desired, deny}) => {
  if ((desired.spec?.replicas ?? 1) < 2) deny("spec.replicas", "provide a second replica for disruptions");
});

// This site's convention is one same-name budget with the Deployment's
// exact matchLabels. A policy/v1 empty selector would select every Pod.
const protectedSite = resourcePolicy("platform/disruption-budget", Deployment, ({desired, resources, deny}) => {
  const {name, namespace} = desired.metadata;
  const budget = resourcesOf(resources, PodDisruptionBudget).find(({metadata}) =>
    metadata.namespace === namespace && metadata.name === name);
  const workload = desired.spec?.selector;
  const selector = budget?.spec?.selector;
  const labels = Object.entries(workload?.matchLabels ?? {});
  if (budget?.spec?.minAvailable !== 1 || workload?.matchExpressions?.length ||
      selector?.matchExpressions?.length || !labels.length ||
      labels.length !== Object.keys(selector?.matchLabels ?? {}).length ||
      labels.some(([key, value]) => selector?.matchLabels?.[key] !== value)) {
    deny("spec.selector", "declare a same-name disruption budget with the same labels and minAvailable 1");
  }
});

export const rules = [
  ...policyProfiles.production,
  policies.serviceSelectors,
  requireLabels("app.kubernetes.io/name", "app.kubernetes.io/managed-by"),
  redundancy,
  protectedSite,
];
