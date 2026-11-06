import { Controller, Deployment, Service, useResourceRef } from "@apsides/kubernetes";
import blueGreen from "./blue-green.ts";

const App = () => {
  const service = useResourceRef("Service");
  const preview = useResourceRef("Service");
  const labels = { app: "deploy" };

  return (
    <>
      <Service ref={service} metadata={{ name: "deploy", namespace: "default" }}
        spec={{ selector: labels, ports: [{ port: 80, targetPort: 8080 }] }} />
      <Service ref={preview} metadata={{ name: "deploy-preview", namespace: "default" }}
        spec={{ selector: labels, ports: [{ port: 80, targetPort: 8080 }] }} />
      <Deployment
        metadata={{ name: "deploy", namespace: "default" }}
        spec={{
          replicas: 3,
          selector: { matchLabels: labels },
          template: {
            metadata: { labels },
            spec: { containers: [{ name: "deploy", image: "example.com/deploy:v1", ports: [{ containerPort: 8080 }] }] },
          },
        }}
        middleware={{
          handler: blueGreen,
          config: { service, preview, prometheus: "https://prometheus.example.com", maxErrorRate: 0.01, minRequests: 100 },
        }}
      />
    </>
  );
};

export default (
  <Controller id="blue-green" namespace="default" controlNamespace="apsides-system"
    clusterBinding="example" policyRef="platform/blue-green" enforcement="api-bound"
    budgets={{ maxResources: 8, maxInputs: 4, maxReactions: 4, maxObjectBytes: 262_144, maxQueueDepth: 8, maxConcurrentRequests: 2 }}>
    <App />
  </Controller>
);
