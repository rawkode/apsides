"""Check a packaged Linux CLI and build its moved reactive controller with frozen Cargo."""
import argparse
import json
import os
import shutil
import subprocess
import tempfile
import tomllib
from pathlib import Path

from gate import ROOT, asset_manifest, package_cli, require, sha


def files(root):
    """Include the completion marker and every compiler output, even unlisted files."""
    result = {}
    for path in root.rglob("*"):
        require(not path.is_symlink(), "link in compiler output")
        if not path.is_dir():
            result[path.relative_to(root).as_posix()] = sha(path)
    return result


def inspect(artifact):
    tree = files(artifact)
    manifest = json.loads((artifact / "manifest.json").read_bytes())
    expected = {name: "sha256:" + digest for name, digest in tree.items() if name != "manifest.json"}
    require(manifest["files"] == expected, "incomplete compiled inventory")
    handlers = json.loads((artifact / "ir.json").read_bytes())["handlers"]
    declared = {"controller/src/handlers/" + h["id"] + ".js": h["bundleSha256"] for h in handlers}
    bundles = {k: v for k, v in tree.items() if k.startswith("controller/src/handlers/")}
    require(len(handlers) == len(declared) == 12 and declared == bundles, "wrong reactive bundles")
    return tree


def check_paths(metadata, root):
    local = {Path(p["manifest_path"]).resolve(strict=True) for p in metadata["packages"]
             if p["source"] is None}
    controller = root / "controller"
    manifest = controller / "Cargo.toml"
    crates = controller / "workspace/crates"
    require(manifest in local and crates / "runtime/Cargo.toml" in local
            and all(p == manifest or p.is_relative_to(crates) for p in local),
            "controller needs an external path dependency")


def identity(prefix):
    return sha(prefix / "bin/aps"), asset_manifest(prefix)


def relocate(prefix, target, work):
    env = dict(os.environ, CARGO_NET_OFFLINE="true")
    env["RUSTUP_TOOLCHAIN"] = tomllib.loads((ROOT / "rust-toolchain.toml").read_text())["toolchain"]["channel"]
    host = subprocess.check_output(["rustc", "-vV"], cwd=work, env=env, text=True)
    triple = next(line.removeprefix("host: ") for line in host.splitlines() if line.startswith("host: "))
    pins = json.loads((ROOT / "scripts/rusty-v8/pins.json").read_bytes())["archives"]
    require(triple in pins and env.get("RUSTY_V8_ARCHIVE"), "set RUSTY_V8_ARCHIVE to the pinned Linux archive")
    archive = Path(env["RUSTY_V8_ARCHIVE"]).resolve(strict=True)
    require(sha(archive) == pins[triple]["sha256"], "V8 archive does not match host pin")
    env["RUSTY_V8_ARCHIVE"] = str(archive)

    # A packaged CLI must compile with just Bun and an empty home.
    bun = shutil.which("bun")
    require(bun, "Bun is required")
    bin_dir = work / "bin"
    bin_dir.mkdir()
    (bin_dir / "bun").symlink_to(Path(bun).resolve(strict=True))
    home = work / "home"
    home.mkdir()
    author = {"PATH": str(bin_dir), "HOME": str(home)}

    original = identity(prefix)
    install = work / "initial"
    shutil.copytree(prefix, install, symlinks=True)
    first = work / "first"
    second = work / "second"
    source = ROOT / "examples/reactive/program.tsx"
    for out in (first, second):
        install = install.rename(work / ("cli-" + out.name))
        require(identity(install) == original, "CLI copy changed")
        subprocess.run([install / "bin/aps", "compile", "--source", source, "--output", out],
                       cwd=work, env=author, check=True)
        require(identity(install) == original, "compilation changed the CLI")
    expected = inspect(first)
    require(inspect(second) == expected, "compiled files depend on installation or output path")
    require(files(first.with_suffix(".source")) == files(second.with_suffix(".source")),
            "compiler staging files depend on location")

    # Neither original compiler prefix, output path nor staging directory is available.
    install = install.rename(work / "verification")
    moved = second.rename(work / "moved")
    shutil.rmtree(first)
    for out in (first, second):
        shutil.rmtree(out.with_suffix(".source"))
    # Verification must work without any external commands, including Bun.
    subprocess.run([install / "bin/aps", "verify", "--artifact", moved],
                   cwd=work, env=dict(author, PATH=os.devnull), check=True)
    env = package_cli.rust_environment(moved, env)
    manifest = moved / "controller/Cargo.toml"
    args = ["--frozen", "--manifest-path", manifest]
    metadata = subprocess.check_output(["cargo", "metadata", "--format-version", "1", *args],
                                       cwd=work, env=env)
    check_paths(json.loads(metadata), moved)
    subprocess.run(["cargo", "build", "--release", "--bin", "controller", "--target-dir", target, *args],
                   cwd=work, env=env, check=True)
    binary = target / "release/controller"
    require(binary.is_file() and not binary.is_symlink() and os.access(binary, os.X_OK),
            "missing executable controller")
    require(inspect(moved) == expected, "build changed the artifact")
    require(identity(install) == identity(prefix) == original, "installation changed")
    print(f"Rebuilt relocated controller from {len(expected)} matching files and 12 handler bundles")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--prefix", required=True, type=Path)
    parser.add_argument("--target-dir", required=True, type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="aps-relocation-") as tmp:
        relocate(args.prefix.resolve(strict=True), args.target_dir.resolve(), Path(tmp).resolve())


if __name__ == "__main__":
    main()
