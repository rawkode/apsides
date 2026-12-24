"""Construct and verify a single Linux CLI distribution before isolated signing."""
import argparse
import base64
import gzip
import hashlib
import json
import os
import re
import stat
import subprocess
import sys
import tarfile
import tempfile
import tomllib
from pathlib import Path, PurePosixPath

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import package_cli
import shop_evidence

ARCHIVE = "aps-linux-amd64.tar.gz"
BOM = "aps.cdx.json"
MANIFEST = "manifest.json"
RECEIPT = "acceptance.json"
REPO = "rawkode/apsides"
WORKFLOW = REPO + "/.github/workflows/release.yml@refs/heads/main"
# Keep these exact IDs in sync with Recorder::check in crates/acceptance/tests/kind.
# Every scenario also records a successful operator installation in Scenario::prepare.
SCENARIOS = {
    "cnpg-upgrade": {
        "a-initial-commits-under-restricted-ceiling",
        "b-successor-rejected-before-successor-objects",
        "c-successor-commits-after-ceiling-widened",
        "d-old-generation-identity-retired", "e-row-and-volumes-preserved",
        "f-input-reactions", "g-secret-and-rollout-key-canary-scan",
    },
    "ownership-collision": {
        "owner-preview-mutates-nothing-and-is-reported",
        "claim-collision-refused-without-state-change",
    },
    "uncertain-writer": {"lost-writer-evidence-blocks-activation"},
    "phase-interruption": {
        f"interrupted-after-{phase}-resumes-to-commit"
        for phase in ("planned", "staged", "quiesced", "activated", "cleaning")
    },
    "cleanup-finalizer": {
        "predecessor-committed-with-claimed-backup",
        "finalizer-pending-then-last-type-cleanup",
        "unclaimed-backup-preserved-and-no-backup-access",
    },
    "cleanup-replacement": {
        "predecessor-committed-with-claimed-backup",
        "replacement-uid-refused-with-original-claim-retained",
        "unclaimed-backup-preserved-and-no-backup-access",
    },
    "cluster-wide": {
        "controller-applied-every-object",
        "controller-deleted-only-what-the-program-dropped",
    },
    "stateless": {"stateless-cleanup"},
    "handler-output": {
        "1-first-invocation-writes-exactly-its-keys",
        "1-chained-handler-summarizes-the-committed-output",
        "2-changed-input-drops-the-key-it-no-longer-writes",
        "2-chained-handler-follows-the-changed-output",
        "3-foreign-key-survives-and-is-never-co-owned",
        "3-chained-handler-reads-the-whole-output",
        "4-restart-seeds-and-rewrites-nothing",
    },
    "reactive-shop": shop_evidence.CHECKS,
    "runtime-credentials": {
        "a-writers-carry-policy-image-pull-secrets", "b-projected-token-bound-to-the-proxy-pod",
        "c-declared-capabilities-gaps-and-denials", "d-subject-access-reviews-match",
        "e-sensitive-revision-change-observed-and-removed", "f-runtime-binding-unchanged",
        "g-token-secret-and-rollout-key-canary-scan",
    },
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def encoded(value):
    return (json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False) + "\n").encode()


def sha(path):
    require(stat.S_ISREG(path.lstat().st_mode), "expected regular file")
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def trusted_context(env, checkout):
    require(env["GITHUB_REPOSITORY"] == REPO and env["GITHUB_REF"] == "refs/heads/main"
            and env["GITHUB_REF_PROTECTED"] == "true" and env["GITHUB_EVENT_NAME"] == "workflow_dispatch"
            and env["GITHUB_WORKFLOW_REF"] == WORKFLOW, "untrusted release workflow")
    require(re.fullmatch("[0-9a-f]{40}", checkout)
            and env["GITHUB_SHA"] == env["GITHUB_WORKFLOW_SHA"] == checkout, "wrong release commit")
    require(all(re.fullmatch("[1-9][0-9]*", env[key]) for key in ("GITHUB_RUN_ID", "GITHUB_RUN_ATTEMPT")),
            "invalid workflow run")
    return {"commit": checkout, "workflow": WORKFLOW, "run": env["GITHUB_RUN_ID"],
            "attempt": env["GITHUB_RUN_ATTEMPT"]}


def asset_manifest(prefix):
    share = prefix / "share/apsides"
    require(not any((prefix / path).is_symlink() for path in ("share", "share/apsides", "bin")),
            "unexpected symlink root")
    manifest = prefix / "asset-manifest.json"
    raw = package_cli.manifest_bytes(package_cli.asset_entries(share))
    require(raw == manifest.read_bytes(), "asset tree changed")
    return sha(manifest)


def package(prefix, destination):
    """Normalize timestamps, modes, uid/gid and archive order. Never emit hard links."""
    asset_manifest(prefix)
    with destination.open("xb") as stream, gzip.GzipFile(
        filename="", mode="wb", fileobj=stream, mtime=0, compresslevel=6
    ) as gz, tarfile.open(fileobj=gz, mode="w|") as archive:
        for path in sorted(prefix.rglob("*")):
            rel = path.relative_to(prefix).as_posix()
            info = tarfile.TarInfo("aps/" + rel)
            mode = path.lstat().st_mode
            if stat.S_ISREG(mode):
                info.size = path.stat().st_size
                info.mode = 0o755 if mode & 0o111 else 0o644
                with path.open("rb") as src:
                    archive.addfile(info, src)
                continue
            if stat.S_ISDIR(mode):
                info.type, info.mode = tarfile.DIRTYPE, 0o755
            else:
                require(stat.S_ISLNK(mode) and rel.startswith("share/apsides/"), "unsafe CLI member")
                info.type, info.linkname = tarfile.SYMTYPE, os.readlink(path)
            archive.addfile(info)


def unpack(archive_path, directory):
    """Only consume the archive *after* independently verifying its digest."""
    directory.mkdir(mode=0o700)
    with tarfile.open(archive_path, mode="r:gz") as archive:
        seen = set()
        total = 0
        for member in archive:
            path = PurePosixPath(member.name)
            require(path.parts[:1] == ("aps",) and ".." not in path.parts
                    and member.name == str(path) and path not in seen, "invalid archive path")
            require(member.isfile() or member.isdir() or member.issym(), "unsupported member")
            require(not member.issym() or (path.parts[:3] == ("aps", "share", "apsides")
                    and not os.path.isabs(member.linkname)), "unexpected symlink")
            total += member.size
            require(len(seen) < 21000 and 0 <= member.size <= 512 * 1024**2
                    and total <= 1024**3, "oversized CLI")
            require(not any((directory / p).is_symlink() for p in path.parents), "indirect archive path")
            seen.add(path)
            archive.extract(member, path=directory, filter="data")
    prefix = directory / "aps"
    for path, allowed in ((prefix, {"bin", "share", "asset-manifest.json"}),
                          (prefix / "bin", {"aps"}), (prefix / "share", {"apsides"})):
        require({p.name for p in path.iterdir()} == allowed, "unexpected CLI layout")
    require(os.access(prefix / "bin/aps", os.X_OK), "non-executable CLI")
    return prefix


def sbom(prefix, commit):
    """CycloneDX lock inventory. Covers build, optional and test dependencies too."""
    share = prefix / "share/apsides"
    cargo = tomllib.loads((share / "Cargo.lock").read_text())
    # Bun writes trailing commas. Strip only commas outside JSON strings,
    # without executing any candidate code while verifying an archive.
    text = (share / "bun.lock").read_text()
    bun = json.loads(re.sub(r'"(?:\\.|[^"\\])*"|,(?=\s*[]}])',
                            lambda match: "" if match[0] == "," else match[0], text))
    require(cargo["version"] == 4 and bun["lockfileVersion"] == 2 and bun["packages"], "unsupported locks")
    components = []
    for crate in cargo["package"]:
        component = {"type": "library", "group": "cargo", "name": crate["name"], "version": crate["version"]}
        if "source" in crate:
            require(re.fullmatch("[0-9a-f]{64}", crate["checksum"]), "missing Cargo checksum")
            component["hashes"] = [{"alg": "SHA-256", "content": crate["checksum"]}]
        components.append(component)
    for key, dep in sorted(bun["packages"].items()):
        require(isinstance(dep, list) and len(dep) in (1, 4), "unexpected Bun package tuple")
        name, version = dep[0].rsplit("@", 1)
        if len(dep) == 1:
            workspace = version.removeprefix("workspace:")
            require(workspace != version and bun["workspaces"][workspace]["name"] == name == key,
                    "unknown Bun workspace")
            continue
        alg, integrity = dep[3].split("-", 1)
        raw = base64.b64decode(integrity, validate=True)
        require(alg == "sha512" and len(raw) == 64, "unexpected npm digest")
        components.append({"type": "library", "group": "npm", "name": name, "version": version,
                           "hashes": [{"alg": "SHA-512", "content": raw.hex()}]})
    return {"bomFormat": "CycloneDX", "specVersion": "1.6", "version": 1,
            "metadata": {"component": {"type": "application", "name": "aps", "version": commit,
                                       "hashes": [{"alg": "SHA-256", "content": sha(prefix / "bin/aps")}]},
                         "properties": [{"name": "apsides:scope", "value": "Cargo.lock and bun.lock"},
                                        {"name": "apsides:assetManifest", "value": asset_manifest(prefix)}]},
            "components": components}


def manifest(dist, context):
    return {**context, "schemaVersion": "apsides.dev/cli-stage/v1",
            "sha256": {x: sha(dist / x) for x in (ARCHIVE, BOM)}}


def stage(prefix, dist, context):
    dist.mkdir(mode=0o700)
    package(prefix, dist / ARCHIVE)
    (dist / BOM).write_bytes(encoded(sbom(prefix, context["commit"])))
    (dist / MANIFEST).write_bytes(encoded(manifest(dist, context)))
    return sha(dist / MANIFEST)


def verify(dist, expected, context, extract):
    require({p.name for p in dist.iterdir()} == {ARCHIVE, BOM, MANIFEST}, "unexpected candidate files")
    require(sha(dist / MANIFEST) == expected, "unapproved manifest")
    require(encoded(manifest(dist, context)) == (dist / MANIFEST).read_bytes(), "stage context or bytes changed")
    prefix = unpack(dist / ARCHIVE, extract)
    require((dist / BOM).read_bytes() == encoded(sbom(prefix, context["commit"])), "unrelated SBOM")
    return prefix


def report_hashes(results):
    reports = {}
    for scenario in sorted(SCENARIOS):
        path = results / scenario / "report.json"
        raw = path.read_bytes()
        report = json.loads(raw)
        outcome = report["outcome"]
        checks = report.get("checks")
        expected = SCENARIOS[scenario] | {"cnpg-operator-installed"}
        require(report["schemaVersion"] == "apsides.dev/acceptance-report/v1"
                and outcome["scenario"] == scenario and outcome["passed"] is True
                and outcome["error"] is None and outcome["clusterDisposition"] == "deleted"
                and outcome["clusterAbsent"] is True
                and isinstance(checks, list) and len(checks) == len(expected)
                and all(isinstance(c, dict) and isinstance(c.get("check"), str)
                        and c.get("passed") is True and isinstance(c.get("evidence"), dict)
                        and c["evidence"] for c in checks)
                and {c["check"] for c in checks} == expected,
                "failed or incomplete acceptance: " + scenario)
        if scenario == "reactive-shop":
            shop_evidence.verify({check["check"]: check["evidence"] for check in checks})
        reports[scenario] = hashlib.sha256(raw).hexdigest()
    return reports


def receipt(results, tested, staged_digest, context):
    inputs = json.loads((results.parent / "inputs.json").read_bytes())
    require(Path(inputs["aps"]) == tested / "bin/aps", "acceptance used a different CLI")
    reports = report_hashes(results)
    return {**context, "schemaVersion": "apsides.dev/cli-acceptance/v1",
            "stage": staged_digest, "binary": sha(tested / "bin/aps"), "reports": reports}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("stage", "verify", "accept"))
    parser.add_argument("--dist", type=Path, required=True)
    parser.add_argument("--prefix", type=Path, required=True)
    args = parser.parse_args()
    checkout = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    ctx = trusted_context(os.environ, checkout)
    dist, prefix = args.dist, args.prefix
    if args.action == "stage":
        print(stage(prefix, dist, ctx))
        return
    expected = os.environ["EXPECTED_STAGE"]
    if args.action == "verify":
        require(prefix.name == "aps", "invalid installation prefix")
        verify(dist, expected, ctx, prefix.parent)
        return
    with tempfile.TemporaryDirectory() as directory:
        pristine = verify(dist, expected, ctx, Path(directory) / "check")
        require(sha(pristine / "bin/aps") == sha(prefix / "bin/aps")
                and asset_manifest(pristine) == asset_manifest(prefix), "tested CLI changed")
    evidence = receipt(ROOT / "work/acceptance/results", prefix, expected, ctx)
    (dist / RECEIPT).write_bytes(encoded(evidence))
    print(sha(dist / RECEIPT))


if __name__ == "__main__":
    main()
