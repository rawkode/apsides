import { Deployment, isGitObjectId, isPinnedImage, resourcePolicy, type PolicyContext } from "@apsides/kubernetes";
import { StatefulSet } from "@apsides/kubernetes/apps/v1.ts";
import type { PodSpec } from "@apsides/kubernetes/core/v1.ts";

// Protect these rules and their lock separately from the release inputs.
// The parameter map checks that each set of image fields changes together.
const tartan = ["ghcr.io/rawkode-academy/tartan"];
const collector = ["otel/opentelemetry-collector-contrib", "docker.io/otel/opentelemetry-collector-contrib"];

function checkImages(pod: PodSpec | undefined, repositories: string[], deny: PolicyContext["deny"]) {
  for (const field of ["containers", "initContainers"] as const) {
    pod?.[field]?.forEach(({ image }, index) => {
      if (!isPinnedImage(image) || !repositories.some(repo => image.startsWith(repo + "@"))) {
        deny(`spec.template.spec.${field}[${index}].image`, "pin a digest from the approved repository for this workload");
      }
    });
  }
}

export default [
  resourcePolicy("academy/tartan-release", Deployment, ({ desired, deny }) => {
    const pod = desired.spec?.template.spec;
    if (desired.metadata.name === "tartan-collector") return checkImages(pod, collector, deny);
    if (desired.metadata.name !== "tartan") return;
    checkImages(pod, tartan, deny);

    const env = pod?.containers[0]?.env ?? [];
    const path = "spec.template.spec.containers[0].env";
    const revisions = env.filter(entry => entry.name === "TARTAN_REVISION");
    if (revisions.length !== 1) {
      deny(path, "declare TARTAN_REVISION once");
      return;
    }
    const index = env.findIndex(entry => entry.name === "TARTAN_REVISION");
    const revision = env[index]?.value;
    if (revision?.length !== 40 || !isGitObjectId(revision)) {
      deny(`${path}[${index}].value`, "set TARTAN_REVISION to the full Git commit ID");
    }
  }),
  resourcePolicy("academy/tartan-engine", StatefulSet, ({ desired, deny }) => {
    if (desired.metadata.name === "tartan-engine") checkImages(desired.spec?.template.spec, tartan, deny);
  }),
];
