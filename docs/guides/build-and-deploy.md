---
title: Build and deploy
description: Move from TypeScript source to a controller image running in your cluster.
---

The CLI has separate commands for compiling source, building the native
controller image, checking local artifact integrity, testing the program on a
disposable cluster and deploying it into the cluster your kubeconfig points at.

## Command map

| Command | Establishes | Does not establish |
| --- | --- | --- |
| `aps compile` | validated IR, plan, capabilities, `surface.json`, handler bundles and generated controller source | a deployable image |
| `aps diff` | what changed between two `surface.json` files, and which review-policy rules the change triggers | that the head surface is the one later deployed |
| `aps build` | pinned Linux binary, OCI archive, SBOM and compiler closure | that the image runs correctly in a cluster |
| `aps test` | the program's generated semantic scenarios; cases that need a cluster are reported unsupported | cluster behaviour |
| `aps test --cluster` | every generated reactor case of a fixture release, run against its controller on a disposable, egress-denied kind cluster | production image behaviour or application behaviour |
| `aps verify` | local artifact integrity and recomputed plan | runtime behaviour |
| `aps release` | an unsigned release directory from a build, the input `aps test --cluster` takes | anything about the cluster |
| `aps deploy` | the program compiled, built, its image available to the cluster, and its controller objects applied and rolled out in the current kubeconfig context | application workload readiness |

## Compile and build

```sh
cargo build -p cli

target/debug/aps compile \
  --source examples/web-application/program.tsx \
  --output work/apsides-compiled

# First prepare a build profile using the contract below, then:
target/debug/aps build \
  --source examples/web-application/program.tsx \
  --output work/apsides-native \
  --profile /path/to/apsides.build.json

target/debug/aps verify --artifact work/apsides-native
```

`aps compile` also writes `surface.json`, the reviewable deployment surface:
permissions, Secrets read, managed resources, inputs, reactions, images,
event handlers, their egress hosts and outputs, risks and the domain's minimum
Kubernetes version. Compare two of them with `aps diff`; see
[Surface diff in CI](/guides/surface-diff/). Each declared
[event handler](/guides/event-handlers/) is bundled into
`controller/src/handlers/` and embedded in the controller binary.

Every output directory must be fresh. A build profile is not checked in: prepare
one with the exact fields documented in [OCI packaging](/reference/oci-packaging/#complete-cli-build).
The complete build also requires podman or Docker with the pinned builder and
runtime images in its local image store, offline Cargo inputs and the configured
`cargo-cyclonedx` executable. It uses podman when `podman` is on `PATH` and
Docker otherwise; set `APSIDES_CONTAINER_ENGINE` to `podman` or `docker` to
choose. `aps` prepares the build context, assembles the image and writes the
SBOM and compiler closure itself; only the cargo compile runs in a container,
from the builder image with no network. The controller embeds V8 through
`deno_core`; the build fetches the pinned `rusty_v8` static archive once,
verifies its SHA-256, and records it in the build inputs and SBOM, because the
compile has no network. See
[OCI packaging](/reference/oci-packaging/#the-pinned-rusty_v8-archive). It emits
`build-result.json`, `image/controller.oci.tar`,
`linux-binary/apsides-controller`, `sbom/sbom.json` and `build-inputs.json`,
and keeps the build context beside the output as `<output>.native-context`.

By default the compile reuses a cargo target directory cached under
`$APSIDES_BUILD_CACHE`, else `$XDG_CACHE_HOME/apsides/build`, else
`~/.cache/apsides/build`, so a rebuild recompiles only what changed.
`--cache disabled` compiles in a fresh target directory that is removed
afterwards; only such builds count as reproducibility evidence. The cache is
not pruned automatically.

## Run the reactor tests on a cluster

`aps test --cluster` runs every generated reactor case against the program's
own controller. It takes a fixture release — `aps build --mode fixture`
assembled into an unsigned release directory with `aps release`, as
`scripts/reactor_fixture.sh` does — and an OCI archive of the workload fixture image
built from `scripts/fixture-image`:

```sh
# podman; with Docker, tag apsides-fixture:local and run `docker image save`.
podman build --pull=never --network=none --tag docker.io/library/apsides-fixture:local scripts/fixture-image
podman image save --format oci-archive --output work/fixture-image.tar docker.io/library/apsides-fixture:local

target/debug/aps test --cluster \
  --release path/to/fixture-release \
  --fixture-image work/fixture-image.tar \
  --output work/reactor-results
```

It creates a kind cluster named `aps-test-…` from the pinned Kubernetes v1.34.3
node image, with its kubeconfig in a private temporary directory, and never
reads your current context. The node image and
`nginxinc/nginx-unprivileged:alpine@sha256:d908…` (the controller's loopback
proxy, the egress sentinel and the probe Pods) must already be pulled; nothing
is fetched during the run. Images are imported into the node by digest, and the
controller runs in fixture mode with a token for its generated `ServiceAccount`
that expires shortly after the run's own deadline. Programs that manage custom
resources pass each CRD manifest with its own `--crd` flag.

kind runs on podman when `podman` is on `PATH` and on Docker otherwise; set
`APSIDES_CONTAINER_ENGINE` to `podman` or `docker` to choose. The node and
proxy images must be in that engine's image store, and
`scripts/reactor_fixture.sh` builds the workload fixture image with the same
engine. Rootless podman works: the offline gate then uses the node's nft
`iptables` backend, because the legacy one is unavailable there.

Before creating the cluster the runner requires the host kernel to list
`landlock` in `/sys/kernel/security/lsm`: kind nodes share the host kernel, and
every generated controller locks itself down with Landlock at startup. The
controller runs in fixture mode, which checks its embedded event handler
bundles but does not execute handlers, so these cases do not exercise handler
behaviour.

### The offline gate

After the images are imported, the runner blocks egress inside every kind node
container with an `iptables` chain placed first in `OUTPUT` and `FORWARD`. It
lets through loopback, the node's own addresses, established connections and
the cluster's Pod (`10.244.0.0/16`) and Service (`10.96.0.0/16`) ranges, and
rejects everything else. It also refuses Docker's embedded DNS resolver, and
podman's resolver on the network gateway falls to the final `REJECT`, so
external names do not resolve. This applies to the node's containerd and
kubelet and to every Pod. Deny-all `NetworkPolicy` then isolates the workload
and control namespaces, and the controller may reach only the API server.

Each claim is a named probe in `results.json`. A probe that must fail has a
positive control that uses the same method and must succeed:

| Probe | From | Expected |
| --- | --- | --- |
| `node-external-tcp` | node | blocked, and the chain's `REJECT` counter must move |
| `node-external-dns` | node | blocked |
| `node-registry-pull` | node, `crictl pull` of an image it lacks | blocked |
| `node-api-server-service` | node, same TCP method | reachable |
| `pod-sentinel-before-policies` | Pod, before any policy | reachable |
| `pod-sentinel-by-dns`, `pod-api-server-service` | Pod without a policy, after policies apply | reachable |
| `pod-external-tcp`, `pod-external-dns` | Pod without a policy | blocked |
| `workload-pod-sentinel` | Pod in the workload namespace | blocked, retried for up to a minute because the CNI applies a `NetworkPolicy` to a new Pod only after it sees that Pod; the result records the attempts |
| `workload-pod-external-tcp` | Pod in the workload namespace | blocked |
| `controller-sentinel`, `controller-external-tcp` | the controller Pod's proxy | blocked |
| `node-external-tcp-after-cases` | node, after the last case | blocked |

The gate fails if any probe is missing or does not match. It isolates the
cluster from the network; it does not isolate the container host.

### Results and exit status

The output directory holds:

- `results.json`: the report (`apsides.dev/reactor-report/v1`), described below.
- `junit.xml`: one test case per generated case.
- `controller.log`, `egress-canary.log` and `diagnostics/`: controller logs,
  including restarted containers, and object state (never Secrets).
- `semantic-results.json`, `test-seed.json` (input keys, never values) and
  `canary-scan.json`.
- `kubeconfig`: with `--keep-cluster` only, the kept cluster's admin
  kubeconfig, readable only by you.

Before anything is written, every file is scanned for the synthetic secret
values and the fixture rollout key, and any occurrence is replaced by
`[REDACTED]`. The scan counts occurrences and any canary too short to search
for, and fails the run if it finds a leak.

`results.json` records:

| Field | Contents |
| --- | --- |
| `status`, `clean`, `failure` | `passed`, `failed` or `interrupted`; `clean` only when it passed and the cluster was deleted; `failure` is `cases`, `infrastructure` or `interrupted` |
| `runner` | `aps` version, kind version, the container engine and its version, the pinned node image and its local image ID, the proxy image and its config digest |
| `artifact` | release, fixture IR, production IR and overlay digests, the controller image and its config, and the workload fixture image config |
| `cluster` | name, disposition (`deleted`, `kept`, `delete-failed` or `not-created`), Pod and Service ranges, and the exported kubeconfig when kept |
| `isolation` | whether the node rules are installed, every network probe, the controller credential check, image import and the token lifetime |
| `checks` | `offline-gate`, `controller-credential`, `cluster-cleanup`, `reactor-cases`, `secret-canary-scan` and `reaction-mutation-check`, each with typed assertions |
| `summary` | case counts by status |
| `cases` | per generated case: reaction, source location, scenario, layer, inputs, fixture, release and overlay digests, status, evidence, typed assertions and duration |
| `error`, `limitations` | the run-level error, if any, and what the run does not establish |

The reaction-mutation check applies each mutation to the independent revision
oracle's model: the reaction's contribution removed, and each input only that
reaction selects ignored. The live revision must differ from every mutated
expectation. The controller itself is not mutated.

`aps test --cluster` prints progress to stderr and exits with:

| Code | Meaning |
| --- | --- |
| 0 | every check passed; with `--keep-cluster` the run is reported as not clean |
| 1 | a reactor case, the canary scan or the mutation check failed |
| 2 | the command line was invalid |
| 3 | infrastructure: the container engine, kind, images, isolation, credentials or cleanup failed, so the cases prove nothing |
| 130 | interrupted by SIGINT or SIGTERM; the cluster is still deleted and the report written |

The cluster is deleted at the end, including after an interruption, unless
`--keep-cluster` is given. `cuenv task reactorClusterTest` runs the whole path
on `examples/web-application`.

## Deploy

```sh
aps deploy [--source <program.tsx>] [--output <dir>] [--profile <apsides.build.json>] [--image <repository>] [--dry-run]
```

`aps deploy` compiles the program (`--source` defaults to `program.tsx`), builds
the controller image and runs it in the cluster of the current kubeconfig
context.

### Build

The build is the same pipeline as `aps build`. Its output directory defaults to
`.apsides/deploy` next to the source file, for example
`examples/web-application/.apsides/deploy`; `.apsides/` is git-ignored. When the
previous build in that directory has the same inputs — the IR, the source
compiler inputs, the build profile and the `aps` packaging sources — the build
is skipped.

With `--profile`, that build profile is used. Otherwise `aps` writes one into
the output directory from the checkout's pins: the builder image in
`scripts/builder-image/reference`, the runtime base in
`scripts/runtime-base/reference`, the host's architecture (`linux/amd64` or
`linux/arm64`) and `cargo-cyclonedx` found on `PATH`. The build still needs
podman or Docker (`APSIDES_CONTAINER_ENGINE` selects) with the builder and
runtime base images already pulled, because the build never pulls, and
cargo-cyclonedx 0.5.9.

### Image delivery

- When the current context is a kind cluster (a context named `kind-<name>`),
  `aps` imports the image archive into every node of that cluster, using kind on
  the same container engine, as `localhost/apsides/<domain>@sha256:…`.
- Otherwise `--image <repository>` is required: `aps` loads the archive into
  the container engine, pushes it to that repository and references the pushed
  image by digest.

With neither a kind context nor `--image`, the command fails and says so.

### Applied objects

`aps deploy` requires an HTTPS API endpoint with verified TLS. It checks that
the server version is at least the domain's `minKubernetesVersion` (`1.34`
unless the program raises it) and that every API the program's capabilities
need is served. It then server-side applies, with field manager `aps-deploy`:

| Object | Name and contents |
| --- | --- |
| `Namespace` | the control namespace and every workload namespace the program uses |
| `ServiceAccount` | `apsides-<domain>` in the control namespace |
| `Role` and `RoleBinding` | `apsides-<domain>` in each namespace, with exactly the RBAC rules derived from the program's capabilities, plus `get` on its rollout-key Secret when the program has an observed sensitive input |
| `ConfigMap` | `apsides-<domain>-config`, holding the controller's `config.json`: production mode, IR digest, poll and backoff intervals, diagnostics bound to `0.0.0.0:8080` |
| `Secret` | `apsides-rollout-key-<domain>` (`keyId` and 32 random bytes), only when the program has an observed sensitive input, and only created when absent |
| `Deployment` | `apsides-<domain>`: one replica, `Recreate` strategy, non-root user 65532, read-only root filesystem, seccomp `RuntimeDefault`, all capabilities dropped, `/livez` and `/readyz` probes on port 8080, and a memory limit derived from the largest handler heap |

Every object carries the labels `app.kubernetes.io/managed-by: aps` and
`apsides.dev/domain: <domain>`. Roles and RoleBindings with those labels that
the program no longer needs are deleted; namespaces are never deleted.
`aps deploy` waits up to five minutes for the Deployment rollout and prints a
JSON report.

`--dry-run` builds if needed and prints the rendered objects as a JSON `v1`
`List` without contacting the cluster or loading or pushing the image. The
rollout-key Secret, which is generated at deploy time, is listed as
created-if-absent rather than printed with key material.

### The running controller

The controller runs in the cluster with its ServiceAccount token. It creates
declared objects that are absent and updates only objects it already owns
through its field manager; it applies `ConfigMap`s, runs event handlers,
evaluates rollouts and watches its inputs.

### Removing a program

There is no undeploy command. Delete the objects by label in the control
namespace and each workload namespace:

```sh
kubectl delete deployment,configmap,secret,serviceaccount,role,rolebinding \
  --namespace <namespace> --selector apsides.dev/domain=<domain>
```

Namespaces are left in place; delete them separately if nothing else uses
them.
