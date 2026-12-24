# Apsides implementation status

Apsides targets the [specification](SPEC.md) (version 0.3). Existing `apsides.dev` identifiers are its active wire names.
Apsides is **not ready for production use**. The [environment-first roadmap](../ROADMAP.md)
distinguishes contract tests, bounded verification, isolated Kubernetes exercises
and full release qualification. A configured workflow supplies no evidence until
its jobs complete on the candidate under review.

## Implemented

### Authoring, compilation, and runtime

- Bun drives the TypeScript workspace, compiler, example runner and tests.
  The compiler evaluates author code in isolated QuickJS instances. Native
  controllers execute compiled event handlers in the restricted V8 engine.
  See the [authoring guide](../guides/typescript-authoring.md).
- `aps import` creates a locked TSX project from rendered manifests. A
  parameter map can bind selected fields to typed, locked public JSON values.
  `aps prepare` restores a checkout's ignored SDK and imported types.
  `aps render` exports a static plan to YAML, a Kubernetes List or a fresh
  Kustomize directory with a digest receipt. The
  [GitOps rehearsal](../guides/gitops.md) explains the release boundaries,
  input pins, synthetic values and local API checks.
- Controllers can opt into [TypeScript policy](../guides/policies.md) for
  built-ins, CRDs and cross-resource checks. `aps lint --artifact` independently
  verifies the artifact and applies a built-in profile. Add `--rules` to
  evaluate a separately locked platform policy against the verified data.
  `aps lint --file` checks a YAML or JSON inventory. `--format sarif`
  reports findings on their original manifest or TSX source lines.
  These checks do not observe admission mutations or authorize a deployment.
- `aps init` creates a starter project with a local SDK and TypeScript configuration.
  `aps crds fetch` generates ignored, importable types from a pinned CRD source.
  `cuenv task authoringEditorCheck` verifies a fresh CloudNativePG import through
  the TypeScript language service. It checks nested type and JSX completions, hover documentation,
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
  the packaging script. The [Linux relocation test](CLI-DISTRIBUTION.md#linux-relocation-test)
  moves a copy of the packaged CLI and verifies the moved project after
  both compilation prefixes and output paths disappear. The test retains
  the original distribution for comparison. The source checkout remains readable.
- Any built-in or custom resource type can be managed, including cluster-wide
  objects, roles, CRDs, webhooks and Secrets without values. `aps compile`
  writes `rbac.json`, the roles that hold what the compiled program needs.
  On a kind cluster running v1.34.3, a deployed controller applied a
  program with a CRD and its object, a ClusterRole and its binding, a
  PriorityClass and objects in two namespaces. After an upgrade, the new
  controller deleted the ones the program had dropped and kept the rest.
- Imported resources retain their explicit plural, scope and schema
  digest through compilation and deployment review. Force apply remains a
  per-resource choice requiring explicit policy acceptance, including custom
  resources. Secret inputs are observed.
- `@apsides/kubernetes` provides the bounded TSX authoring surface for Controllers,
  every built-in Kubernetes type, declared inputs,
  rollout reactions, and event handlers (`<On>`, `useHandlerOutput`). IR schema
  `apsides.dev/ir/v2`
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
- The handler engine initializes a V8 platform with two worker threads and
  uses the operating system entropy syscall. Handler modules run without a
  filesystem loader, and the platform needs no cgroup files to size its pool.
  The engine tests run `apsides.fetch` after the lockdown step. A private
  DNS server and an HTTPS server on loopback provide the response. The
  tests use the disposable fixture identity and trust anchor. A different
  certificate for the same host must fail the TLS handshake.
- An unsupported or unenforced Landlock lockdown fails startup closed; the
  fixture-only `allowNoLandlock` startup-config flag is the sole exception and
  does not exist in production configuration. A partially enforced ruleset --
  the normal state on kernels older than Linux 7.1, whose effective ABI V7
  lacks only `ResolveUnix` of the requested rights -- counts as enforced and is
  reported at `/status` as `landlock-partial`, distinct from `landlock`.
  `aps test --cluster` and the acceptance suite check the host kernel's
  `/sys/kernel/security/lsm` for `landlock` before creating a kind cluster,
  since kind nodes share the host kernel.
- Protected platform policy can supply registry Secret references for controller
  and proxy image pulls, without granting runtime Secret access. References bind
  to the policy and staged Pod templates; credentials remain platform-owned.
  The acceptance suite's runtime credential scenario deploys under a policy
  naming a pull secret and checks that the staged controller and proxy
  Deployments and the proxy Pod carry exactly that reference. Registry
  authentication itself is the kubelet's and is not tested.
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
  native binary, OCI image, SBOM, production IR, reactor test plan, fixture
  coverage catalogue, and signed provenance. It carries no test results.
- A release records the digest of its canonical `surface.json`; verification
  recomputes the surface from the release's IR and rejects a differing or
  non-canonical document even when re-signed. Review metadata
  (`apsides.dev/review-metadata/v3`) carries `surfaceDigest` and the
  `handlers`/`egress`/`outputs` catalogs, and `aps fleet` requires the
  recomputed surface digest to equal both the release's and the reviewed one.
- `aps deploy` and live preview require the server's discovery version to be at
  least the domain's `minKubernetesVersion` (default `1.34`); they do not pin
  one exact server version. The absent-only conditional create contract remains
  qualified on v1.34.3 only.
- `aps deploy` installs a controller that carries its own graph and stores
  nothing on the cluster. It checks payload integrity always and signed
  provenance when given `--trust-policy`. `--cleanup audit` reports what the
  program no longer declares and `--cleanup enforce` deletes it. This departs
  from the specification, which still describes the protected protocol; that
  protocol now runs only under `aps fleet`, which requires the signature. `aps verify-release` runs
  the same checks offline. Both refuse fixture releases, and unit tests confirm
  that a correctly signed fixture release is still refused.
- Per-program behaviour is checked by `aps test`, which belongs in the signing
  workflow. On its own it runs the generated semantic scenarios and reports
  scenarios that need a cluster as unsupported, which fails the command.
  `aps test --cluster` runs every generated case of a fixture release on a
  disposable kind cluster (`crates/test-cluster`). Egress is blocked inside the
  kind node as well as by `NetworkPolicy`, and named probes show external
  addresses, names and registry pulls fail while cluster DNS, Services and the
  API server still work. The reaction-mutation check mutates the revision
  oracle's model. `cuenv task reactorExamplesCheck` checks the fixture
  workload contract, case coverage and CRD inputs for the web application,
  events, fleet signals and both reactive CNPG programs. It starts no cluster.
  The `reactor` matrix runs each fixture in kind. The Rust
  [acceptance suite](ACCEPTANCE.md) uses signed example releases, including
  the storefront whose application-specific commands and probes require its
  own image.
- `cuenv task examplesApi` discovers and dry-runs each patchable top-level
  built-in on the pinned Kubernetes API. It checks locked example programs,
  compiles all fleet targets, runs the semantic cases and exercises generated
  API cases with scoped native clients. These API servers have no worker nodes.
- `cuenv task sitesKind` uses a [disposable cluster](../guides/typescript-authoring.md#test-the-sites-on-kind)
  to check both starters, shop recovery from a missed output edit, endpoint
  membership, HTTP responses, batch completion and replica ownership.
  The shop test supplies synthetic handler output between runtime processes.
  The signed shop scenario also runs the handlers.

### Multi-cluster delivery

- [`aps fleet`](../guides/environment-delivery.md) resolves signed, expiring
  snapshots against an independently protected target inventory and a source
  catalog. The sample compiles seven target-specific controllers, including
  two staging clusters and two isolated preview lifecycles. Route requests
  require a separate owner. Fleet compilation currently supports fixed replicas.
- A [profile barrier](../../crates/fleet/FENCE.md) freezes membership, accounts
  for dependent operations and blocks publication until drain. The runtime reads
  a signed namespaced projection. Live node observations constrain deployment
  through [placement preflight](../../crates/fleet/PLACEMENT.md).
- The [wave journal](../../crates/fleet/WAVES.md) requires both staging
  identities, current evidence and independent production approval. The
  protected deployment job verifies [scoped identity](../../crates/fleet/IDENTITY.md)
  before credential exchange. Reuse of retained generations, fresh attempts
  after interruption and [rollback custody](../../crates/fleet/RETENTION.md)
  have separate evidence requirements.
- [Twelve example policies](../../examples/reactive/README.md) include a native
  rollout and conditional proposals. The [durable inbox](../../crates/fleet/INBOX.md)
  supports ordered occurrences. Consumers authenticate and authorize effects
  separately. The lab exercises use local service owners.
- The [operator guide](../../examples/fleet/README.md#diagnose-a-blocked-promotion)
  describes read-only diagnosis. The [cluster exercises](../../examples/fleet/drill/README.md)
  distinguish real API operations from simulated registry and provider evidence.

### Deployment and protected state

- The deployment CLI verifies the supplied release and protected policy before
  lifecycle work. Immutable OCI retrieval is optional for the new release;
  upgrade recovery does not retrieve an older release.
- Registry schema `apsides.dev/namespace-registry/v8` stores compact transition
  inputs rather than compiled plans. Each domain retains its active committed
  transition and at most one unfinished transition.
- Reservation binds the registry incarnation, monotonic allocation, plan and
  policy commitments, immutable claim and review references, predecessor
  inventory and writer checkpoint, completion-capacity admission, and issued
  executor identity.
- The executor binding records the approved deployment identity, ServiceAccount
  and bound Secret identities, audience, executor label, scope, and original
  credential expiry. It stores no token or Secret body. A resumed session must
  use a currently valid issued credential under the same protected identity.
- Claims, review metadata, transition audits, and resource inventory use typed
  immutable records in the configured SQLite metadata store. The Kubernetes
  registry selects their exact content-addressed references.
- Commit archives sanitized predecessor lifecycle metadata before pruning the
  predecessor record, advances the protected audit head, promotes the new active
  allocation and writer checkpoint, and preserves idempotent committed retry.
- Capacity admission reserves the remaining canonical registry, activation, and
  inventory envelopes before claim publication. It bounds topology, scalar
  sizes, receipts, and resumes; overflow rejects before dependent writes.

### Review and lifecycle safety

- Deployment review v5 compares authenticated current and predecessor metadata,
  including declarations, lifecycle policy, inputs, reactions, permissions,
  compatibility, enforcement limits, and ownership intent. It never reconstructs
  old desired values.
- An explicitly approved issued deployer can capture bounded conditional SSA
  live impact before a fresh reservation or against a resumable pending
  transition. Reports contain path classifications and coarse ownership/server
  evidence, never live values, managed-field keys, selectors, or response bodies.
- Staging starts the generation's protected API proxy while keeping its controller
  Deployment at zero replicas. Upgrade activation requires
  captured predecessor topology, process termination, qualified request drain,
  claim transfer, and protected activation state before starting the successor.
- Cleanup applies the predecessor's recorded delete/orphan policy and requires
  exact UID authority. Finalizers remain Kubernetes-owned, and replacement UIDs
  are not deleted.
- Runtime and deployment permissions are reported separately. Kubernetes RBAC
  remains additive, so the report describes required access rather than total
  effective authority.

## Verified boundaries

The [GitOps rehearsal](../guides/gitops.md) runs the native reconciler on
two separate Kubernetes 1.34.3 APIs under generated RBAC. It checks 99
Academy objects, five additional objects for the restricted site and 94
Waddle objects. A separate identity supplies a fixed public path to a
metadata-only Secret in the Academy lab. The Waddle installer needs permissions it delegates to the
operator. It can create other ConfigMaps. The separate image release
publisher is restricted to one named ConfigMap.

The Flux tests use disposable APIs and a loopback registry. They check
Waddle image promotion and rollback, downstream substitutions and three
Tartan releases. The Tartan check isolates the configuration change in
a local review plan before promoting the new app. The tests do not run
upstream workloads or contact the live clusters.

The [operator lab](../../compatibility/operators/README.md) runs cert-manager,
External Secrets, Prometheus and Grafana on disposable kind clusters with
`operator_kind` enabled. For each staging profile it checks all four applications
at six stages, including Pod replacement and rollback. Helm retains ownership
of the releases. The ConfigMap compiled by Apsides must survive their removal.

The [acceptance suite](ACCEPTANCE.md) is configured in CI to deploy signed
releases of the CNPG examples and a handler program with
`aps fleet transition`, and the cluster-wide pair also with `aps deploy`, on single-node kind clusters with a synthetic signer. Its reference lists each check and the §28
row it answers. The main scenarios cover the following behaviors.

- the upgrade scenario rejects a successor above the ceiling before any
  successor object exists and with the registry unchanged, commits it once the
  ceiling is widened, retires the old identity, preserves the database, rolls
  the API out on ConfigMap and Secret changes but not on equal data, and finds
  no Secret value, rollout key or token in output, logs or the inventory
  database;
- the runtime credential scenario reads the proxy's projected token into memory,
  has `TokenReview` bind it to the proxy Pod and runtime `ServiceAccount`, and
  shows that every declared capability succeeds, each disclosed RBAC gap behaves
  as disclosed, out-of-scope requests are denied, `SubjectAccessReview` agrees,
  and a synthetic Secret-key change rolls the API out and back. It measures
  direct Kubernetes API access with the runtime credential, not proxy-path
  enforcement;
- the collision scenario refuses a second domain's claim with no state change,
  and shows that a live preview approved by the deployment identity changes no
  Kubernetes state before the reservation and is carried in the committed
  report;
- the handler scenario deploys `crates/acceptance/programs/handler-output`
  (two chained handlers with no egress) and shows that the first invocation
  writes exactly its keys with the revision annotation and the expected field
  managers, that a changed input drops a key the handler no longer writes,
  that a key another field manager adds survives the next commit without
  becoming co-owned, that the chained handler records exactly the output each
  step settles on, and that restarting the controller rewrites neither
  output;
- the [shop scenario](../../crates/acceptance/tests/kind/reactive.rs) requires
  all twelve TypeScript outputs and checks both application Pods before and
  after equivalent and effective edits. A controller restart must leave the
  recorded decisions and replica identities intact. The replacement must
  process a fresh edit without rolling either replica. A separate isolated
  Kubernetes v1.34.3 run exercised the generated controller and read the
  startup flags from two replicas. The local mTLS endpoint and partial
  Landlock enforcement leave signed kind qualification open.
- the phase, uncertain-writer and cleanup scenarios stop `aps fleet transition` after each
  stored phase and resume it, block activation after the predecessor's
  termination evidence is lost, run last-type cleanup through an unresolved
  finalizer and refuse a replacement UID. They stop runs with admission-policy
  holds and SIGKILL rather than a hook in the product. The acceptance reference
  lists exactly which interruption points each scenario proves.

CLI tests compare two complete `aps compile` trees for
`examples/web-application`, compile with only Bun on `PATH` and check the
embedded controller lock with frozen Cargo resolution. Verification tests
reject symbolic links, missing records, rewritten locks and modified handlers. Each
Linux release builder must also compare complete shop outputs at two
installation paths and build the moved controller with frozen Cargo
resolution.

The nightly workflow separately requires two cache-disabled `aps build`
runs to produce identical files, including the binary and OCI archive.
Its `engine-parity` job compares Docker and Podman. Both hosted results
remain unqualified. Packaging writes the final image layer and config
itself, with every timestamp set to the build profile's `sourceDateEpoch`.

`cuenv task authorCompilerTest` checks the declared-input and SES capability
boundary on every CI run. A program importing a declared module compiles. An
undeclared import fails at typecheck with a diagnostic that names the module and
the importing source line. A dynamic import fails while bundling. Clock,
random, environment, filesystem read, network, WebAssembly, stream,
constructor-escape and prototype-mutation attempts each fail during evaluation
with their own diagnostic, raised inside the program's default export. These
tests do not check operating-system syscall or network isolation.

Automated suites cover strict schema and canonical replay, claim and metadata
store immutability, registry concurrency, capacity accounting, review privacy,
issued-client binding, preview request shape, UID-safe cleanup, finalizer retry,
audit retention, and release integrity/signature rejection. Strict Clippy checks
apply the repository's production-source error-handling rules.

The local SQLite durability tests for inventory, claim, review and audit
records are described in [resource inventory](/reference/inventory/#current-limits).

## Remaining production work

- **Release.** The [Linux CLI workflow](../../scripts/release/README.md) stages
  two builds, compares their outputs and requires acceptance and independent
  approval before signing. The approval key has no enrolled value. Complete
  protected-runner, reviewer and hosted attestation qualification. Record
  native reproducibility and engine parity separately.
- **Fleet delivery.** The [fleet profile](../guides/environment-delivery.md)
  checks one application Deployment, its Service and ConfigMaps. It rejects
  other kinds at compilation and refuses an identity with permission to
  create a `ClusterRoleBinding` at activation. Use a separate program and
  identity for cluster-wide objects with `aps deploy` or export a static
  release to a [GitOps owner](../guides/gitops.md).
- **Federation.** The [deployment workflow](../../examples/fleet/ci/README.md)
  has no activating caller in this repository. A [local exchange](../../examples/fleet/exchange/README.md)
  with a synthetic issuer and a Kubernetes TokenRequest exercises the protocol.
  Qualify the real issuer, provider, runner protections, token revocation and
  drain independently for each target.
- **Runtime.** The only handler trigger is `input-changed` on non-sensitive
  ConfigMaps. Handlers cannot read Secrets. Never embed credentials in source.
  No egress NetworkPolicy is generated. Fixture mode and `aps test --cluster`
  skip handler execution. The [HTTPS adapters](../../examples/reactive/adapters/README.md)
  own their connections. The live kind handler example makes no `fetch`
  request. Qualify sandbox lockdown, controlled egress and database
  credential rotation on the intended cluster.
- **Kubernetes.** The kind scenarios use Kubernetes v1.34.3 only. A version
  above the declared floor does not automatically qualify. Verify actual
  additive authorization, admission, tenant and preview isolation, request
  drain, network policy and application readiness for each supported profile.
  The [Flux](../../compatibility/flux_local/README.md) and
  [Argo CD](../../compatibility/argo_local/README.md) controller labs describe
  their adaptations and simulated inputs.
- **Recovery.** The [fresh-attempt procedure](../../examples/fleet/drill/RECOVERY.md)
  needs proof of predecessor stop and drain. A lease or expired credential
  cannot establish that a previous writer has stopped. The [restore exercise](../../examples/fleet/restore/README.md)
  covers local SQLite files and synthetic external state. Qualify persistent
  volumes, node loss, power loss, corrupt or incompatible protected state and
  recovery of independent witnesses. Unsupported schemas fail closed.
- **Performance.** The [local capacity exercise](../../examples/fleet/capacity/README.md)
  covers a projection observer and CLI at 1, 4 and 8 domains. Establish
  budgets for sustained production controllers, integrated application
  traffic, real cluster outages and repeated relists before scaling up.

The [specification](SPEC.md) remains the normative target. The contract pages describe the
implemented subset and explicitly identify boundaries that still require live
qualification.
