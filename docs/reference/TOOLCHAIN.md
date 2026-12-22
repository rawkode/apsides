# Toolchain choices

Apsides reuses established tooling for language processing, Kubernetes transport, cryptography, and packaging. Its own code defines the constrained IR, validates effects and policy, evaluates declared reactions, and models the deployment lifecycle.

| Responsibility | Implementation |
| --- | --- |
| Source compiler host runtime | Deno, with its executable digest and compilation target recorded in every build receipt |
| TypeScript transformation | Oxc, using the workspace's pinned dependency |
| Closed module bundle | Rolldown |
| Build-time source evaluation | Pinned Endo SES `Compartment` and `lockdown`, hosted by Deno from a fixed stdin module identity with filesystem, network, environment, subprocess, FFI, system-information, and remote-import permissions denied |
| SDK type checking | Deno and TypeScript |
| Kubernetes API types and transport | k8s-openapi and kube-rs |
| Field ownership, merge, defaults and admission dry-run | Kubernetes server-side apply |
| Hashes and keyed sensitive projections | RustCrypto SHA-256 and HMAC |
| Event handler bundles | Oxc and Rolldown, one closed ES module per handler from locked modules only |
| Event handler runtime | `deno_core` with V8 from a pinned, SHA-256-verified `rusty_v8` static archive |
| Handler egress DNS and TLS | `hickory-resolver`, `hyper` HTTP/1.1 and `rustls` with WebPKI roots |
| Controller filesystem lockdown | Linux Landlock through the `landlock` crate |
| Native dependency preparation | Cargo lockfiles and Cargo vendor |
| Native controller compile | The pinned Rust builder image, run by podman or Docker with no network |
| OCI image assembly | `aps` itself (`crates/packaging`): its own USTAR writer, SHA-256 and canonical JSON, with `tar` and `flate2` only for reading the engine's save of the runtime base |
| `rusty_v8` archive fetch | `ureq` over `rustls`, verified against a pinned SHA-256 |
| Controller SBOM | cargo-cyclonedx, run offline |

The compiler uses Deno to host Oxc and Rolldown. A canonical `apsides.lock.json` declares every author module and digest; package imports are limited to the explicit `@apsides/kubernetes` public entrypoints (main and JSX runtimes), relative imports must resolve to that lock, and all bytes are snapshotted before either build. Deno type-checks a staged copy with remote and npm resolution disabled. The compiler snapshots and hashes all six SDK modules, including its private rendering entrypoint, and rechecks them before publishing output. Authors cannot import that entrypoint. Oxc lowers TSX through the automatic development JSX transform, supplying virtual-file source coordinates. A compiler-owned wrapper traverses inert component trees and supplies provenance. Oxc/Rolldown then build the same memory snapshot twice with virtual `apsides:/source` and `apsides:/sdk` identities and source maps.

Deno evaluates the closed IIFE bundle twice in fresh processes using the fixed `file:///$deno$stdin.mts` entry identity, a fixed `TZ`/locale environment, seeded host randomness, and denied permissions. Each process loads the digest-recorded SES 2.3.0 bundle, calls `lockdown` with safe error, locale, domain, and regular-expression taming, and evaluates the program in a `Compartment` with no module hooks. The only custom endowment is the recursively hardened declared build input. SES supplies frozen language intrinsics, disables clock and random observations, removes host APIs such as Deno, WebAssembly, streams and workers from the compartment, prevents constructor escapes, and rejects intrinsic prototype mutation. The compiler does not maintain an ambient-global denylist. `packages/compiler/src/compiler.test.ts` compiles a program with a declared dependency and checks the diagnostic for each rejection: an undeclared import fails at typecheck, naming the module and the importing line; a dynamic import fails while bundling; and clock, random, environment, filesystem, network, WebAssembly, stream, constructor-escape and prototype-mutation attempts fail during evaluation inside the program's default export. The generated controller contains Rust and embedded IR, with no TypeScript evaluator or reconciliation-time package loading.

Each Deno version check, type check and evaluation gets a new private cache directory. The compiler sets `DENO_DIR` explicitly so a numeric runner UID does not need a home lookup. It passes only that variable and the fixed locale and time zone. The host controls the temporary parent directory. The child keeps the same working directory and the evaluation still denies access to environment variables and files. The compiler waits for the child to exit and removes its cache on success or failure. A forcibly terminated host needs job-level cleanup. The compiler closure records the cache policy under `toolchain.deno` and omits the temporary paths.

`build-inputs.json` records separate `observedEqual` and `constrainedInputProof` results, every source and SDK digest, the canonical lock digest, compiler and installed Oxc/Rolldown/SES package digests, the exact SES evaluator digest, the workspace dependency-lock digest, the host Deno executable digest, version, compilation target, platform and architecture, compiler options, lockdown options, endowments, and permission profile. It also emits a canonical `apsides.dev/compiler-closure/v4` identity that directly contains the recorded SDK and authoring toolchain. Its `nativeCompiler` field remains null until `aps build` adds the builder image, Cargo lock, build context and packaging source manifests, build profile digest, host tools, approved runtime base, and the pinned rusty_v8 archive record (see [OCI-PACKAGING.md](OCI-PACKAGING.md#compiler-closure)); a source-only receipt is therefore incomplete for release promotion. The bounded claim applies only to canonical output from this locked, compartmentalized profile. It is not a claim that arbitrary JavaScript is deterministic across other runtimes, toolchains, operating systems, or architectures. Authenticated provenance still needs an established verification integration and independently configured trust policy.

The native build runs four host tools, and the compiler closure records each by the SHA-256 of its resolved executable and the version it reports, in this order:

| Role | Tool |
| --- | --- |
| `engine` | the `podman` or `docker` CLI that runs the compile, with its client and server versions |
| `cargo` | host cargo, which runs `cargo metadata` and `cargo vendor` for the build context; under rustup this is the proxy binary with the toolchain `rust-toolchain.toml` pins |
| `apsides` | the running `aps` |
| `sbom` | the profile's `sbomTool`, cargo-cyclonedx, whose digest the profile also pins |

Everything else in the native build, including the `rusty_v8` fetch, the runtime base checks, image assembly and closure completion, is code in `aps`, identified by the closure's `packagingFiles`. The engine is recorded only as a host tool, so the closure digest differs between a podman host and a Docker host; see [OCI-PACKAGING.md](OCI-PACKAGING.md#compiler-closure).

Source builds also emit production `ir.json`, `program.mjs` and its map, `source-map.json`, and test-only `fixtures.json`, `fixture-ir.json`, `fixture-overlay.json`, `fixture-catalogue.json`, and `fixture-coverage.json`. The compiler reconstructs the fixture IR itself, permits only the `testOnly` marker plus Deployment container image/pull-policy changes, and compares the full diff. It derives synthetic observed inputs and all Deployment container substitutions from IR. The coverage catalogue retains reaction IDs, source locations, fixture and overlay identities, expected primitive assertions, test layer, and execution status for every required scenario. Fixture output remains unauthenticated test evidence until the artifact verifier and runner bind and execute it.

`aps build --source <program.tsx> --output <fresh-directory> --mode fixture`
builds the compiler-emitted fixture through the same native binary and OCI
pipeline. Production remains the default. The selector validates the explicit
production/fixture markers, both canonical IR digests in the overlay, and the
complete allowed substitution before emitting the artifact. Fixture mode is
available only for source image builds. Its release remains test-only: the
release verifier used by `aps deploy` and `aps verify-release` refuses any
release in fixture mode or with a `testOnly: true` IR, signed or not.

CI's interface remains `aps deploy`, independent of the Kubernetes provider. The command integrates trusted release verification, protected Kubernetes state, short-lived issued identity, durable metadata and writer retirement. Deployment requires release integrity, signed provenance and every platform check to pass. The disposable lifecycle runner uses signed, unpromoted test candidates; a successful fixture run says nothing about a production release. See [implementation status](/reference/status/) for the remaining qualifications.
