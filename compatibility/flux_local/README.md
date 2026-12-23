# A TypeScript promotion through Flux

Run both exercises on a trusted disposable Linux x86-64 runner with no production credentials.

```sh
docker pull ghcr.io/stefanprodan/podinfo@sha256:fa2f27c1a8561097e5144bfc0853eba6054d743b68b03de4cad4675616ddefb0
cuenv task fleetFluxTest
```

## From a TypeScript decision to a Flux release

Use the [reactor prerequisites](../../examples/reactive/kubernetes/README.md),
the pinned Kubernetes API tools and Docker with access to GHCR. The task
downloads the [locked fixture set](../pins.py) and the three Flux v2.8.5
component images. It copies the binaries from stopped containers with no
network or mounts and [checks their SHA-256 digests](binaries.py) before launch.

1. A signed inbox publication drives the locked promotion function in V8.
   The [Git owner](../../examples/reactive/kubernetes/promotion.py) checks
   a competing branch change, requires a fresh review, publishes once and
   reopens the receipt after a lost acknowledgement.
2. [An operator overlay](reconcile.py) copies the local repository. It reads
   the committed pre-production HelmRelease, verifies the review render and
   adapts the source to the pinned Podinfo 6.17.0 chart inside that same
   repository. Redis and Helm test hooks are disabled. The source, applied
   Kustomization and generated HelmChart must agree on the full commit.
   The Helm release must report the expected version and values.
3. Source-controller v1.8.2, kustomize-controller v1.8.3 and helm-controller
   v1.5.3 install two replicas, promote to three and prune a marker. A dry-run
   by a competing manager must return 409. The drill stops all controllers
   and restarts source-controller with empty artifact storage. The old
   artifact URLs and Ready conditions can still be present in Kubernetes.
   Require a new reconciliation of the GitRepository and HelmChart before
   starting kustomize-controller and helm-controller. Then request a fresh
   reconciliation of the Kustomization and HelmRelease.
   Each object must report the matching `lastHandledReconcileAt`, current
   readiness and unchanged identity and spec. Recheck the promoted commit,
   live objects and Helm version before injecting drift. The drill then
   changes replicas to one. Flux must restore three automatically, without
   another request. A new rollback commit returns to two without replacing
   the Deployment, Service or HTTPRoute.
4. The checker compares the controller's [sorted YAML config digest](https://github.com/fluxcd/pkg/blob/chartutil/v1.22.1/chartutil/digest.go)
   to independently encoded fixture values. A chart can advance while the
   previous configuration is still deployed. A green condition alone cannot
   pass. Both observed generations, the latest release history and the live
   fields must match. Require the exact Git URL, Kustomization, chart path,
   tracking labels, Helm release annotations and expected field managers.
   Compare the entire Deployment, Service and HTTPRoute specifications to
   strict server dry-runs of the approved render. Allow only the API-assigned
   ClusterIP to differ. A changed read set causes a retry within the deadline.
   The [gate](../../scripts/fleet_drills.py) pins both the JSON and YAML
   digests for this specific overlay.

## One Git revision across two staging clusters

The [second exercise](staging_wave.py) uses two new API servers and
separate source, Kustomize and Helm controllers on each. It starts with
the upstream Flux [staging overlay](https://github.com/fluxcd/flux2-kustomize-helm-example/tree/4f1a5b1051b469108d1bdf0ebec6c814427e3834/apps/staging)
and the [fleet application](../../examples/fleet/program.tsx). The two
exercises have independent approvals and Git repositories.

| Target | Cluster ingress setting | Test Gateway | URL | Replicas |
| --- | --- | --- | --- | --- |
| stg-eu | nginx-internal | europe | https://shop.eu.staging.example.com | 2 |
| stg-us | gateway-us | america | https://shop.us.staging.example.com | 3 |

The cluster-owned ConfigMap supplies the local routing and scale. The
[adapter](overlay.py) explicitly maps each approved class to a Gateway
in `network-system`. It carries the public URL, Podinfo message, pinned
image, HTTP port and count into Helm values. It isolates the chart from
Redis and disables Helm test hooks. It renders twice, verifies the
service selector and every link from hostname to process, and commits
both directories and the pinned chart in one unreferenced Git object.

Each target's signed release digest covers that commit, its directory,
the chart pin, rendered objects, JSON values and the controller's YAML
configuration digest. The branch update requires both pending permits. After the last API
read, the owner checks the earlier deadline across both sites and rejects
a backward clock. Each staging POST or PUT rechecks the site's permit
and elapsed time immediately before dispatch. If the source response
arrives too late, the Kustomization stays absent. An accepted request
can still finish after expiry. This fixture does not revoke a running
Flux controller.
A dormant US Kustomization inserted at EU must be rejected before a
source is created. Initial enrollment refuses an existing object of
either kind. Updates in the first exercise require both original UIDs,
the prior revision and the exact path. This check assumes the local
harness is the only source and Kustomization writer. Kubernetes does
not provide an atomic transaction across these two objects.

Flux owns the `podinfo` namespace workload. No native application
controller writes those resources. The observer reads them by name,
checks the live ownership chain and compares the specs with server
dry-runs. The application probe launches one digest-pinned local
container per admitted replica with the verified chart command and
environment. It tests TLS, Host and the message bytes reported by each
instance, with a consistent Flux read before and after the HTTP probes.
An inconclusive read discards the entire sample. The observer allows
up to ten seconds to obtain a complete new sample. A different receipt
or failed HTTP probe rejects the observation immediately. The drill must
reject pre-production after EU alone, retain the exact EU receipt
through US activation, and verify fresh health from both sites under
one review. Only eligibility is tested. No downstream site is deployed.

Inspect `flux-staging.json` alongside `flux.json`. The gate checks the
source and chart versions, both values digests, both render digests,
six resource identities, independent certificates and replica pools, a
shared source artifact and a replay of the 12-entry signed journal.
The QA state, registry and approval keys are fixtures. The HTTPRoute
CRD is real. The named Gateways and public DNS are not provisioned.
Local forwarding and application probes leave Kubernetes scheduling,
Gateway status and the public dataplane untested.

## Scope and evidence

Each controller receives a separate namespace Role and temporary kubeconfig.
The API, artifact storage, Git and diagnostics listen on loopback. Only the
synthetic release namespace can be watched. The handler has no Git or Flux
credentials. A disposable runner must protect local unauthenticated listeners
and the temporary directory from other users.

Both reports appear under `work/fleet-evidence/flux-*/`. In `flux.json` the source
commit identifies the handler-approved change. Three distinct derived
commits identify the operator-owned experiment. The `restart` array lists
the four acknowledged resources in dependency order. The original receipt must
remain unchanged. The test disables Kubernetes workload waits because there
are no kubelets. It establishes Git reconciliation, drift correction and
resource identity. It leaves Pod health, Envoy routing, external Git access,
multi-tenancy and production authorization to separate qualification.
