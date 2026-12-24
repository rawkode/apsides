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
ci: {
	providers: ["tartan"]
	pipelines: {
		test: {
			environment: "ci"
			tasks: [_t.ciCheck, _t.ciDocs]
		}
		quint: tasks: [_t.ciQuint]
	}
}

let _nixpkgs = "github:NixOS/nixpkgs/02c087f3fe673c9e317f206a627cb6b910336dbe"
// The nixpkgs above has an older Bun, so both tasks add the version that package.json pins.
let _ciBun = "bun=$(nix build --no-link --print-out-paths --file scripts/ci/bun.nix)\nexport PATH=\"$bun/bin:$PATH\"\n"
let _ciCheckShell = ["shell", for tool in ["rustup", "gcc", "pkg-config", "python3", "git", "openssl"] {"\(_nixpkgs)#\(tool)"}, "-c", "bash", "-euo", "pipefail", "-c"]
let _ciDocsShell = ["shell", "\(_nixpkgs)#git", "-c", "bash", "-euo", "pipefail", "-c"]
let _ciQuintShell = ["shell", for tool in ["jdk21_headless", "curl", "gnutar", "gzip"] {"\(_nixpkgs)#\(tool)"}, "-c", "bash", "-euo", "pipefail", "-c"]

// cuenv runs tasks hermetically by default, in a directory holding only
// their declared inputs. Every task here reads the whole checkout (the Cargo
// workspace, Bun workspaces, docs and examples), so they run in the workspace.
tasks: [_]: schema.#Task & {hermetic: false}

tasks: {
	// Separate the pinned public downloads from the offline and loopback labs.
	fleetFixtures: {command: "python3", args: ["compatibility/fetch.py", "--cache", "work/compatibility/cache", "--live"]}
	gitopsFixtures: {command: "python3", args: ["compatibility/fetch.py", "--cache", "work/gitops", "--gitops"]}
	gitopsTest: {
		dependsOn: [build, install, gitopsFixtures]
		command: "python3"
		args: ["compatibility/gitops_check.py", "--api", "--oci", "--controllers"]
	}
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
		args: ["-c", "bun install --cwd verification --frozen-lockfile --ignore-scripts && bun verification/check.mjs"]
	}
	authoringEditorCheck: {
		dependsOn: [build, install]
		command: "bun"
		args: ["tests/authoring-editor.ts", "--aps", "target/debug/aps"]
	}
	packageCli: {dependsOn: [install], command: "python3", args: ["scripts/package_cli.py", "--output", "work/aps-distribution", "--target-dir", "work/cli-package-target"]}
	packageCliTest: {dependsOn: [install], command: "python3", args: ["tests/test_package_cli.py"]}
	packageCliRelocationTest: {
		dependsOn: [install]
		command: "sh"
		args: ["-c", "cargo fetch --locked && python3 scripts/package_cli.py --output work/aps-distribution --target-dir work/cli-package-target && python3 scripts/release/relocate.py --prefix work/aps-distribution --target-dir work/cli-relocation-target"]
	}
	exampleTypes: {dependsOn: [install], command: "bun", args: ["scripts/example-types.ts"]}
	examples: {
		dependsOn: [build, install]
		command: "bun"
		args: ["run", "examples"]
	}
	exampleFixtures: {command: "python3", args: ["compatibility/fetch.py", "--cache", "work/examples-api", "--examples"]}
	kubernetesApi: {
		dependsOn: [build, install]
		command: "python3"
		args: ["-B", "compatibility/catalogue.py"]
	}
	examplesApi: {
		dependsOn: [build, install, exampleFixtures]
		command: "bun"
		args: ["run", "examples", "--api"]
	}
	sitesKind: {
		dependsOn: [build, install]
		command: "python3"
		args: ["-B", "compatibility/site_check.py", "--kind", "create-disposable"]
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
	// Verify all five generic runner inputs before any native cluster build.
	reactorExamplesCheck: {
		dependsOn: [build, install, exampleFixtures]
		command: "bun"
		args: ["scripts/reactor.ts", "--check-only"]
	}
	reactorClusterTest: {
		dependsOn: [build, install, exampleFixtures]
		command: "bun"
		args: ["scripts/reactor.ts"]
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
		args: ["-c", "bun scripts/example-types.ts && cargo run --locked -p acceptance --bin acceptance-prepare -- --output work/acceptance"]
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
		args: ["-c", "APSIDES_ACCEPTANCE_INPUTS=\"$PWD/work/acceptance/inputs.json\" cargo test --locked -p acceptance --test kind -- --ignored --test-threads=1 --nocapture cleanup:: cluster_wide:: stateless::"]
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
	// Running the controller's tests alone skips the embedded V8 host's
	// isolation, execution budget and pre-thread lockdown tests.
	runtimeTest: {command: "cargo", args: ["test", "--locked", "-p", "runtime", "-p", "engine"]}
	runtimeCheck: {command: "cargo", args: ["clippy", "--locked", "-p", "runtime", "-p", "engine", "--all-targets", "--", "-D", "warnings"]}
	previewTest: {command: "cargo", args: ["test", "--locked", "-p", "platform", "--features", "deployer", "preview_"]}
	registryTest: {command: "cargo", args: ["test", "--locked", "-p", "deploy", "-p", "platform", "-p", "cli", "--features", "platform/deployer"]}
	registryCheck: {command: "cargo", args: ["clippy", "--locked", "-p", "deploy", "-p", "platform", "-p", "cli", "--features", "platform/deployer", "--all-targets", "--", "-D", "warnings"]}
	authorCompilerTest: {
		dependsOn: [install]
		command: "bun"
		env: {CI: "1"}
		args: ["--cwd", "packages/compiler", "run", "test"]
	}
	authorCompilerCheck: {
		dependsOn: [install]
		command: "bun"
		env: {CI: "1"}
		args: ["--cwd", "packages/compiler", "run", "typecheck"]
	}
	authorCheck: {
		dependsOn: [install]
		command: "bun"
		env: {CI: "1"}
		args: ["--cwd", "packages/kubernetes", "run", "typecheck"]
	}
	authorTest: {
		dependsOn: [install]
		command: "bun"
		env: {CI: "1"}
		args: ["--cwd", "packages/kubernetes", "run", "test"]
	}
	docsInstall: {command: "bun", args: ["install", "--cwd", "docs", "--frozen-lockfile", "--ignore-scripts"], env: {CI: "1"}}
	docsContent: {command: "bun", args: ["--cwd", "docs", "run", "prepare:content"]}
	docsBuild: {
		dependsOn: [docsInstall, docsContent]
		command: "bun"
		args: ["--cwd", "docs", "run", "build"]
	}
	docsDev: {
		dependsOn: [docsInstall, docsContent]
		command: "bun"
		args: ["--cwd", "docs", "run", "dev"]
	}
	install: {
		command: "sh"
		args: ["-c", "bun install --frozen-lockfile --ignore-scripts && bun run generate"]
		env: {CI: "1"}
	}
	// The CLI build embeds the controller lock. Fetch all platforms here so
	// native builds and tests can run frozen metadata and vendoring offline.
	build: {command: "sh", args: ["-c", "cargo fetch --locked && cargo build --locked -p cli"]}
	// A push starts a CI task only when it changes one of the task's `inputs`, so a missing
	// path means a check that is silently skipped: add a path when in doubt. Each list was
	// checked against the files a full run of the task opens. Leave out CUE files at the
	// root, because a change to those starts every task.
	//
	// Flat CI tasks (no dependsOn chain) matching .github/workflows/check.yml's credential-free
	// `check` and `quint` jobs. Kept flat to avoid cuenv evaluation timeouts on nested dependencies.
	ciCheck: schema.#Task & {
		description: "Formatting, CLI build, authoring/editor/diff checks, Rust unit tests and lints"
		inputs: [
			"crates",
			"packages",
			"examples",
			"tests",
			"scripts",
			// The Argo renderer and fixtures some Rust tests name.
			"compatibility",
			"Cargo.toml",
			"Cargo.lock",
			"rust-toolchain.toml",
			"package.json",
			"bun.lock",
			"bunfig.toml",
			"tsconfig.json",
			// Not in the repository today. The tools read them once they are.
			".cargo/**",
			"{clippy,.clippy,rustfmt,.rustfmt}.toml",
			"{.npmrc,.env*}",
		]
		env: {
			CARGO_INCREMENTAL:        "0"
			CARGO_PROFILE_DEV_DEBUG:  "0"
			CARGO_PROFILE_TEST_DEBUG: "0"
			CI:                       "1"
		}
		command: "nix"
		args: list.Concat([_ciCheckShell, [_ciBun + """
			rustup toolchain install
			rustup show active-toolchain
			cargo fmt --all --check
			cargo fetch --locked
			cargo build --locked -p cli
			bun install --frozen-lockfile --ignore-scripts
			bun run generate
			bun --cwd packages/kubernetes run typecheck
			bun --cwd packages/kubernetes run test
			bun --cwd packages/compiler run test
			bun --cwd packages/compiler run typecheck
			bun tests/authoring-editor.ts --aps target/debug/aps
			sh scripts/surface_diff_check.sh work/surface-diff-check
			cargo test --locked -p deploy -p platform -p cli --features platform/deployer
			cargo test --locked -p runtime -p engine
			cargo test --locked -p release
			cargo test --locked -p coordination
			cargo test --locked -p inventory
			cargo test --locked -p compiler-core
			cargo test --locked -p container
			cargo test --locked -p packaging
			cargo test --locked -p test-cluster
			cargo test --locked -p acceptance
			cargo clippy --locked -p deploy -p platform -p cli --features platform/deployer --all-targets -- -D warnings
			cargo clippy --locked -p runtime -p engine --all-targets -- -D warnings
			cargo clippy --locked -p release --all-targets -- -D warnings
			cargo clippy --locked -p coordination --all-targets -- -D warnings
			cargo check --locked -p coordination --no-default-features
			cargo clippy --locked -p inventory --all-targets -- -D warnings
			cargo clippy --locked -p compiler-core --all-targets -- -D warnings
			cargo clippy --locked -p container --all-targets -- -D warnings
			cargo clippy --locked -p packaging --all-targets -- -D warnings
			cargo clippy --locked -p test-cluster --all-targets -- -D warnings
			cargo clippy --locked -p acceptance --all-targets -- -D warnings
			"""]])
	}
	ciDocs: schema.#Task & {
		description: "Build the documentation and check its links, also those to files of this repository"
		inputs: [
			"docs",
			// The build fails when a page links to a file that is gone, and pages link into
			// all of these.
			".github",
			"compatibility",
			"crates",
			"examples",
			"packages",
			"scripts",
			"tests",
			"verification",
			"README.md",
			"AGENTS.md",
			"LICENSE",
			"Cargo.toml",
			"Cargo.lock",
			"rust-toolchain.toml",
			"package.json",
			"bun.lock",
			"bunfig.toml",
			"tsconfig.json",
			"{.npmrc,.env*}",
		]
		env: {
			ASTRO_TELEMETRY_DISABLED: "1"
			CI:                       "1"
		}
		command: "nix"
		args: list.Concat([_ciDocsShell, [_ciBun + """
			bun install --cwd docs --frozen-lockfile --ignore-scripts
			bun --cwd docs run prepare:content
			bun --cwd docs run build
			"""]])
	}
	ciQuint: schema.#Task & {
		description: "Replay Quint examples, check bounded invariants and reject broken guards"
		inputs: [
			"verification",
			"scripts/ci",
			"packages/*/package.json",
			"package.json",
			"bun.lock",
			"bunfig.toml",
			"tsconfig.json",
			"{.npmrc,.env*}",
		]
		command: "nix"
		args: list.Concat([_ciQuintShell, [_ciBun + """
			bun install --cwd verification --frozen-lockfile --ignore-scripts
			bun verification/check.mjs
			"""]])
	}
}
