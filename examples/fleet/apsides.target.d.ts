/**
 * Editor contract for the module supplied by aps fleet compile.
 * The examples check this type against every resolved input. The
 * compiler sees only the signed plan's exact literal target.
 */
export declare const target: {
  readonly id: string;
  readonly application: string;
  readonly image: string;
  readonly clusterBinding: string;
  readonly domain: string;
  readonly namespace: string;
  readonly controlNamespace: string;
  readonly policyRef: string;
  readonly region: string;
  readonly hostname: string;
  readonly ingressClass: string;
  readonly tlsProfile: string;
  readonly replicas: number;
  readonly profile: {
    readonly target: string;
    readonly clusterBinding: string;
    readonly domain: string;
    readonly namespace: string;
    readonly namespaceUid: string;
    readonly sourceUid: string;
    readonly projectionUid: string;
    readonly epoch: number;
    readonly profileDigest: string;
    readonly publisherKey: string;
    readonly validUntil?: number;
  };
};
