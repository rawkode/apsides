# Apsides

Compiled reactive GitOps for Kubernetes.

Apsides uses Bun to compile TypeScript and TSX into a validated Kubernetes
plan. Publish static resources to Flux or Argo CD, or build a native Rust
controller for workloads that react to configuration changes. Event
handlers run in isolated V8 contexts with declared inputs, HTTPS hosts and
output `ConfigMap`s.

The implementation follows the [specification](docs/reference/SPEC.md).
**Apsides is not ready for production use.** Read the
[current status](docs/reference/STATUS.md) before relying on a build or test
result.

[Compile one application for seven targets](docs/guides/environment-delivery.md)
and compare two staging clusters with different DNS names, ingress classes
and replica counts. Rehearse an interrupted promotion without cluster access.
The [environment-first roadmap](docs/ROADMAP.md) links the implementation,
upstream GitOps examples and remaining release gates.

[Bring an existing release into TSX](docs/guides/gitops.md) with `aps import`.
Review it with `aps check` and `aps diff --desired`, then use `aps render` for
a GitOps owner. The isolated Kubernetes rehearsal covers Rawkode Academy's
bootstrap, three Academy roots and 16 Waddle roots at pinned commits.
The [Waddle release example](examples/waddle-next/README.md) turns five
locked values into a Kustomize root for Flux and tests both revisions
through a local OCI registry. Flux's source and Kustomize controllers
apply the release ConfigMap, promote it and roll it back. Its watch label
triggers the Waddle Next consumer, which reconciles all 21 objects against
a fixed source revision. Three pinned Tartan revisions exercise image
promotion, a change to the forge's repository allowlist, pruning and rollback.
[Choose a workflow](docs/guides/tool-choices.md) for an existing chart,
overlay or infrastructure project.

[Write Kubernetes policy in TypeScript](docs/guides/policies.md) for individual
components, generated CRDs or relationships across a release. Start with
`aps lint --file candidate.yaml` on an existing render. Add
[`--format sarif`](docs/guides/policies.md#show-policy-findings-in-code-review)
to show source locations in a code review. The
[guardrails example](examples/guardrails/README.md) combines application
rules with a separate platform check. A protected release job can
[require the approved plan and policy](docs/guides/gitops.md#publish-the-plan-you-reviewed)
before publishing.

[Hand replica counts to a Kubernetes autoscaler](examples/autoscaling/README.md)
without a GitOps sync resetting the count. Use `--profile application` on a
complete release to check scaling ownership, disruption allowances and
Service routing alongside the production checks.

Try the [twelve TypeScript decisions](examples/reactive/README.md) for
monitoring, promotion, blue-green and canary rollouts, previews and recovery.
The [verification guide](verification/README.md) explains how to replay their
safety checks and where the models stop.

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
compilation. The [IR contract](docs/reference/IR-CONTRACT.md) documents what
a program can declare; unsupported operations fail validation.

A relocatable CLI bundle is available through `cuenv task packageCli`; see
[CLI distribution](docs/reference/CLI-DISTRIBUTION.md) for installation and prerequisites.
With that bundle and Bun 1.5.0 on `PATH`, you can create, check, compile and
render a GitOps project without installing Rust, Cargo or a container engine.

## Local compiler

Install Bun 1.5.0, cuenv 0.94.0 and the Rust toolchain in `rust-toolchain.toml`.
From the repository root, prepare the Kubernetes types and build the CLI.
Compile a five-object application, check the platform's TypeScript rules
and render a Kustomize directory. These commands need no cluster credentials.

```sh
cuenv task install
cuenv task build
aps="$PWD/target/debug/aps"
work=$(mktemp -d)
"$aps" compile --source examples/guardrails/program.tsx --output "$work/plan"
"$aps" verify --artifact "$work/plan"
"$aps" lint --artifact "$work/plan" --profile production \
  --rules examples/guardrails/platform/rules.ts
"$aps" render --artifact "$work/plan" --directory "$work/stage"
cat "$work/stage/resources.yaml"
```

Use [`aps init --gitops --directory hello`](docs/guides/typescript-authoring.md#publish-a-static-service)
to start a service managed by Flux or Argo CD. For a service with a native
ConfigMap rollout reaction, use `aps init --directory hello`.
Use `aps preview` to check edits against an existing artifact before updating
the project lock. Run `cuenv task examples` for the local example suite.

For an [example run with disposable Kubernetes APIs](docs/guides/typescript-authoring.md#check-every-example),
use `cuenv task examplesApi`. To test the pinned [Academy and Waddle
inventories](docs/guides/gitops.md#academy-and-waddle-rehearsal), run
`cuenv task gitopsTest`. These tasks use the local API tools and Python fixtures.
`cuenv task sitesKind` checks both starters, guardrails, autoscaling,
the [reactive shop](examples/reactive/README.md) and the
[StatefulSet, DaemonSet, Job and CronJob examples](examples/workloads/README.md)
on a new disposable kind cluster. It checks HTTP, batch completion, replay,
scaling, drift repair and rollback. See the
[cluster prerequisites](docs/guides/typescript-authoring.md#test-the-sites-on-kind).

Use a fresh output directory for each build. Bun runs TypeScript, Oxc and
Rolldown. Author code runs twice in fresh QuickJS WebAssembly instances.
An SES compartment receives only the hardened build context. The compiler
compares independent bundles and evaluation results. Local compilation emits
the validated plan, effects, capabilities, deployment surface, test scenarios,
bundled event handlers, Rust controller source and an integrity manifest.
Review [changed fields and permissions](docs/guides/surface-diff.md) with
`aps diff --base <old> --head <new> --desired`.

## Build a native controller

For watches and event handlers, create a pinned [build profile](docs/reference/OCI-PACKAGING.md#complete-cli-build)
and save it as `apsides.build.json`. Prepare the Cargo cache, pinned `rusty_v8`
archive, cargo-cyclonedx and the builder and runtime images in Podman or
Docker. Then build and verify the web application's native release.

```sh
work=$(mktemp -d)
target/debug/aps build --source examples/web-application/program.tsx \
  --output "$work/native" --profile apsides.build.json
target/debug/aps verify --artifact "$work/native"
```

The build produces a Linux image, binary, SBOM and compiler closure.
`verify` checks local integrity and recomputes the plan. Approving provenance
and qualifying a release for production require separate checks.

CI deploys with `aps deploy`, using whatever Kubernetes identity the job has. The controller image holds the compiled graph, so nothing is stored on the cluster: the command creates the controller and access that covers its graph, waits until it has applied everything, and reports (`--cleanup audit`) or deletes (`--cleanup enforce`) what the program no longer declares. See [build and deploy](docs/guides/build-and-deploy.md#deploy).

`aps fleet` runs a protected protocol instead. CI prepares a short-lived Kubernetes identity through its normal authentication setup; Apsides owns artifact/policy checks and the resumable deployment protocol. The privileged CI deployer creates the next generation’s Roles and RoleBindings, deploys its controller image, and retires the previous writer. The runtime receives only its approved reconciliation capabilities; it does not manage RBAC or upgrade itself. The deployment review lists [required CI access](docs/reference/DEPLOYMENT-PERMISSIONS.md). CI can select an immutable OCI release with `APSIDES_RELEASE_REFERENCE`; see [artifact retrieval](docs/reference/ARTIFACT-RESOLUTION.md#deploy-from-an-immutable-reference). Configure `APSIDES_INVENTORY_DATABASE` with an absolute path for persistent SQLite storage; see [resource inventory](docs/reference/INVENTORY.md#deployment-connection). Deployment requires platform-owned trust, ceiling, identity and proxy qualification records, a Kubernetes server at or above the program's `minKubernetesVersion` (default 1.34), and binds the deploy to the reviewed `surface.json` digest; current live acceptance limits are listed in the implementation status.

## Implementation and verification

- `packages/kubernetes`: build-time TypeScript authoring.
- `packages/compiler`: source locking, CRD type generation, and the Bun, Oxc and Rolldown compilation driver.
- `crates/compiler-core`: strict IR validation, canonical identity, capability derivation, policy ceiling, rollout primitives, and the deployment surface with `aps diff`'s comparison and review policy.
- `crates/coordination`: claim, review, and audit records backing the deployment protocol.
- `crates/deploy`: provider-neutral transition planning and recovery predicates.
- `crates/cli`: compiler, release assembly/verification, and deployment entrypoint.
- `crates/inventory`: metadata-only resource inventory for managed identities.
- `crates/platform`: protected Kubernetes state, per-generation proxy transport and lifecycle execution.
- `crates/release`: release integrity, signed provenance, compiler closure and OCI verification.
- `crates/packaging`: the native build behind `aps build`: build context, network-less compile, image assembly, SBOM and compiler closure.
- `crates/container`: podman and Docker selection, command lines and output parsing, shared by the native build and the cluster tests.
- `crates/runtime`: native reconciliation, handler dispatch, the synchronous Landlock-locked startup, and an explicit disposable-cluster fixture boundary.
- `crates/engine`: the embedded V8 sandbox that runs event handlers, with its `fetch`, `writeOutput` and `log` operations and the Landlock lockdown primitives.
- `crates/test-cluster`: `aps test --cluster`, which runs a program's generated reactor cases on a disposable kind cluster.
- `crates/acceptance`: the acceptance suite, which deploys signed releases with `aps deploy` and `aps fleet transition` on kind.

The [toolchain choices](docs/reference/TOOLCHAIN.md) explain the Bun source compiler and OSS integrations. The [OCI packaging path](docs/reference/OCI-PACKAGING.md) vendors with Cargo, compiles in the pinned builder image under podman or Docker with no network, and assembles the image in `aps` itself.

The [current status](docs/reference/STATUS.md) distinguishes implemented behavior,
observed verification, and outstanding work. Full Kubernetes authorization,
workload readiness, deployment recovery, and enforced offline execution are not
yet qualified.

## Development tasks

Use cuenv 0.94.0 with the pinned schema in `cue.mod/module.cue`.
If CUE evaluation times out before a task starts on a CPU-limited machine,
prefix the command with `CUENV_EVAL_TIMEOUT=300`.

```sh
cuenv task build           # Build the CLI and its generated prerequisites
cuenv task authorCompilerTest # Test the @apsides/compiler integration
cuenv task authorCheck     # Typecheck the authoring package
cuenv task authorTest      # Test the authoring package
cuenv task runtimeTest     # Test the controller runtime and embedded V8 handler host
cuenv task runtimeCheck    # Lint the runtime and handler host, including tests
cuenv task docsDev         # Prepare and serve Astro documentation
cuenv task docsBuild       # Prepare, check and build the documentation
```

Generated code and schemas are ignored and must never be committed. Prefer the
configured tasks over lower-level commands from a fresh checkout. Commit
canonical sources, generators and dependency lockfiles. The docs content mirror
and static output are also ignored.

## License

Apsides is licensed under the [Apache License 2.0](LICENSE).
