package cuenv

import (
	"list"

	"github.com/cuenv/cuenv/schema"
)

schema.#Project & {name: "apsides"}

let _t = tasks

// Credential-free CI pipelines for Tartan's x86_64 Linux runner. Docker/kind jobs
// (fleet, operator-kind, reactor, acceptance), nightly container builds, fleet-deploy
// and release signing remain on GitHub Actions.
// Note: after draft PR #3 (Bun migration) lands, update ciCheck and ciQuint to use bun.
ci: {
	providers: ["tartan"]
	pipelines: {
		test: {
			environment: "ci"
			tasks: [_t.ciCheck]
		}
		quint: tasks: [_t.ciQuint]
	}
}

let _nixpkgs = "github:NixOS/nixpkgs/02c087f3fe673c9e317f206a627cb6b910336dbe"
let _ciCheckShell = ["shell", for tool in ["rustup", "gcc", "pkg-config", "deno", "python3", "git", "openssl"] {"\(_nixpkgs)#\(tool)"}, "-c", "bash", "-euo", "pipefail", "-c"]
let _ciQuintShell = ["shell", for tool in ["nodejs_24", "jdk21_headless", "curl", "gnutar", "gzip"] {"\(_nixpkgs)#\(tool)"}, "-c", "bash", "-euo", "pipefail", "-c"]

// cuenv runs tasks hermetically by default, in a directory holding only
// their declared inputs. Every task here reads the whole checkout (the Cargo
// workspace, Deno packages, docs and examples), so they run in the workspace.
tasks: [_]: hermetic: false

tasks: {
	// Separate the pinned public downloads from the offline and loopback labs.
	fleetFixtures: {command: "python3", args: ["compatibility/fetch.py", "--cache", "work/compatibility/cache", "--live"]}
	fleetCheck: {command: "cargo", args: ["clippy", "--locked", "-p", "fleet", "--all-targets", "--", "-D", "warnings"]}
	fleetTest: {
		dependsOn: [build, install]
		command: "python3"
		args: ["scripts/fleet_check.py", "contracts"]
	}
	fleetApiTest: {
		dependsOn: [build, install, fleetFixtures]
		command: "python3"
		args: ["scripts/fleet_check.py", "api"]
	}
	fleetTrafficTest: {
		dependsOn: [build, install, fleetFixtures]
		command: "python3"
		args: ["scripts/fleet_check.py", "traffic"]
	}
	fleetArgoTest: {
		dependsOn: [build, install, fleetFixtures]
		command: "python3"
		args: ["scripts/fleet_check.py", "argo"]
	}
	fleetFluxTest: {
		dependsOn: [build, install, fleetFixtures]
		command: "python3"
		args: ["scripts/fleet_check.py", "flux"]
	}
	fleetCompatibility: {
		dependsOn: [build, install, fleetFixtures]
		command: "python3"
		args: ["scripts/fleet_check.py", "partners"]
	}
	quint: {
		command: "sh"
		args: ["-c", "npm ci --prefix verification --ignore-scripts --no-audit --no-fund && node verification/check.mjs"]
	}
	authoringEditorCheck: {
		dependsOn: [build, install]
		command: "python3"
		args: ["tests/run_authoring_editor.py", "--aps", "target/debug/aps"]
	}
	// Installs for itself: packageCliRelocationTest depends on it, and a
	// dependency chain two tasks deep makes cuenv's module evaluation time out.
	packageCli: {
		command: "sh"
		args: ["-c", "deno install --frozen && deno run --allow-all packages/compiler/src/kubernetes.ts && python3 scripts/package_cli.py --output work/aps-distribution --target-dir work/cli-package-target"]
		env: {CI: "1"}
	}
	packageCliTest: {dependsOn: [install], command: "python3", args: ["tests/test_package_cli.py"]}
	packageCliRelocationTest: {
		dependsOn: [packageCli]
		command: "sh"
		args: ["-c", "cargo fetch --locked && python3 scripts/release/relocate.py --prefix work/aps-distribution --target-dir work/cli-relocation-target"]
	}
	cnpgCleanupTypes: {
		dependsOn: [install]
		command: "sh"
		args: ["-c", "deno run --allow-all packages/compiler/src/crds.ts https://raw.githubusercontent.com/cloudnative-pg/cloudnative-pg/v1.30.0/config/crd/bases/postgresql.cnpg.io_clusters.yaml Cluster examples/cnpg/cleanup/.aps/crds/cnpg.ts v1 && deno run --allow-all packages/compiler/src/crds.ts https://raw.githubusercontent.com/cloudnative-pg/cloudnative-pg/v1.30.0/config/crd/bases/postgresql.cnpg.io_backups.yaml Backup examples/cnpg/cleanup/.aps/crds/backup.ts v1"]
	}
	cnpgInitialTypes: {
		dependsOn: [install]
		command: "deno"
		args: ["run", "--allow-all", "packages/compiler/src/crds.ts", "https://raw.githubusercontent.com/cloudnative-pg/cloudnative-pg/v1.30.0/config/crd/bases/postgresql.cnpg.io_clusters.yaml", "Cluster", "examples/cnpg/initial/.aps/crds/cnpg.ts", "v1"]
	}
	cnpgTypes: {
		dependsOn: [install]
		command: "deno"
		args: ["run", "--allow-all", "packages/compiler/src/crds.ts", "https://raw.githubusercontent.com/cloudnative-pg/cloudnative-pg/v1.30.0/config/crd/bases/postgresql.cnpg.io_clusters.yaml", "Cluster", "examples/cnpg/.aps/crds/cnpg.ts", "v1"]
	}
	// Compiles the CNPG initial and upgraded examples and exercises `aps
	// diff` between them: a clean diff (no policy) exits 0, and a policy
	// requiring `permissions.added` exits 1. Needs network to fetch the
	// pinned CNPG CRD (see scripts/surface_diff_check.sh).
	surfaceDiffCheck: {
		dependsOn: [build, install]
		command: "sh"
		args: ["scripts/surface_diff_check.sh", "work/surface-diff-check"]
	}
	releaseTest: {command: "cargo", args: ["test", "--locked", "-p", "release"]}
	releaseCheck: {command: "cargo", args: ["clippy", "--locked", "-p", "release", "--all-targets", "--", "-D", "warnings"]}
	coordinationTest: {command: "cargo", args: ["test", "--locked", "-p", "coordination"]}
	inventoryTest: {command: "cargo", args: ["test", "--locked", "-p", "inventory"]}
	compilerCoreTest: {command: "cargo", args: ["test", "--locked", "-p", "compiler-core"]}
	inventoryCheck: {command: "cargo", args: ["clippy", "--locked", "-p", "inventory", "--all-targets", "--", "-D", "warnings"]}
	compilerCoreCheck: {command: "cargo", args: ["clippy", "--locked", "-p", "compiler-core", "--all-targets", "--", "-D", "warnings"]}
	coordinationCheck: {command: "sh", args: ["-c", "cargo clippy --locked -p coordination --all-targets -- -D warnings && cargo check --locked -p coordination --no-default-features"]}
	registryRuntimeCheck: {command: "cargo", args: ["check", "--locked", "-p", "platform", "--no-default-features"]}
	containerTest: {command: "cargo", args: ["test", "--locked", "-p", "container"]}
	containerCheck: {command: "cargo", args: ["clippy", "--locked", "-p", "container", "--all-targets", "--", "-D", "warnings"]}
	packagingTest: {command: "cargo", args: ["test", "--locked", "-p", "packaging"]}
	packagingCheck: {command: "cargo", args: ["clippy", "--locked", "-p", "packaging", "--all-targets", "--", "-D", "warnings"]}
	testClusterTest: {command: "cargo", args: ["test", "--locked", "-p", "test-cluster"]}
	testClusterCheck: {command: "cargo", args: ["clippy", "--locked", "-p", "test-cluster", "--all-targets", "--", "-D", "warnings"]}
	// Refreshes scripts/runtime-base from the registry for the digest in
	// scripts/runtime-base/reference; the only task that fetches image metadata.
	runtimeBasePin: {command: "python3", args: ["scripts/runtime_base_pin.py"]}
	// The fixture release and workload fixture image `aps test --cluster` runs.
	// Needs podman or Docker, cargo-cyclonedx on PATH and the pinned build
	// images in that engine's store; see scripts/reactor_fixture.sh. The cluster run also needs kind on podman
	// or Docker and the pinned node and proxy images in that engine's store
	// (docs/guides/build-and-deploy.md).
	reactorFixture: {
		dependsOn: [build, install]
		command: "sh"
		args: ["scripts/reactor_fixture.sh", "examples/web-application/program.tsx", "work/reactor"]
	}
	// Builds the fixture itself rather than depending on reactorFixture: a
	// dependency chain two tasks deep makes cuenv's module evaluation time out.
	reactorClusterTest: {
		dependsOn: [build, install]
		command: "sh"
		args: ["-c", "sh scripts/reactor_fixture.sh examples/web-application/program.tsx work/reactor && rm -rf work/reactor/results && target/debug/aps test --cluster --release work/reactor/release --fixture-image work/reactor/fixture-image.tar --output work/reactor/results"]
	}
	// Builds and signs the releases the acceptance suite deploys (the CNPG
	// initial, successor and cleanup examples, cnpg-owner, handler-output,
	// the twelve-handler shop and the cluster-wide pair), fetches the pinned
	// CNPG operator manifest and writes
	// work/acceptance/inputs.json. Generates the CNPG types itself rather than
	// depending on the types tasks: a dependency chain two tasks deep makes
	// cuenv's module evaluation time out. Needs podman or Docker,
	// cargo-cyclonedx on PATH and the pinned build images in that engine's
	// store; see docs/reference/ACCEPTANCE.md.
	acceptancePrepare: {
		dependsOn: [build, install]
		command: "sh"
		args: ["-c", "deno run --allow-all packages/compiler/src/crds.ts https://raw.githubusercontent.com/cloudnative-pg/cloudnative-pg/v1.30.0/config/crd/bases/postgresql.cnpg.io_clusters.yaml Cluster examples/cnpg/.aps/crds/cnpg.ts v1 && deno run --allow-all packages/compiler/src/crds.ts https://raw.githubusercontent.com/cloudnative-pg/cloudnative-pg/v1.30.0/config/crd/bases/postgresql.cnpg.io_clusters.yaml Cluster examples/cnpg/initial/.aps/crds/cnpg.ts v1 && deno run --allow-all packages/compiler/src/crds.ts https://raw.githubusercontent.com/cloudnative-pg/cloudnative-pg/v1.30.0/config/crd/bases/postgresql.cnpg.io_clusters.yaml Cluster examples/cnpg/cleanup/.aps/crds/cnpg.ts v1 && deno run --allow-all packages/compiler/src/crds.ts https://raw.githubusercontent.com/cloudnative-pg/cloudnative-pg/v1.30.0/config/crd/bases/postgresql.cnpg.io_backups.yaml Backup examples/cnpg/cleanup/.aps/crds/backup.ts v1 && cargo run --locked -p acceptance --bin acceptance-prepare -- --output work/acceptance"]
	}
	// Runs every acceptance scenario, each on its own kind cluster, against
	// what acceptancePrepare wrote. Needs kind on podman or Docker and the
	// pinned kind node image in that engine's store. Partner scenarios also
	// need the Python dependencies in scripts/fleet-requirements.txt.
	acceptanceTest: {
		dependsOn: [fleetFixtures]
		command: "sh"
		args: ["-c", "APSIDES_ACCEPTANCE_INPUTS=\"$PWD/work/acceptance/inputs.json\" cargo test --locked -p acceptance --test kind -- --ignored --test-threads=1 --nocapture"]
	}
	acceptanceArgoTest: {
		dependsOn: [fleetFixtures]
		command: "sh"
		args: ["-c", "APSIDES_ACCEPTANCE_INPUTS=\"$PWD/work/acceptance/inputs.json\" cargo test --locked -p acceptance --test kind -- --ignored --test-threads=1 --nocapture partners::argo"]
	}
	acceptanceFluxTest: {
		dependsOn: [fleetFixtures]
		command: "sh"
		args: ["-c", "APSIDES_ACCEPTANCE_INPUTS=\"$PWD/work/acceptance/inputs.json\" cargo test --locked -p acceptance --test kind -- --ignored --test-threads=1 --nocapture partners::flux"]
	}
	acceptanceUpgradeTest: {
		command: "sh"
		args: ["-c", "APSIDES_ACCEPTANCE_INPUTS=\"$PWD/work/acceptance/inputs.json\" cargo test --locked -p acceptance --test kind -- --ignored --test-threads=1 --nocapture upgrade:: uncertain:: collision::"]
	}
	acceptancePhasesTest: {
		command: "sh"
		args: ["-c", "APSIDES_ACCEPTANCE_INPUTS=\"$PWD/work/acceptance/inputs.json\" cargo test --locked -p acceptance --test kind -- --ignored --test-threads=1 --nocapture phases::"]
	}
	acceptanceCleanupTest: {
		command: "sh"
		args: ["-c", "APSIDES_ACCEPTANCE_INPUTS=\"$PWD/work/acceptance/inputs.json\" cargo test --locked -p acceptance --test kind -- --ignored --test-threads=1 --nocapture cleanup:: cluster_wide::"]
	}
	acceptanceReactiveTest: {
		command: "sh"
		args: ["-c", "APSIDES_ACCEPTANCE_INPUTS=\"$PWD/work/acceptance/inputs.json\" cargo test --locked -p acceptance --test kind -- --ignored --test-threads=1 --nocapture reactive::"]
	}
	acceptanceCredentialsTest: {
		command: "sh"
		args: ["-c", "APSIDES_ACCEPTANCE_INPUTS=\"$PWD/work/acceptance/inputs.json\" cargo test --locked -p acceptance --test kind -- --ignored --test-threads=1 --nocapture credentials:: handlers::"]
	}
	// Builds examples/web-application twice with `aps build --cache disabled`
	// and requires identical outputs, file for file (spec §28
	// reproducibility). Needs podman or Docker, cargo-cyclonedx on PATH and
	// the pinned build images in that engine's store. CI runs it nightly; the
	// compile half runs in the CLI tests on every change.
	reproducibleBuild: {
		dependsOn: [build, install]
		command: "cargo"
		args: ["run", "--locked", "-p", "acceptance", "--bin", "acceptance-reproduce", "--", "--output", "work/reproducible-build"]
	}
	// Builds examples/web-application once with Docker and once with podman,
	// both with `aps build --cache disabled`, and requires identical outputs
	// apart from the engine each records as a host tool. Needs both engines,
	// cargo-cyclonedx on PATH and the pinned build images in both stores. CI
	// runs it nightly.
	engineParityBuild: {
		dependsOn: [build, install]
		command: "cargo"
		args: ["run", "--locked", "-p", "acceptance", "--bin", "acceptance-reproduce", "--", "--output", "work/engine-parity", "--engines", "docker,podman"]
	}
	acceptanceUnitTest: {command: "cargo", args: ["test", "--locked", "-p", "acceptance"]}
	acceptanceCheck: {command: "cargo", args: ["clippy", "--locked", "-p", "acceptance", "--all-targets", "--", "-D", "warnings"]}
	runtimeTest: {command: "cargo", args: ["test", "--locked", "-p", "runtime"]}
	runtimeCheck: {command: "cargo", args: ["clippy", "--locked", "-p", "runtime", "--all-targets", "--", "-D", "warnings"]}
	previewTest: {command: "cargo", args: ["test", "--locked", "-p", "platform", "--features", "deployer", "preview_"]}
	registryTest: {command: "cargo", args: ["test", "--locked", "-p", "deploy", "-p", "platform", "-p", "cli", "--features", "platform/deployer"]}
	registryCheck: {command: "cargo", args: ["clippy", "--locked", "-p", "deploy", "-p", "platform", "-p", "cli", "--features", "platform/deployer", "--all-targets", "--", "-D", "warnings"]}
	authorCompilerTest: {
		dependsOn: [install]
		command: "deno"
		env: {CI: "1"}
		args: ["task", "--filter", "@apsides/compiler", "test"]
	}
	authorCompilerCheck: {
		dependsOn: [install]
		command: "deno"
		env: {CI: "1"}
		args: ["task", "--filter", "@apsides/compiler", "typecheck"]
	}
	authorCheck: {
		dependsOn: [install]
		command: "deno"
		env: {CI: "1"}
		args: ["task", "--filter", "@apsides/kubernetes", "typecheck"]
	}
	authorTest: {
		dependsOn: [install]
		command: "deno"
		env: {CI: "1"}
		args: ["task", "--filter", "@apsides/kubernetes", "test"]
	}
	docsInstall: {command: "deno", args: ["task", "--cwd", "docs", "install"], env: {CI: "1"}}
	docsContent: {command: "deno", args: ["task", "--cwd", "docs", "prepare:content"]}
	docsBuild: {
		dependsOn: [docsInstall, docsContent]
		command: "deno"
		args: ["task", "--cwd", "docs", "build"]
	}
	docsDev: {
		dependsOn: [docsInstall, docsContent]
		command: "deno"
		args: ["task", "--cwd", "docs", "dev"]
	}
	install: {
		command: "sh"
		args: ["-c", "deno install --frozen && deno run --allow-all packages/compiler/src/kubernetes.ts"]
		env: {CI: "1"}
	}
	// aps compile locks the generated controller offline against the workspace
	// Cargo.lock, so every crate for every platform must be fetched, not only
	// those this host builds.
	build: {command: "sh", args: ["-c", "cargo fetch --locked && cargo build --locked -p cli"]}
	// Flat CI tasks (no dependsOn chain) matching .github/workflows/check.yml's credential-free
	// `check` and `quint` jobs. Kept flat to avoid cuenv evaluation timeouts on nested dependencies.
	ciCheck: schema.#Task & {
		description: "Build CLI, authoring/editor/diff checks, Rust unit tests and lints, and docs"
		env: {
			CARGO_INCREMENTAL:        "0"
			CARGO_PROFILE_DEV_DEBUG:  "0"
			CARGO_PROFILE_TEST_DEBUG: "0"
			CI:                       "1"
		}
		command: "nix"
		args: list.Concat([_ciCheckShell, ["""
			rustup toolchain install
			rustup show active-toolchain
			cargo fetch --locked
			cargo build --locked -p cli
			deno install --frozen
			deno run --allow-all packages/compiler/src/kubernetes.ts
			deno task --filter @apsides/kubernetes typecheck
			deno task --filter @apsides/kubernetes test
			deno task --filter @apsides/compiler test
			deno task --filter @apsides/compiler typecheck
			python3 tests/run_authoring_editor.py --aps target/debug/aps
			sh scripts/surface_diff_check.sh work/surface-diff-check
			cargo test --locked -p deploy -p platform -p cli --features platform/deployer
			cargo test --locked -p runtime
			cargo test --locked -p release
			cargo test --locked -p coordination
			cargo test --locked -p inventory
			cargo test --locked -p compiler-core
			cargo test --locked -p container
			cargo test --locked -p packaging
			cargo test --locked -p test-cluster
			cargo test --locked -p acceptance
			cargo clippy --locked -p deploy -p platform -p cli --features platform/deployer --all-targets -- -D warnings
			cargo clippy --locked -p runtime --all-targets -- -D warnings
			cargo clippy --locked -p release --all-targets -- -D warnings
			cargo clippy --locked -p coordination --all-targets -- -D warnings
			cargo check --locked -p coordination --no-default-features
			cargo clippy --locked -p inventory --all-targets -- -D warnings
			cargo clippy --locked -p compiler-core --all-targets -- -D warnings
			cargo clippy --locked -p container --all-targets -- -D warnings
			cargo clippy --locked -p packaging --all-targets -- -D warnings
			cargo clippy --locked -p test-cluster --all-targets -- -D warnings
			cargo clippy --locked -p acceptance --all-targets -- -D warnings
			deno task --cwd docs install
			deno task --cwd docs prepare:content
			deno task --cwd docs build
			"""]])
	}
	ciQuint: schema.#Task & {
		description: "Replay Quint examples, check bounded invariants and reject broken guards"
		command:     "nix"
		args: list.Concat([_ciQuintShell, ["""
			npm ci --prefix verification --ignore-scripts --no-audit --no-fund
			node verification/check.mjs
			"""]])
	}
}
