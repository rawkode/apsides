import {
  ConfigMap, Controller, HttpService, policies, policyProfiles, useResourceRef,
} from "@apsides/kubernetes";

const namespace = "default";
const name = "hello";

function App() {
  const config = useResourceRef("ConfigMap");
  const configName = `${name}-config`;
  return (
    <>
      <ConfigMap
        ref={config}
        metadata={{ name: configName, namespace }}
        data={{ LOG_LEVEL: "info" }}
      />
      <HttpService
        name={name}
        namespace={namespace}
        image="docker.io/nginxinc/nginx-unprivileged@sha256:9b87ad3dd9f431c733f19dfb278c7eb3dba9dca381942c79818bb42f1a566a83"
        containerPort={8080}
        runAsUser={101}
        readinessPath="/"
        tmpSize="32Mi"
        resources={{
          requests: { cpu: "25m", memory: "32Mi" },
          limits: { memory: "128Mi" },
        }}
        env={[{ name: "LOG_LEVEL", valueFrom: { configMapKeyRef: { name: configName, key: "LOG_LEVEL" } } }]}
        rolloutOn={[config.data]}
      />
    </>
  );
}

export default (
  <Controller
    id={name}
    namespace={namespace}
    controlNamespace="apsides-system"
    clusterBinding="local"
    policyRef="platform/hello"
    enforcement="api-bound"
    policies={[...policyProfiles.production, policies.serviceSelectors]}
    budgets={{
      maxResources: 8, maxInputs: 8, maxReactions: 8, maxObjectBytes: 262_144,
      maxQueueDepth: 32, maxConcurrentRequests: 2,
    }}
  >
    <App />
  </Controller>
);
