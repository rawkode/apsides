# A TypeScript promotion through Flux

Run `cuenv task fleetFluxTest` on a trusted disposable Linux x86-64 runner.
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
   by a competing manager must return 409. After restarting all controllers
   with empty artifact storage, the drill changes replicas to one. Flux must
   restore three. A new rollback commit returns to two without replacing the
   Deployment, Service or HTTPRoute.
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

Each controller receives a separate namespace Role and temporary kubeconfig.
The API, artifact storage, Git and diagnostics listen on loopback. Only the
synthetic release namespace can be watched. The handler has no Git or Flux
credentials. A disposable runner must protect local unauthenticated listeners
and the temporary directory from other users.

Evidence appears under `work/fleet-evidence/flux-*/flux.json`. The source
commit identifies the handler-approved change. Three distinct derived
commits identify the operator-owned experiment. The original receipt must
remain unchanged. The test disables Kubernetes workload waits because there
are no kubelets. It establishes Git reconciliation, drift correction and
resource identity. It leaves Pod health, Envoy routing, external Git access,
multi-tenancy and production authorization to separate qualification.
