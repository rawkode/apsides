import type { Container } from "./api/core/v1.ts";
import { checkResources, isPinnedImage, validMemoryQuantity, type PinnedImage } from "./policies.ts";
import {
  Deployment, Service, makeElement,
  type ApsidesElement, type DeploymentProps, type ServiceProps,
} from "./runtime.ts";

/** A single unprivileged HTTP container and a ClusterIP Service. */
export interface HttpServiceProps {
  readonly name: string;
  readonly namespace: string;
  /** Additional labels are never part of the immutable selector. */
  readonly labels?: Readonly<Record<string, string>>;
  readonly image: PinnedImage;
  readonly containerPort: number;
  /** The Service listens on port 80 by default. */
  readonly servicePort?: number;
  /** Defaults to two. Zero pauses serving. "external" omits the field for an autoscaler. */
  readonly replicas?: number | "external";
  /** Choose an unprivileged UID supported by the image. The GID defaults to this UID. */
  readonly runAsUser: number;
  readonly runAsGroup?: number;
  readonly readinessPath: `/${string}`;
  /** Opt in only when this endpoint can identify a condition a restart will fix. */
  readonly livenessPath?: `/${string}`;
  readonly resources: {
    readonly requests: { readonly cpu: string; readonly memory: string };
    readonly limits: { readonly memory: string; readonly cpu?: string };
  };
  /** Mount a bounded writable emptyDir at /tmp for images that need scratch space. */
  readonly tmpSize?: string;
  readonly env?: Container["env"];
  readonly rolloutOn?: DeploymentProps["rolloutOn"];
}

function integer(field: string, value: number, min: number, max: number) {
  if (!Number.isInteger(value) || value < min || value > max) {
    throw new Error(`HttpService.${field} must be an integer from ${min} to ${max}`);
  }
}

/**
 * Produce ordinary Kubernetes props for callers that need to extend the
 * Deployment, add a disruption budget or use the same selector in a policy.
 * A single stable label joins the Service, Deployment and spread constraint.
 */
export function httpService(props: HttpServiceProps) {
  const { name, namespace, image, containerPort, servicePort = 80, replicas = 2,
    runAsUser, runAsGroup = runAsUser, resources, readinessPath, livenessPath, tmpSize } = props;
  if (name.length > 63 || !/^[a-z](?:[a-z0-9-]*[a-z0-9])?$/.test(name)) {
    throw new Error("HttpService.name must be a DNS label starting with a letter");
  }
  if (!isPinnedImage(image)) throw new Error("HttpService.image requires a non-placeholder sha256 digest");
  integer("containerPort", containerPort, 1, 65535);
  integer("servicePort", servicePort, 1, 65535);
  integer("runAsUser", runAsUser, 1, 2_147_483_647);
  integer("runAsGroup", runAsGroup, 1, 2_147_483_647);
  if (replicas !== "external") integer("replicas", replicas, 0, 2_147_483_647);
  if (!readinessPath.startsWith("/") || (livenessPath !== undefined && !livenessPath.startsWith("/"))) {
    throw new Error("HttpService probe paths must start with /");
  }
  checkResources(resources, (path, message) => {
    throw new Error(`HttpService.resources.${path} must satisfy the resource policy. ${message}`);
  });
  if (tmpSize !== undefined && !validMemoryQuantity(tmpSize)) {
    throw new Error("HttpService.tmpSize must be a Kubernetes quantity of at least one byte");
  }
  const matchLabels = { "app.kubernetes.io/name": name };
  if (props.labels?.["app.kubernetes.io/name"] !== undefined && props.labels["app.kubernetes.io/name"] !== name) {
    throw new Error("HttpService.labels must agree with the app.kubernetes.io/name selector");
  }
  const labels = { ...props.labels, ...matchLabels };
  const metadata = { name, namespace, labels };
  const selector = { matchLabels };
  const container = {
    name: "http", image,
    ports: [{ name: "http", containerPort }],
    resources,
    securityContext: { allowPrivilegeEscalation: false, readOnlyRootFilesystem: true, capabilities: { drop: ["ALL"] } },
    readinessProbe: { httpGet: { path: readinessPath, port: "http" }, periodSeconds: 5, timeoutSeconds: 2 },
    ...(livenessPath === undefined ? {} : {
      livenessProbe: { httpGet: { path: livenessPath, port: "http" }, periodSeconds: 15, timeoutSeconds: 3 },
    }),
    ...(props.env === undefined ? {} : { env: props.env }),
    ...(tmpSize === undefined ? {} : { volumeMounts: [{ name: "tmp", mountPath: "/tmp" }] }),
  } satisfies Container;
  const deployment = {
    metadata,
    ...(props.rolloutOn === undefined ? {} : { rolloutOn: props.rolloutOn }),
    spec: {
      ...(replicas === "external" ? {} : {replicas}), selector,
      strategy: { type: "RollingUpdate", rollingUpdate: { maxUnavailable: 0, maxSurge: 1 } },
      template: {
        metadata: { labels },
        spec: {
          automountServiceAccountToken: false,
          securityContext: { runAsNonRoot: true, runAsUser, runAsGroup, seccompProfile: { type: "RuntimeDefault" } },
          topologySpreadConstraints: [{
            maxSkew: 1, topologyKey: "kubernetes.io/hostname", whenUnsatisfiable: "ScheduleAnyway", labelSelector: selector,
          }],
          containers: [container],
          ...(tmpSize === undefined ? {} : { volumes: [{ name: "tmp", emptyDir: { sizeLimit: tmpSize } }] }),
        },
      },
    },
  } satisfies DeploymentProps;
  const service = {
    metadata, spec: { selector: matchLabels, ports: [{ name: "http", port: servicePort, targetPort: "http" }] },
  } satisfies ServiceProps;
  return { deployment, service, selector, metadata };
}

/** Render exactly two resources, each attributed to the JSX call site. */
export function HttpService(props: HttpServiceProps): readonly ApsidesElement[] {
  const { deployment, service } = httpService(props);
  return [makeElement(Deployment, deployment), makeElement(Service, service)];
}
