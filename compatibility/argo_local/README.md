# Argo CD reconciliation on a private Kubernetes API

**Partner-executed research.** This drill runs the Argo CD v3.3.8 application
controller and repository server, Helm 3.19.4 from that image, Redis 8.2.3,
a read-only smart HTTP Git server, kube-apiserver v1.34.3 and etcd v3.6.5.
It exercises real Git fetches, manifest generation, application comparison,
automatic sync, pruning and self-healing. A separate test identity supplies
Deployment status. **No Pods run.**

## Triggering a change from TypeScript

Run `cuenv task fleetArgoTest` from the repository root on a compatible
worker. The task provisions both caches and runs the locked V8 bundles via
[the reactive API harness](../../crates/cli/tests/reactive_api.rs). Its
[capacity advisor](advisor.py) uses the observed guestbook image digest and
two current replicas. A delegated autoscaling input must hold. For a fixed
workload the [TypeScript policy](../../examples/reactive/handlers/capacity.ts)
proposes three replicas for a scheduled 285 requests per second at a budget
of 100 per replica. The input is synthetic. It exercises the warm-up
decision without a benchmark.

The private Git owner checks the source and output versions, deadline,
target identity and absence of an HPA before publishing and selecting
the next review. It repeats the guard after each Application read,
including every conflict retry, before submitting a conditional patch.
These checks cannot make external state atomic with the API request.
A refusal after the Git write leaves the Application on its old pin.
Only the local Git owner writes the chart. Argo owns the
deployment. The handler cannot patch it and the sync identity cannot patch
a handler output. After self-healing, the original proposal is stale. The
[report gate](../../scripts/fleet_drills.py) checks the guestbook digest,
review commit chain, values, decision and generation sequence. See
`work/fleet-evidence/argo-*/argo.json` and the sibling `passed` marker.

The standalone commands below run the same controller transitions with an
explicit three-replica fixture. Only the integrated task exercises the
TypeScript path. Normal CI includes the offline checks. The namespace
requirement makes the live task opt-in on a suitable runner.

## Runner and commands

Use a disposable, trusted, non-root Linux x86-64 worker with Python 3.12,
PyYAML 6 with libyaml, Git, OpenSSL 3, GnuPG including `gpgconf`, iproute2
and util-linux. The tested versions included util-linux 2.41.5 and
GnuPG 2.4.7. Put the [API binaries](../../examples/fleet/previews/README.md)
on PATH. Use a short, executable local temporary directory with at least
1 GiB free in addition to the compatibility cache.

The kernel and runner profile must permit unprivileged user and network
namespaces, the same-UID mapping, capability dropping, a child subreaper
and procfs namespace inspection. A runner that blocks these operations
cannot qualify this drill. Choose a compatible worker. Keep the host's
security policy intact.

From the repository root, provision both caches once with network access.
The first command below uses the existing [partner downloads](../README.md).
Skip the corresponding fetch when a complete cache is already available.

```sh
export APSIDES_COMPAT_CACHE="$PWD/work/compatibility/cache"
export APSIDES_ARGO_CACHE="$PWD/work/compatibility/argo-cache"
python3 -B compatibility/fetch.py --cache "$APSIDES_COMPAT_CACHE" --live
python3 -IB compatibility/argo_local/images.py --cache "$APSIDES_ARGO_CACHE"
```

Run the offline controls and the API drill with no external network
dependency. The live command returns one compact JSON document on success.

```sh
python3 -IB compatibility/argo_local/test_argo_local.py
python3 -IB compatibility/argo_local/run.py \
  --cache "$APSIDES_COMPAT_CACHE" --images "$APSIDES_ARGO_CACHE"
```

[The OCI reader](images.py) starts at the two [checked-in index digests](../pins.py).
It verifies the Linux amd64 manifests and selected layers, including Redis's
musl loader and libraries. It fetches about 122 MiB from Quay and public ECR.
The offline run rechecks the hashes, then copies only named regular files
into a fresh private directory. A damaged cache stops the run. Rebuild a
bad cache in an empty directory.

## Isolation and authority

- [The launcher](sandbox.py) creates private user and network namespaces
  under the caller's UID. It retains namespace capabilities only to enable
  the new loopback interface. It drops all capability sets and sets
  `no_new_privs` before the Python worker starts. The worker verifies the
  network namespace changed, loopback is the only interface and capabilities
  are empty. This isolates the controller's metrics listener, which exposes
  a port setting without a listen-address setting in this release.
- Redis requires a temporary password from private files. Repository RPCs
  use strict TLS with a throwaway CA. Git serves only the local review
  repository on loopback. The lab uses private temporary homes, a restricted
  process environment and the [disposable API](../../examples/fleet/lab/control_plane.py).
  It consumes no caller kubeconfig, Docker daemon or registry credentials.
  The processes share one trusted OS identity. Do not run untrusted charts
  or plugins here.
- [Bootstrap](fixture.py) loads the three CRDs and namespaced controller
  Role from the verified install manifest. The controller receives only
  its dedicated kubeconfig. Its target cluster Secret contains a different
  synthetic identity scoped to Services, Deployments and ConfigMaps in
  `helm-guestbook`. The AppProject permits the private repository, that
  destination and those kinds. The monitor can update only the named
  Deployment's status. The fault injector can patch only that Deployment.
  Cross-scope requests must receive HTTP 403.

## Checks and recorded evidence

[The drill](evidence.py) renders the pinned upstream guestbook Application
and reuses the [partner chart overlays](../live.py). The namespace already
exists. The lab selects background prune because it has no foreground
garbage collector. It pins the Application source to each local Git commit
in turn and keeps automated sync, self-healing and prune enabled.

| Step | Required observation |
| --- | --- |
| Initial review | Two replicas, a Service and a tracked marker ConfigMap. |
| Remove the required values file | Argo reports `ComparisonError` and unknown sync state for that source. The three live objects remain byte-equivalent as parsed JSON. |
| Restore values and change count | A new commit requests three replicas. Argo prunes the retired marker. |
| Inject one replica | A fresh automated operation restores three without replacing the Application, Deployment or Service. |

Each successful checkpoint requires the exact requested and compared
source, destination, reported Git revision, successful operation revision,
healthy sync, expected inventory and Argo tracking. The reader checks
the full Deployment and Service specs against strict API dry-runs, with
the allocated ClusterIP handled independently. It rechecks the read set
and requires a newer automated operation at or after each trigger within
the deadline. It also checks UIDs and current simulated readiness. The offline tests reject stale or manual operations,
foreign inventory, modified source, shared networking and damaged blobs.

Three local runs returned the same commit sequence, Deployment generations
`[1,2,3,4]` and replica counts `[2,3,1,3]`. The report labels readiness
`simulated`. These runs establish no scheduler, kubelet, traffic, hosted Git,
production RBAC or actual availability result. The separate [kind acceptance
suite](../README.md) covers a larger deployment. On failure the drill stops
and discards the temporary control plane. Diagnose the failed stage using
the redacted diagnostics and rerun on a clean worker.
