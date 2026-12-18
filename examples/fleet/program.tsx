import { ConfigMap, Controller, Deployment, Service, useConfigMap } from "@apsides/kubernetes";
// Supplied in a fresh locked source tree by aps fleet compile.
import { target } from "./apsides.target.ts";

const Shop = () => {
  useConfigMap({ id: "cluster-profile", name: "apsides-environment" });
  // The local traffic fixture uses the same pinned Podinfo image as the
  // Flux fixture. Only this diagnostic image gets the HTTP identity probe.
  const image: string = target.image;
  const podinfo = image ===
    "ghcr.io/stefanprodan/podinfo@sha256:fa2f27c1a8561097e5144bfc0853eba6054d743b68b03de4cad4675616ddefb0";
  const labels = { app: target.application };
  const metadata = { name: target.application, namespace: target.namespace };
  return (
    <>
      <ConfigMap
        metadata={{ name: "apsides-environment-binding", namespace: target.namespace }}
        data={{ "binding.json": JSON.stringify(target.profile) }}
      />
      <Service
        metadata={metadata}
        spec={{ selector: labels, ports: [{ port: 80, targetPort: 8080 }] }}
      />
      <Deployment
        metadata={metadata}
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
                securityContext: {
                  allowPrivilegeEscalation: false,
                  capabilities: { drop: ["ALL"] },
                },
                ports: [{ containerPort: 8080 }],
                env: [
                  { name: "PUBLIC_URL", value: "https://" + target.hostname },
                  ...(podinfo
                    ? [
                      { name: "PODINFO_PORT", value: "8080" },
                      {
                        name: "PODINFO_UI_MESSAGE",
                        value: JSON.stringify({
                          target: target.id,
                          image: target.image,
                          url: "https://" + target.hostname,
                        }),
                      },
                    ]
                    : []),
                ],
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
      maxReactions: 2,
      maxObjectBytes: 262144,
      maxQueueDepth: 8,
      maxConcurrentRequests: 2,
    }}
  >
    <Shop />
  </Controller>
);
