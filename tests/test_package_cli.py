#!/usr/bin/env python3
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import tomllib
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    "package_cli", ROOT / "scripts/package_cli.py"
)
if SPEC is None or SPEC.loader is None:
    raise RuntimeError("package_cli module is unavailable")
package_cli = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(package_cli)


class PackageCliTests(unittest.TestCase):
    def test_source_closure_is_exact_and_tracked(self):
        files = set(package_cli.source_files())
        self.assertIn("Cargo.lock", files)
        self.assertIn("rust-toolchain.toml", files)
        self.assertIn("packages/compiler/src/compiler.ts", files)
        self.assertIn("packages/compiler/src/crds.ts", files)
        self.assertIn("packages/compiler/src/source-lock.ts", files)
        self.assertIn("packages/kubernetes/src/model.ts", files)
        self.assertIn("scripts/runtime-base/reference", files)
        self.assertIn("crates/packaging/build.rs", files)
        self.assertFalse(any(path.startswith("scripts/") and path.endswith(".py") for path in files))
        for crate in package_cli.CRATES:
            self.assertIn(f"crates/{crate}/Cargo.toml", files)
            self.assertTrue(any(path.startswith(f"crates/{crate}/src/") for path in files))
        self.assertFalse(any(path.endswith(".test.ts") for path in files))
        members = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["members"]
        for member in members:
            self.assertIn(f"{member}/Cargo.toml", files)
        self.assertFalse(
            any(path.startswith(f"crates/{crate}/tests/") for crate in package_cli.CRATES for path in files)
        )

    def test_manifest_records_regular_files_and_internal_symlinks(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "store/pkg").mkdir(parents=True)
            (root / "store/pkg/index.js").write_text("export {};\n")
            (root / "node_modules").mkdir()
            (root / "node_modules/pkg").symlink_to("../store/pkg")
            entries = package_cli.asset_entries(root)
            self.assertEqual(
                entries,
                {
                    "node_modules/pkg": "symlink:../store/pkg",
                    "store/pkg/index.js": "sha256:"
                    "8e609bb71c20b858c77f0e9f90bb1319db8477b13f9f965f1a1e18524bf50881",
                },
            )
            self.assertEqual(json.loads(package_cli.manifest_bytes(entries)), entries)

    def test_manifest_rejects_dangling_and_escaping_symlinks(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "dangling").symlink_to("missing")
            with self.assertRaises(package_cli.PackagingError):
                package_cli.asset_entries(root)
            (root / "dangling").unlink()
            (root / "escape").symlink_to("../outside")
            with self.assertRaises(package_cli.PackagingError):
                package_cli.asset_entries(root)

    def test_manifest_enforces_entry_depth_and_byte_budgets(self):
        cases = [
            ("MAX_ENTRIES", 1, "entry limit"),
            ("MAX_DEPTH", 0, "depth limit"),
            ("MAX_FILE_BYTES", 2, "oversized file"),
            ("MAX_TREE_BYTES", 5, "total byte limit"),
        ]
        for limit, value, message in cases:
            with self.subTest(limit=limit), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                (root / "nested").mkdir()
                (root / "first").write_bytes(b"abc")
                (root / "second").write_bytes(b"def")
                with mock.patch.object(package_cli, limit, value):
                    with self.assertRaisesRegex(package_cli.PackagingError, message):
                        package_cli.asset_entries(root)

    def test_package_rejects_non_posix_platform_before_writes(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            with mock.patch.object(package_cli.sys, "platform", "win32"):
                with self.assertRaisesRegex(package_cli.PackagingError, "Darwin and Linux"):
                    package_cli.package(root / "prefix", root / "target", "release")
            self.assertFalse((root / "prefix").exists())
            self.assertFalse((root / "target").exists())

    def test_install_uses_the_pinned_deno_and_frozen_lock(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            with mock.patch.object(package_cli, "_run") as run:
                run.return_value = f"deno {package_cli.DENO} (stable, release, aarch64-apple-darwin)"
                package_cli._install_javascript(root)
            self.assertEqual(run.call_args_list[0].args[0], ["deno", "--version"])
            self.assertEqual(run.call_args.args[0], ["deno", "install", "--frozen"])
            self.assertEqual(run.call_args.kwargs["cwd"], root)
            self.assertEqual(run.call_args.kwargs["env"]["CI"], "1")

    def test_packaged_deno_uses_installed_modules_without_rewriting_verified_assets(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            config = root / "deno.json"
            config.write_text('{"workspace":["pkg"],"nodeModulesDir":"auto"}')
            store = root / "node_modules/.deno"
            store.mkdir(parents=True)
            for name in (".setup-cache.bin", ".deno.lock", "dependency.js"):
                (store / name).write_bytes(b"test")
            package_cli._freeze_javascript(root)
            self.assertEqual(json.loads(config.read_bytes()), {"workspace": ["pkg"], "nodeModulesDir": "manual"})
            self.assertEqual(list(store.iterdir()), [store / "dependency.js"])
            self.assertIn("node_modules/.deno/dependency.js", package_cli.asset_entries(root))

    def test_freeze_rejects_symlinked_store(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "deno.json").write_text("{}")
            (root / "node_modules").mkdir()
            (root / "node_modules/.deno").symlink_to(root)
            marker = root / ".setup-cache.bin"
            marker.write_text("untouched")
            with self.assertRaises(package_cli.PackagingError):
                package_cli._freeze_javascript(root)
            self.assertEqual(marker.read_text(), "untouched")

    def test_install_rejects_an_unpinned_deno_host(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            with mock.patch.object(package_cli, "_run") as run:
                run.return_value = "deno 2.0.0 (stable, release, aarch64-apple-darwin)"
                with self.assertRaisesRegex(package_cli.PackagingError, "must be Deno"):
                    package_cli._install_javascript(root)

    def test_package_rejects_existing_output_before_commands(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            output = root / "prefix"
            output.mkdir()
            with self.assertRaisesRegex(package_cli.PackagingError, "output already exists"):
                package_cli.package(output, root / "target", "dev")

    def test_package_creates_a_missing_output_parent(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            output = root / "new/work/prefix"
            with mock.patch.object(
                package_cli,
                "_copy_sources",
                side_effect=package_cli.PackagingError("stop after parent creation"),
            ):
                with self.assertRaisesRegex(package_cli.PackagingError, "stop after parent"):
                    package_cli.package(output, root / "target", "dev")
            self.assertTrue(output.parent.is_dir())
            self.assertFalse(output.exists())

    def test_build_wrapper_preserves_arguments_and_remaps_only_known_roots(self):
        with tempfile.TemporaryDirectory(prefix="rustc test ") as tmp:
            source = Path(tmp).resolve()
            cache = source.parent / "cargo cache"
            original = dict(os.environ, RUSTC_WRAPPER="other", RUSTC_WORKSPACE_WRAPPER="other",
                            CARGO_HOME=str(cache))
            env = package_cli.rust_environment(source, original)
            self.assertEqual(env["RUSTC_WORKSPACE_WRAPPER"], "")
            self.assertEqual(original["RUSTC_WORKSPACE_WRAPPER"], "other")
            self.assertEqual(original["RUSTC_WRAPPER"], "other")
            wrapper = env["RUSTC_WRAPPER"]
            self.assertEqual(Path(wrapper), ROOT / "scripts/release/rustc.sh")
            # Substitute a local argument recorder for rustc, including -vV
            # probes made before Cargo has selected a crate.
            def arguments(directory):
                command = [wrapper, sys.executable, "-c", "import json,sys; print(json.dumps(sys.argv[1:]))",
                           "--crate-name", "small", "a path/file.rs"]
                return json.loads(subprocess.check_output(
                    command, env=dict(env, CARGO_MANIFEST_DIR=str(directory))))

            flags = ["--crate-name", "small", "a path/file.rs"]
            registry = f"--remap-path-prefix={cache}/registry/src=/cargo/registry/src"
            self.assertEqual(arguments(""), flags)
            self.assertEqual(arguments(str(source) + "-other/crates/runtime"), [*flags, registry])
            self.assertEqual(arguments(source / "crates/runtime"),
                             [*flags, f"--remap-path-prefix={source}=/apsides", registry])

    def test_dev_profile_reads_the_cargo_debug_output(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            executable = root / "target/debug/aps"
            executable.parent.mkdir(parents=True)
            executable.write_bytes(b"aps")
            with mock.patch.object(package_cli, "_run") as run:
                selected = package_cli._build_cli(root, root / "target", "dev", "a" * 64)
            self.assertEqual(selected, executable)
            self.assertIn("dev", run.call_args.args[0])
            env = run.call_args.kwargs["env"]
            self.assertEqual(env["RUSTC_WORKSPACE_WRAPPER"], "")
            self.assertEqual(env["APS_REMAP_ROOT"], str(root.resolve()))
            self.assertEqual(Path(env["RUSTC_WRAPPER"]), ROOT / "scripts/release/rustc.sh")


if __name__ == "__main__":
    unittest.main()
