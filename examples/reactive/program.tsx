import { Controller, Deployment, On, useConfigMap, useHandlerOutput } from "@apsides/kubernetes";

const namespace = "shop-staging";
const labels = { app: "shop-reactive" };
const limits = { timeoutMillis: 1_000, maxHeapBytes: 8 * 1024 * 1024 };

// The demo serves just the public flags that this process loaded at startup.
// Never interpolate configuration into executable shell or nginx directives.
const serveFlags = `set -eu
test "$FLAGS_SCHEMA" = 1
for flag in "$FEATURE_CHECKOUT" "$FEATURE_RECOMMENDATIONS"; do
  case "$flag" in true|false) ;; *) exit 1 ;; esac
done
umask 077
printf '%s\\n' "$POD_UID" "$FLAGS_SCHEMA" "$FEATURE_CHECKOUT" "$FEATURE_RECOMMENDATIONS" > /tmp/flags
cat > /tmp/nginx.conf <<'NGINX'
pid /tmp/nginx.pid;
error_log stderr;
events {}
http {
  access_log off;
  client_body_temp_path /tmp/client_temp;
  proxy_temp_path /tmp/proxy_temp;
  fastcgi_temp_path /tmp/fastcgi_temp;
  uwsgi_temp_path /tmp/uwsgi_temp;
  scgi_temp_path /tmp/scgi_temp;
  server {
    listen 8080;
    location = /flags { alias /tmp/flags; }
    location / { return 404; }
  }
}
NGINX
exec nginx -c /tmp/nginx.conf -g 'daemon off;'`;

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
              securityContext: {
                runAsNonRoot: true,
                runAsUser: 101,
                runAsGroup: 101,
                seccompProfile: { type: "RuntimeDefault" },
              },
              volumes: [{ name: "scratch", emptyDir: { medium: "Memory", sizeLimit: "4Mi" } }],
              containers: [{
                name: "storefront",
                image:
                  "docker.io/nginxinc/nginx-unprivileged@sha256:9b87ad3dd9f431c733f19dfb278c7eb3dba9dca381942c79818bb42f1a566a83",
                command: ["/bin/sh", "-c", serveFlags],
                securityContext: {
                  allowPrivilegeEscalation: false,
                  capabilities: { drop: ["ALL"] },
                  readOnlyRootFilesystem: true,
                },
                volumeMounts: [{ name: "scratch", mountPath: "/tmp" }],
                ports: [{ containerPort: 8080 }],
                readinessProbe: { httpGet: { path: "/flags", port: 8080 }, periodSeconds: 3 },
                resources: {
                  requests: { cpu: "10m", memory: "16Mi" },
                  limits: { memory: "64Mi" },
                },
                env: [
                  { name: "POD_UID", valueFrom: { fieldRef: { fieldPath: "metadata.uid" } } },
                  ...["FLAGS_SCHEMA", "FEATURE_CHECKOUT", "FEATURE_RECOMMENDATIONS"].map((key) => ({
                    name: key,
                    valueFrom: { configMapKeyRef: { name: "config-result", key } },
                  })),
                ],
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
