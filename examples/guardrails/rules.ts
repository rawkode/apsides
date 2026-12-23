import { Deployment, policies, policyProfiles, requireLabels, resourcePolicy } from "@apsides/kubernetes";

// Inferred from Deployment. The same API accepts generated CRD components.
const redundancy = resourcePolicy("platform/multiple-replicas", Deployment, ({desired, deny}) => {
  if ((desired.spec?.replicas ?? 1) < 2) deny("spec.replicas", "provide a second replica for disruptions");
});

export const rules = [
  ...policyProfiles.production,
  policies.serviceSelectors,
  requireLabels("app.kubernetes.io/name", "app.kubernetes.io/managed-by"),
  redundancy,
];
