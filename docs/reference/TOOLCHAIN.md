# Toolchain choices

Apsides reuses established tooling for language processing, Kubernetes transport, cryptography, and packaging. Its own code defines the constrained IR, validates effects and policy, evaluates declared reactions, and models the deployment lifecycle.

| Responsibility | Implementation |
| --- | --- |
| Source compiler host runtime | Bun 1.5.0, with its executable digest and compilation target recorded in every build receipt |
| TypeScript transformation | Oxc, using the workspace's pinned dependency |
| Closed module bundle | Rolldown |
| Build-time source evaluation | Endo SES 2.4.1 in a fresh QuickJS WebAssembly instance with no host bindings or module loader |
| SDK type checking | TypeScript 5.8.3 running on Bun |
| Kubernetes API types and transport | k8s-openapi and kube-rs |
| Field ownership, merge, defaults and admission dry-run | Kubernetes server-side apply |
| Hashes and keyed sensitive projections | RustCrypto SHA-256 and HMAC |
| Event handler bundles | Oxc and Rolldown, one closed ES module per handler from locked modules only |
| Event handler runtime | Embedded V8 from a pinned, SHA-256-verified `rusty_v8` static archive |
| Handler egress DNS and TLS | `hickory-resolver`, `hyper` HTTP/1.1 and `rustls` with WebPKI roots |
| Controller filesystem lockdown | Linux Landlock through the `landlock` crate |
| Native dependency preparation | Cargo lockfiles and Cargo vendor |
| Native controller compile | The pinned Rust builder image, run by podman or Docker with no network |
| OCI image assembly | `aps` itself (`crates/packaging`): its own USTAR writer, SHA-256 and canonical JSON, with `tar` and `flate2` only for reading the engine's save of the runtime base |
| `rusty_v8` archive fetch | `ureq` over `rustls`, verified against a pinned SHA-256 |
| Controller SBOM | cargo-cyclonedx, run offline |

Bun hosts the TypeScript compiler, Oxc and Rolldown. A canonical `apsides.lock.json` declares every author module and digest. TypeScript sees a virtual filesystem containing only the captured files, public SDK imports and the ES standard library. Author projects cannot add ambient Bun, Node or DOM types. Handlers are checked separately against their event and output contracts. Oxc supplies JSX source coordinates. A trusted wrapper supplies provenance. Two Oxc and Rolldown builds consume the same snapshot using logical `apsides:/source` and `apsides:/sdk` identities.

Author code runs in two new QuickJS WebAssembly instances. Each instance has a 128 MiB heap limit, a 512 KiB stack limit and no module loader or host bindings. The fixed SES prelude gets up to 15 seconds to initialize. The compiler records its length in UTF-16 code units in `build-inputs.json`. A fresh ten-second interrupt deadline covers the build context and author program together. A 30-second process timeout bounds the entire evaluation. Inside the isolate, SES freezes the language intrinsics and removes access to the clock and random observations. Its only custom endowment is the recursively hardened build context. The guest returns a JSON string to the driver. Bun never imports an author's program. The compiler compares both bundles and both evaluations, then checks the source, SDK and tool digests again before publishing.

Each checker and evaluator runs in a fresh Bun process with a private `BUN_INSTALL_CACHE_DIR`, a fixed time zone and locale, and no inherited secrets. Automatic installs, dotenv loading and the runtime transpiler cache are disabled. The parent bounds the combined pipe output at 8 MiB, allows 120 seconds per TypeScript checker and 30 seconds per evaluator, waits for exit and removes the cache even on failure. Temporary paths do not enter the receipt. A forcibly terminated host still needs job-level cleanup.

`build-inputs.json` records separate `observedEqual` and `constrainedInputProof` results, every source and SDK digest, the canonical lock digest, compiler and installed TypeScript, Oxc, Rolldown, QuickJS and SES package digests, the exact SES evaluator digest, the workspace dependency-lock digest, the host Bun executable digest, version, compilation target, platform and architecture, compiler options, lockdown options, endowments, and permission profile. It also emits a canonical `apsides.dev/compiler-closure/v4` identity that directly contains the recorded SDK and authoring toolchain. Its `nativeCompiler` field remains null until `aps build` adds the builder image, Cargo lock, build context and packaging source manifests, build profile digest, host tools, approved runtime base, and the pinned rusty_v8 archive record (see [OCI-PACKAGING.md](OCI-PACKAGING.md#compiler-closure)); a source-only receipt is therefore incomplete for release promotion. The bounded claim applies only to canonical output from this locked, compartmentalized profile. It is not a claim that arbitrary JavaScript is deterministic across other runtimes, toolchains, operating systems, or architectures. Authenticated provenance still needs an established verification integration and independently configured trust policy.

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

CI's interfaces are `aps deploy` and `aps fleet`, independent of the Kubernetes provider. `aps fleet` integrates trusted release verification, protected Kubernetes state, short-lived issued identity, durable metadata and writer retirement. It requires release integrity, signed provenance and every platform check to pass; see [build and deploy](/guides/build-and-deploy/) for what `aps deploy` requires. The disposable lifecycle runner uses signed, unpromoted test candidates; a successful fixture run says nothing about a production release. See [implementation status](/reference/status/) for the remaining qualifications.
