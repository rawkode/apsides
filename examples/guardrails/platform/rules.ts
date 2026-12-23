import { Deployment, resourcePolicy } from "@apsides/kubernetes";

// Keep this file and its own lock in the platform team's protected checkout.
export default [
  resourcePolicy("platform/no-automatic-token", Deployment, ({ desired, deny }) => {
    if (desired.spec?.template.spec?.automountServiceAccountToken !== false) {
      deny("spec.template.spec.automountServiceAccountToken", "disable automatic API credentials");
    }
  }),
];
