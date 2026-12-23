# CLI distribution

Run this command to build a relocatable installation for the current host.

```sh
cuenv task packageCli
```

The output is a fresh `work/aps-distribution` directory containing `bin/aps`,
`asset-manifest.json`, and `share/apsides`. Move or archive the whole directory
and add its `bin` directory to `PATH`. Copying only the executable is insufficient.
The task uses Cargo and the workspace-pinned Bun to install compiler dependencies
and build the CLI from the same staged sources as its packaged SDK. Generated
distributions and dependency files remain ignored.

Specify the output and target directories when building a development bundle.

```sh
cuenv exec -- python3 scripts/package_cli.py \
  --output work/aps-distribution-dev \
  --target-dir work/cli-package-target \
  --profile dev
```

The package supports macOS and Linux and includes platform-specific Oxc and
Rolldown dependencies. Build it on the intended operating system and architecture.
The installed CLI needs only Bun 1.5.0 on `PATH` to initialize, check,
compile, preview, lint and render local TSX projects. `aps verify` can check
the resulting artifact without Bun. Python runs the packaging and release
verification scripts. Native builds with `aps build` also need Cargo,
podman or Docker, the prepared native dependency cache and the build
profile's pinned SBOM tool.

On isolated Linux CI runners, give the build user writable `/tmp` space.
The CLI starts Bun from its verified asset directory with automatic installs
and dotenv loading disabled. A numeric UID can run it without a home
directory. For native builds, point `CARGO_HOME` at a private, prepared Cargo cache. The
[compiler subprocesses](TOOLCHAIN.md) start with fresh caches and receive
no caller environment. Recompile older artifacts after updating the compiler.
The recorded source and cache policy both contribute to the compiler digest.

Packaging and the relocation check use the checkout's
[compiler wrapper](../../scripts/release/rustc.sh) for their Cargo subprocesses.
They replace `RUSTC_WRAPPER` and clear `RUSTC_WORKSPACE_WRAPPER` for those
commands. Cargo includes the workspace wrapper's path in its crate identity.
The general wrapper remaps the staged source and registry source paths
to stable prefixes. It leaves the caller's environment unchanged.

Use independent empty target directories for release comparisons. Cached
dependencies may have been built with different flags or an earlier wrapper.
Keep the toolchain, inputs, target platform and other build settings fixed.
Direct Cargo builds outside this procedure can embed absolute source paths.

`share/apsides` holds the Rust sources `aps build` records as its packaging
code, plus the manifest and sources of every other workspace member, because
the copied root `Cargo.toml` lists them all and Cargo will not load a
workspace with a missing member. `aps build` checks them against the digests compiled into `bin/aps`
and fails with "this aps was built from different packaging sources" when
they differ, so the bundle's executable and its assets must come from the
same packaging run.

Distribution builds resolve assets from their installation prefix. They do not
fall back to a source checkout or accept an environment override. Before using
assets, the CLI verifies the generated manifest against its embedded digest and
checks the complete asset tree. Missing, additional or modified files and
escaping symlinks fail verification. Asset traversal permits at most 20,000
entries, depth 64, 128 MiB per file and 512 MiB in total. Restore a damaged
installation from its original bundle.

Development builds made with `cuenv task build` use the source checkout.
Deployment requires a separately verified release with signed provenance.

## Moving a compiled program

Move the **whole artifact directory**. `controller/Cargo.toml` refers to
`workspace/crates/runtime`. The local `controller/workspace/` holds the root Cargo
manifest and the manifests and Rust sources of eight trusted crates, about
2.3 MiB in this version. It excludes registry crates, the V8 archive and compiler
installation. Before building a native binary offline, prepare the locked
Cargo cache with `cargo fetch --locked` from the matching checkout. The sibling `.source`
directory holds the separate compiler staging files. The generated controller
can build without that directory.

Cargo uses absolute paths for local dependencies outside the controller's
workspace root when computing crate identities. Keeping the sources under
`controller/` makes those paths relative. The manifest excludes the nested
workspace from membership so the eight crates still inherit their original
package settings. Every program uses the same controller dependencies.
The CLI build resolves them offline from the workspace lock and embeds the
result. `aps compile` writes those bytes to `controller/Cargo.lock`.

Use the same CLI distribution to run `aps verify --artifact <moved-directory>`.
Verification compares the runtime sources to the installed assets and checks
the entry point, embedded IR and every handler against the validated plan.
Recorded files, the lock and the build-input record must be regular files.
Symbolic links within their paths fail, even if the target has identical bytes.
Regular hard links are permitted. The lock must match the compiler's copy
even if someone updates its digest in the manifest. The compiler writes the
manifest last, after recording all inputs. If compilation failed, choose a
fresh output path. Recompile older local artifacts that use an absolute
runtime path or a sibling `workspace/` directory.
Local verification checks integrity. Use `aps verify-release` to check release
provenance.

## Verification

Unit tests in `crates/cli/src/assets.rs` build an asset tree and its manifest in
a temporary directory. They check that verification fails when a file is
added, changed or removed, when a symlink escapes the installation, and when
the tree exceeds its entry, size or depth limits. One test removes or extends
each of the compiler, SDK, `bun.lock`, an installed dependency, the runtime crate and the runtime base pin in turn, and checks
that the restored tree passes again. `cuenv task packageCliTest` covers the
packaging script.

### Linux relocation test

Run from a fresh checkout with Python 3.11+, the pinned Rust and Bun versions,
`curl`, `jq`, `sha256sum` and room for two release builds. The task includes
`packageCli`, so `work/aps-distribution` must be absent. On a supported Linux
host, supply the matching [V8 archive](../../scripts/rusty-v8/README.md).

```sh
(
  set -eu
  host=$(rustc -vV | awk '/^host: / {print $2}')
  pin=$(jq -ec --arg host "$host" '.archives[$host]' scripts/rusty-v8/pins.json)
  archive_dir=$(mktemp -d)
  export RUSTY_V8_ARCHIVE="$archive_dir/v8.a.gz"
  curl -fsSL "$(echo "$pin" | jq -er .url)" -o "$RUSTY_V8_ARCHIVE"
  echo "$(echo "$pin" | jq -er .sha256)  $RUSTY_V8_ARCHIVE" | sha256sum -c -
  cuenv task packageCliRelocationTest
)
```

With an empty home and only Bun on `PATH`, the test compiles the reactive
shop from two installation paths, compares every output and staging file
and checks all twelve handler digests. It then
moves both the installation and the artifact again, removes the other output
and staging directories, verifies the artifact and builds the controller
with frozen Cargo resolution. All local dependencies must resolve inside
the moved artifact. The source checkout remains readable. This host build
does not exercise the isolated [OCI build](OCI-PACKAGING.md).

The [Linux release procedure](../../scripts/release/README.md) runs the test
on both builders. The archive and SBOM must reproduce. The two standalone
controller executables must also have the same SHA-256 digest. The runners
record these controller digests in their job summaries. The standalone test
executable stays outside the distribution. GitHub attestations require
independent signed approval. A matching asset manifest alone cannot authenticate the publisher.
