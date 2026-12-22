import {
  ConfigMap,
  Controller,
  Deployment,
  On,
  Service,
  useConfigMap,
  useHandlerOutput,
} from "@apsides/kubernetes";
import { target } from "./apsides.target.ts";

// An upstream catalogue is refreshed out of band. Restart the consumer once
// per distinct effective digest, without injecting publisher data into Pods.
const Shop = () => {
  useConfigMap({ id: "cluster-profile", name: "apsides-environment" });
  const refresh = useConfigMap({ id: "refresh-input", name: "catalogue" });
  const version = useHandlerOutput({
    id: "refresh-result",
    name: "catalogue-revision",
  });
  const labels = { app: target.application };
  const metadata = { name: target.application, namespace: target.namespace };
  return (
    <>
      <ConfigMap
        metadata={{
          name: "apsides-environment-binding",
          namespace: target.namespace,
        }}
        data={{ "binding.json": JSON.stringify(target.profile) }}
      />
      <On
        id="refresh"
        trigger={refresh.changed}
        handler="./refresh.ts#handle"
        inputs={[refresh]}
        outputs={[version]}
        timeoutMillis={1_000}
        maxHeapBytes={8 * 1024 * 1024}
      />
      <Service
        metadata={metadata}
        spec={{ selector: labels, ports: [{ port: 80, targetPort: 8080 }] }}
      />
      <Deployment
        metadata={metadata}
        rolloutOn={[version.data]}
        spec={{
          replicas: target.replicas,
          selector: { matchLabels: labels },
          template: {
            metadata: { labels },
            spec: {
              automountServiceAccountToken: false,
              securityContext: {
                runAsNonRoot: true,
                runAsUser: 101,
                runAsGroup: 101,
                seccompProfile: { type: "RuntimeDefault" },
              },
              containers: [{
                name: target.application,
                image: target.image,
                ports: [{ containerPort: 8080 }],
                securityContext: {
                  allowPrivilegeEscalation: false,
                  capabilities: { drop: ["ALL"] },
                },
                env: [{
                  name: "PUBLIC_URL",
                  value: "https://" + target.hostname,
                }],
                resources: {
                  requests: { cpu: "10m", memory: "16Mi" },
                  limits: { cpu: "100m", memory: "64Mi" },
                },
              }],
            },
          },
        }}
      />
    </>
  );
};

export default (
  <Controller
    id={target.domain}
    namespace={target.namespace}
    controlNamespace={target.controlNamespace}
    clusterBinding={target.clusterBinding}
    policyRef={target.policyRef}
    enforcement="api-bound"
    budgets={{
      maxResources: 4,
      maxInputs: 4,
      maxReactions: 1,
      maxObjectBytes: 262144,
      maxQueueDepth: 8,
      maxConcurrentRequests: 2,
    }}
  >
    <Shop />
  </Controller>
);
