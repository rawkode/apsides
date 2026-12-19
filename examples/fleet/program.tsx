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
  // Only the pinned static site has a reviewed, dependency-free root page.
  const nginx = image ===
    "docker.io/nginxinc/nginx-unprivileged@sha256:9b87ad3dd9f431c733f19dfb278c7eb3dba9dca381942c79818bb42f1a566a83";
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
          ...(nginx ? { revisionHistoryLimit: 3 } : {}),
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
                ...(nginx
                  ? {
                    ports: [{ name: "http", containerPort: 8080 }],
                    readinessProbe: { httpGet: { path: "/", port: "http" } },
                    livenessProbe: { httpGet: { path: "/", port: "http" }, periodSeconds: 30 },
                  }
                  : { ports: [{ containerPort: 8080 }] }),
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
