# Apsides

Compiled reactive GitOps for Kubernetes.

Apsides turns build-time TypeScript declarations into a validated resource and reaction plan and a native Rust controller. The controller reconciles declared resources, reacts to selected configuration changes, and runs declared event handlers in a sandboxed V8 isolate with only their declared inputs, HTTPS egress hosts and output `ConfigMap`s.

The implementation follows the [specification](docs/reference/SPEC.md).
**Apsides is not ready for production use.** Read the
[current status](docs/reference/STATUS.md) before relying on a build or test
result.

## Authoring

The [TSX example](examples/web-application/program.tsx) composes a reusable
[`Api` component](examples/web-application/api.tsx) inside a controller boundary:

```tsx
<Controller
  id="team-api-production"
  namespace="production"
  controlNamespace="apsides-system"
  clusterBinding="local-fixture"
  policyRef="platform/team-api"
  enforcement="api-bound"
>
  <Api
    name="api"
    namespace="production"
    image="docker.io/nginxinc/nginx-unprivileged@sha256:9b87ad3dd9f431c733f19dfb278c7eb3dba9dca381942c79818bb42f1a566a83"
  />
</Controller>
```

Components return Kubernetes resource elements. `useConfigMap` and `useSecret`
declare observations; a Deployment's `rolloutOn` prop connects opaque input
projections to the fixed native rollout operation. `<On>` and
`useHandlerOutput` declare an [event handler](docs/guides/event-handlers.md): a
locked TypeScript module the controller runs when an input changes, which may
call declared HTTPS hosts and write a handler output that can itself trigger a
rollout. Components run at build time, not in Kubernetes. The compiler supplies source locations, provenance and
separate synthetic test fixtures.

The [complete example guide](examples/web-application/README.md) explains source locking and
compilation. The [IR contract](docs/reference/IR-CONTRACT.md) documents the supported
resource subset; unsupported operations fail validation.

A relocatable CLI bundle is available through `cuenv task packageCli`; see
[CLI distribution](docs/reference/CLI-DISTRIBUTION.md) for installation and prerequisites.

## Local compiler

```sh
cargo build --locked -p cli
cargo fetch --locked
target/debug/aps compile --source examples/web-application/program.tsx --output work/apsides-compiled
target/debug/aps check --ir work/apsides-compiled/ir.json
target/debug/aps build --source examples/web-application/program.tsx --output work/apsides-native --profile apsides.build.json
target/debug/aps verify --artifact work/apsides-native
```

Use a fresh output directory for each build. The source path uses Oxc and Rolldown for compilation and Deno with denied filesystem, network, environment, subprocess, and remote-import permissions for evaluation. SES compartments constrain ambient JavaScript capabilities, and the compiler compares independent bundle and evaluation runs. Local compilation emits the validated IR, recomputed effects and capabilities, the `surface.json` deployment surface, generated scenario plan, bundled event handlers, Rust controller source, and an integrity manifest. `aps diff --base <old> --head <new>` compares two surfaces for review; see [surface diff in CI](docs/guides/surface-diff.md). The complete build uses a pinned [build profile](docs/reference/OCI-PACKAGING.md#complete-cli-build) that you write first — `apsides.build.json` is not shipped — plus the prepared Cargo cache, the pinned `rusty_v8` archive, podman or Docker with the pinned builder and runtime images, and cargo-cyclonedx to produce a Linux image, binary, SBOM, and compiler closure. `verify` checks local integrity and recomputes the plan; it does not establish production readiness.

## Deploy to a cluster

`aps deploy` compiles a program, builds its controller image (skipping the
build when nothing changed), makes the image available to the cluster and
applies the controller into the current kubeconfig context. It needs:

- podman or Docker (`APSIDES_CONTAINER_ENGINE` selects), with the pinned builder
  image (`scripts/builder-image/reference`) and runtime base image
  (`scripts/runtime-base/reference`) already pulled — the build never pulls;
- cargo-cyclonedx 0.5.9 on `PATH`;
- kind on the same engine for local clusters, or `--image <repository>` to push
  the image to a registry for any other cluster;
- a Kubernetes server at or above the program's `minKubernetesVersion` (1.34
  by default) behind an HTTPS endpoint with verified TLS.

The quick path on a local kind cluster, with the kind node image the
repository pins:

```sh
kind create cluster --image kindest/node:v1.34.3@sha256:08497ee19eace7b4b5348db5c6a1591d7752b164530a36f855cb0f2bdcbadd48

# Create the inputs the program observes (see the example's README).
kubectl create namespace production
kubectl -n production create configmap external-settings --from-literal=THEME=blue
kubectl -n production create secret generic database-credentials --from-literal=PASSWORD=demo-only

target/debug/aps deploy --source examples/web-application/program.tsx

kubectl -n apsides-system rollout status deployment/apsides-team-api-production
kubectl -n production rollout status deployment/api
```

The controller runs as ServiceAccount `apsides-<domain>` with one Role per
namespace holding exactly the RBAC rules its capabilities need. `--dry-run`
prints the objects instead of applying them. See
[build and deploy](docs/guides/build-and-deploy.md#deploy) for every object it
applies, image delivery outside kind and how to remove a program.

## Implementation and verification

- `packages/kubernetes`: build-time TypeScript authoring.
- `packages/compiler`: source locking, CRD type generation, and the Oxc/Rolldown/Deno compilation driver.
- `crates/compiler-core`: strict IR validation, canonical identity, capability derivation, policy ceiling, rollout primitives, and the deployment surface with `aps diff`'s comparison and review policy.
- `crates/cli`: the `aps` commands: compile, build, test, verify, release assembly, diff and deploy.
- `crates/release`: release assembly and integrity, compiler closure and OCI verification.
- `crates/packaging`: the native build behind `aps build`: build context, network-less compile, image assembly, SBOM and compiler closure.
- `crates/container`: podman and Docker selection, command lines and output parsing, shared by the native build and the cluster tests.
- `crates/runtime`: native reconciliation, handler dispatch, the synchronous Landlock-locked startup, and an explicit disposable-cluster fixture boundary.
- `crates/engine`: the embedded `deno_core`/V8 sandbox that runs event handlers, with its `fetch`, `writeOutput` and `log` operations and the Landlock lockdown primitives.
- `crates/test-cluster`: `aps test --cluster`, which runs a program's generated reactor cases on a disposable kind cluster.

The [toolchain choices](docs/reference/TOOLCHAIN.md) explain the Oxc/Deno and OSS integrations. The [OCI packaging path](docs/reference/OCI-PACKAGING.md) vendors with Cargo, compiles in the pinned builder image under podman or Docker with no network, and assembles the image in `aps` itself.

The [current status](docs/reference/STATUS.md) distinguishes implemented behavior,
observed verification, and outstanding work. Workload readiness and enforced
offline execution are not yet qualified.

## Development tasks

Use cuenv 0.56.1 with the pinned schema in `cue.mod/module.cue`:

```sh
cuenv task build           # Build the CLI and its generated prerequisites
cuenv task authorCompilerTest # Test the @apsides/compiler integration
cuenv task authorCheck     # Typecheck the authoring package
cuenv task authorTest      # Test the authoring package
cuenv task docsDev         # Prepare and serve Astro documentation
cuenv task docsBuild       # Prepare, check and build the documentation
```

Generated code and schemas are ignored and must never be committed. Prefer the
configured tasks over lower-level commands from a fresh checkout. Commit
canonical sources, generators and dependency lockfiles. The docs content mirror
and static output are also ignored.
