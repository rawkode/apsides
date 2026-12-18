import { Controller, Deployment, On, useConfigMap, useHandlerOutput } from "@apsides/kubernetes";

const namespace = "shop-staging";
const labels = { app: "shop-reactive" };
const limits = { timeoutMillis: 1_000, maxHeapBytes: 8 * 1024 * 1024 };

const Storefront = () => {
  const settings = useConfigMap({ id: "config-input", name: "config-input" });
  const flags = useHandlerOutput({ id: "config-result", name: "config-result" });
  return (
    <>
      <On
        id="config"
        trigger={settings.changed}
        handler="./handlers/config.ts#handle"
        inputs={[settings]}
        outputs={[flags]}
        {...limits}
      />
      <Deployment
        metadata={{ name: "shop-reactive", namespace }}
        deletionPolicy="orphan"
        rolloutOn={[flags.data]}
        spec={{
          replicas: 2,
          selector: { matchLabels: labels },
          template: {
            metadata: { labels },
            spec: {
              automountServiceAccountToken: false,
              containers: [{
                name: "storefront",
                image:
                  "docker.io/nginxinc/nginx-unprivileged@sha256:9b87ad3dd9f431c733f19dfb278c7eb3dba9dca381942c79818bb42f1a566a83",
                ports: [{ containerPort: 8080 }],
                resources: {
                  requests: { cpu: "10m", memory: "16Mi" },
                  limits: { memory: "64Mi" },
                },
                envFrom: [{ configMapRef: { name: "config-result" } }],
              }],
            },
          },
        }}
      />
    </>
  );
};

// Only these literal invocations enter the locked graph. No output below
// is a rollout input and no handler has egress or a Secret reference.
const Proposal = ({ id }: { id: string }) => {
  const inputId = `${id}-input`;
  const outputId = `${id}-result`;
  const input = useConfigMap({ id: inputId, name: inputId });
  const output = useHandlerOutput({ id: outputId, name: outputId });
  return (
    <On
      id={id}
      trigger={input.changed}
      handler={`./handlers/${id}.ts#handle`}
      inputs={[input]}
      outputs={[output]}
      {...limits}
    />
  );
};

export default (
  <Controller
    id="shop-reactive"
    namespace={namespace}
    controlNamespace="apsides-system"
    clusterBinding="stg-eu"
    policyRef="platform/shop-reactive"
    enforcement="api-bound"
    budgets={{
      maxResources: 13,
      maxInputs: 24,
      maxReactions: 1,
      maxObjectBytes: 16_384,
      maxQueueDepth: 16,
      maxConcurrentRequests: 2,
    }}
  >
    <Storefront />
    <Proposal id="slo" />
    <Proposal id="supply-chain" />
    <Proposal id="promotion" />
    <Proposal id="blue-green" />
    <Proposal id="canary" />
    <Proposal id="preview" />
    <Proposal id="capacity" />
    <Proposal id="incident" />
    <Proposal id="migration" />
    <Proposal id="failover" />
    <Proposal id="workflow" />
  </Controller>
);
