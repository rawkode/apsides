import { ConfigMap, Controller, isGitObjectId, isSha256Digest } from "@apsides/kubernetes";
import inputs from "./release.values.json";

// Names on the left are Flux substitutions. The values on the right come
// from Waddle's publishWaddleNextServerImage job after its release gates.
const data = {
  WADDLE_NEXT_SERVER_IMAGE_DIGEST: inputs.DIGEST,
  WADDLE_NEXT_SERVER_GIT_SHA: inputs.FULL_SHA,
  WADDLE_NEXT_EXT_AI_CHATBOT_DIGEST: inputs.AI_CHATBOT_DIGEST,
  WADDLE_NEXT_EXT_GITHUB_DIGEST: inputs.GITHUB_DIGEST,
  WADDLE_NEXT_EXT_JEV_JUDGMENTS_DIGEST: inputs.JEV_JUDGMENTS_DIGEST,
} satisfies Record<string, string>;

if (Object.keys(inputs).length !== Object.keys(data).length) throw new Error("unexpected Waddle release input");
for (const [key, value] of Object.entries(data)) {
  if (key === "WADDLE_NEXT_SERVER_GIT_SHA") {
    if (!isGitObjectId(value) || value.length !== 40) throw new Error("expected a full nonzero Git SHA-1");
  } else if (!isSha256Digest(value)) {
    throw new Error(`${key} requires a nonzero SHA-256 digest`);
  }
}

const namespace = "flux-system";
export default (
  <Controller
    id="waddle-next-release" namespace={namespace} controlNamespace="apsides-system"
    clusterBinding="local-fixture" policyRef="platform/waddle-next" enforcement="api-bound"
    budgets={{ maxResources: 1, maxInputs: 1, maxReactions: 1, maxObjectBytes: 4096,
      maxQueueDepth: 4, maxConcurrentRequests: 1 }}
  >
    <ConfigMap
      metadata={{
        name: "waddle-next-server-image", namespace,
        labels: {
          "app.kubernetes.io/part-of": "waddle-next",
          "reconcile.fluxcd.io/watch": "Enabled",
        },
      }}
      data={data}
      deletionPolicy="orphan"
    />
  </Controller>
);
