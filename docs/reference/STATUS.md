# Apsides implementation status

Apsides targets the [specification](SPEC.md) (version 0.3). Existing `apsides.dev` identifiers are its active wire names.
Apsides is **not ready for production use**. Unit tests and the reactor cases
of `aps test --cluster` on disposable kind clusters establish narrower
properties.

## Implemented

### Authoring, compilation, and runtime

- `aps init` creates a starter project with Deno and TypeScript configuration.
  `aps crds fetch` generates ignored, importable types from a pinned CRD source.
  `cuenv task authoringEditorCheck` verifies a fresh CloudNativePG import through
  Deno's language server: nested type and JSX completions, hover documentation,
  zero valid-document diagnostics, and rejection of invalid fields and types.
- `cuenv task packageCli` builds a relocatable macOS/Linux CLI prefix with
  compiler dependencies and the native build source closure: the Rust sources
  `aps build` records as its packaging code and the runtime base and
  `rusty_v8` pins. Distribution builds verify the exact asset tree against a
  manifest digest embedded in the executable, and `aps build` additionally
  checks that the packaging sources there are the ones the executable was
  built from. Unit tests in `crates/cli/src/assets.rs` check that an added,
  changed or removed asset fails verification, including the compiler, SDK,
  lockfile, a linked dependency, the runtime crate and the runtime base pin,
  and that the restored tree passes again. `cuenv task packageCliTest` covers
  the packaging script. No test runs a relocated bundle with checkout reads
  denied.
- Imported namespaced resources retain their explicit plural, scope and schema
  digest through compilation and the deployment surface. Force apply remains a
  per-resource choice recorded as a surface risk, including custom
  resources. Managed Secrets remain unsupported; Secret inputs are observed.
- `@apsides/kubernetes` provides the bounded TSX authoring surface for Controllers,
  ConfigMaps, Services, Deployments, declared inputs, rollout reactions, and
  event handlers (`<On>`, `useHandlerOutput`). IR schema `apsides.dev/ir/v2`
  carries `handlers`, `outputs`, `output`-mode inputs and
  `domain.minKubernetesVersion`; see the [IR contract](/reference/ir-contract/).
- The compiler bundles each handler module from the source lock, twice, and
  requires identical bytes; validation rejects Secret or sensitive handler
  inputs, self-reads, cyclic handler graphs, second writers of an output,
  invalid egress hosts and budget overruns (16 handlers, 16 egress hosts, 256
  egress rows, 30 s, 64 MiB, and a `maxQueueDepth` below the handler count). `crates/compiler-core/tests/handlers.rs` covers
  each rule. `aps compile` type-checks every handler module in strict mode
  against the ECMAScript library and `@apsides/kubernetes/handler`'s
  declarations, checks each export against the event its `<On>` produces,
  narrows `apsides.writeOutput`'s output id to the handler's declared outputs,
  rejects references to `SharedArrayBuffer`, and `crates/engine/tests/host_api.rs` pins the engine's
  globals to those declarations.
- The compiler locks the complete author module closure, typechecks it, evaluates
  it with denied ambient permissions, validates strict canonical IR, and derives
  effects, capabilities, source metadata, and required reactor cases.
- Complete builds produce a Linux controller binary, OCI archive, SBOM, compiler
  closure, build-input record, and integrity manifest. `aps` runs the whole
  native build itself; only the cargo compile runs in a container, a
  `--network=none` run of the pinned builder image under podman or Docker.
  The embedded V8 comes from a pinned `rusty_v8` static archive fetched before
  the network-less compile run, verified by SHA-256 and recorded in the SBOM
  and build inputs.
- `aps compile` writes `surface.json` (`apsides.dev/surface/v1`), including
  `handlers`, `egress`, `outputs` and `kubernetes.minVersion`. `aps diff`
  compares two surfaces and applies an optional review policy
  (`apsides.dev/surface-policy/v1`); `crates/compiler-core/tests/surface*.rs`
  cover derivation, diffing, Markdown and policy rules.
- The native controller reconciles its fixed resource set through conditional
  Server-Side Apply. It cannot expand its approved scope.
- Declared handlers run in production mode in the `engine` crate, embedded by
  `runtime`: one fresh, jitless V8 isolate per invocation, without WebAssembly
  or `SharedArrayBuffer`, with heap and `ArrayBuffer` caps and a watchdog
  timeout that also stops code that never yields. The only host API is
  `apsides.fetch` (HTTPS to the handler's declared host and port, resolved by
  a dedicated `hickory-resolver` and dialled only at global unicast addresses,
  redirects returned rather than followed, size, concurrency and total-byte
  caps), `apsides.writeOutput` and `apsides.log`. `crates/engine/tests` covers
  the sandbox, the ops and the address classifier against local fixture
  servers.
- The runtime computes each handler's input revision every cycle, coalesces
  queued events to the latest revision, dispatches at most one invocation per
  cycle at global concurrency 1, and only once the handler's outputs were
  applied in that cycle (`handler-output-not-ready` otherwise) and every
  upstream handler whose output it reads is settled, with all of that
  upstream's outputs recording one revision (`handler-upstream-pending`
  otherwise). Handlers chain from TSX through a handler output's `.changed`
  event and as `<On inputs>`. A full queue
  reports `handler-queue-overflow`; failures report
  `handler-invocation-failed:<CODE>` and retry with backoff (at-least-once
  delivery). Output writes are buffered and committed after success as one
  server-side apply per output under field manager
  `apsides-handler-<domainId>`, UID-bound and through the same authority and
  claim re-check reconciler mutations use, with the
  `apsides.dev/handler-input-revision` annotation that seeds the revision after
  a restart. The controller refuses to start unless its embedded bundles match
  the IR. Fixture mode verifies bundles but does not execute handlers. The
  controller Pod's memory limit is derived from the largest declared handler
  heap.
- The generated controller's `main` is synchronous: `runtime::start` reads
  every file it will ever need (the startup config; the proxy client
  CA/cert/key and `/etc/resolv.conf` in production, or the fixture
  kubeconfig) and converts the proxy identity into the in-memory shapes
  `kube::Config` takes, so no file path is handed to `kube`. It reads
  `available_parallelism()` for the tokio worker count, then applies a
  deny-all Landlock ruleset to the main thread, failing closed if more than one
  thread already exists, and only then initialises the V8 platform (with
  `v8::V8::set_entropy_source` wired to the `getrandom(2)` system call) and
  builds the tokio runtime. The production Kubernetes client reaches the proxy
  Service by its short hostname through a `hickory-resolver` connector
  configured with `resolv.conf`'s `search`/`ndots` directives, read before
  lockdown.
- `strace` of a locked-down controller shows the remaining filesystem reads
  after lockdown, each denied and each falling back to a file-free source:
  glibc's CPU count (`/sys/devices/system/cpu/online`, then `/proc/stat`)
  falls back to the CPU affinity mask; each new thread's stack-bounds probe
  (`/proc/self/maps`) falls back to `__libc_stack_end`; a TSC calibration
  probe (`/sys/devices/system/cpu/cpu0/tsc_freq_khz`) is ignored; and V8's own
  worker-pool sizing inside `deno_core::runtime::setup::init_v8` reads
  `/proc/self/cgroup` and falls back to the affinity mask. Replacing that last
  call would need `deno_core`'s private platform internals, so it is left in
  place.
- An unsupported or unenforced Landlock lockdown fails startup closed; the
  fixture-only `allowNoLandlock` startup-config flag is the sole exception and
  does not exist in production configuration. A partially enforced ruleset --
  the normal state on kernels older than Linux 7.1, whose effective ABI V7
  lacks only `ResolveUnix` of the requested rights -- counts as enforced and is
  reported at `/status` as `landlock-partial`, distinct from `landlock`.
  `aps test --cluster` and the acceptance suite check the host kernel's
  `/sys/kernel/security/lsm` for `landlock` before creating a kind cluster,
  since kind nodes share the host kernel.
- Runtime diagnostics retain completed-cycle blocked counts and specific reasons
  throughout reconciliation backoff. `/status` includes up to 256 `conditions`
  containing only `resourceId` and `reasonCode`, plus a `fieldOrVersionConflicts`
  count. A Kubernetes 409 is not classified more narrowly as an SSA ownership
  conflict. Operational failures replace those with a pending cache state and
  their own reason, clearing the per-target list and conflict count. `/readyz` stays unavailable while
  degraded; a clean cycle restores readiness. These probes describe the
  controller, not application workload health.
- The field-manager conflict cases `aps test --cluster` generates check that
  a competing manager's field is reported as a conflict and not forcibly taken
  over. They check controller diagnostics for the fixture, not workload health.

### Releases

- A release manifest (`apsides.dev/release/v2`) binds the compiler closure,
  native binary, OCI image, SBOM, production IR, reactor test plan and fixture
  coverage catalogue. `aps release` assembles it unsigned; it is the input of
  `aps test --cluster`. It carries no test results.
- A release records the digest of its canonical `surface.json`; verification
  recomputes the surface from the release's IR and rejects a differing or
  non-canonical document.
- Per-program behaviour is checked by `aps test`. On its own it runs the
  generated semantic scenarios and reports scenarios that need a cluster as
  unsupported, which fails the command. `aps test --cluster` runs every
  generated case of a fixture release on a disposable kind cluster
  (`crates/test-cluster`). Egress is blocked inside the kind node as well as by
  `NetworkPolicy`, and named probes show external addresses, names and registry
  pulls fail while cluster DNS, Services and the API server still work. The
  reaction-mutation check mutates the revision oracle's model, not the
  controller. On `examples/web-application` all 43 generated cases and the 3
  reaction-mutation checks pass locally on linux/arm64, and the `reactor` job
  of the checks workflow runs them on every change.

### Deployment

- `aps deploy` compiles the program, builds its controller image (skipping the
  build when the previous build in its output directory has the same inputs),
  imports the image into a kind cluster's nodes or pushes it to the repository
  `--image` names, and server-side applies the controller into the current
  kubeconfig context with field manager `aps-deploy`: its namespaces, a
  ServiceAccount, one Role and RoleBinding per namespace with exactly the RBAC
  rules derived from its capabilities, its config ConfigMap, a rollout-key
  Secret when it observes a sensitive input, and a hardened one-replica
  Deployment. It deletes its labelled Roles and RoleBindings the program no
  longer needs and never deletes namespaces. See
  [Build and deploy](/guides/build-and-deploy/#deploy).
- `aps deploy` requires an HTTPS API endpoint with verified TLS and a server
  whose discovery version is at least the domain's `minKubernetesVersion`
  (default `1.34`), and that every API the capabilities need is served. It does
  not pin one exact server version. The absent-only conditional create
  contract remains qualified on v1.34.3 only.
- The controller runs with its ServiceAccount token, creates declared objects
  that are absent and updates only objects it already owns. Kubernetes RBAC
  remains additive, so the derived Roles describe the access the controller
  needs rather than its total effective authority.

## Verified boundaries

Two `aps compile` runs of `examples/web-application` must give identical trees
in the CLI tests on every change, and that check passes. No automated check
compares two cache-disabled `aps build` runs, or a Docker build with a podman
build, so identical native builds and identical controllers from the two
engines are design goals, not observed results. The packaging writes the final image layer and
config itself, with every timestamp set to the build profile's
`sourceDateEpoch`, so the OCI archive and image digest do not depend on the
image store or on when the build ran.

`cuenv task authorCompilerTest` checks the declared-input and SES capability
boundary on every CI run. A program importing a declared module compiles. An
undeclared import fails at typecheck with a diagnostic that names the module and
the importing source line. A dynamic import fails while bundling. Clock,
random, environment, filesystem read, network, WebAssembly, stream,
constructor-escape and prototype-mutation attempts each fail during evaluation
with their own diagnostic, raised inside the program's default export. These
tests do not check operating-system syscall or network isolation.

Automated suites cover strict schema and canonical replay and release
integrity rejection. Strict Clippy checks apply the repository's
production-source error-handling rules.

## Remaining production work

- The GitHub Actions checks workflow runs the cuenv build, authoring, editor,
  Rust, packaging-script and documentation tasks and the reactor cases with
  read-only repository permissions.
- Event handlers: `input-changed` on non-sensitive `ConfigMap` inputs is the
  only trigger; handlers cannot read Secrets, so `apsides.fetch` requests are
  unauthenticated unless a handler embeds a credential in its own source;
  egress is enforced only by the controller, with no generated
  `NetworkPolicy`; fixture mode, and so `aps test --cluster`, does not execute
  handlers; and no live test performs a handler `fetch`.
- `aps test --cluster` runs only on the pinned Kubernetes v1.34.3 node image.
  Servers above the declared minimum are accepted but not qualified.
- Qualify `aps deploy` on clusters other than kind, including image delivery
  with `--image`.
- The runtime watches only observed inputs, matching compiled permissions;
  managed inputs retain periodic reconciliation. Database credential rotation
  is not tested.
- Add a release workflow for the `aps` distribution.
- Complete the performance gate. No scoped performance comparison runs.

The [specification](SPEC.md) remains the normative target. The contract pages describe the
implemented subset and explicitly identify boundaries that still require live
qualification.
