"""Negative controls for release-grade rollback proof in the local QA lab."""
from copy import deepcopy
from pathlib import Path
from shutil import copytree
import subprocess

from journal import digest, load, now, require, write


def refused(drill, args, reason):
    result = subprocess.run([drill.aps, "fleet", *args], text=True, capture_output=True,
                            timeout=15, check=False)
    require(result.returncode != 0 and not result.stdout and reason in result.stderr,
            f"expected rollback hold for {reason}")


def storage(drill):
    selected = drill.custody["current"]
    store = copytree(drill.output / "objects", drill.output / "damaged")
    output = drill.output / "must-remain-absent"
    flags = ["restore", "--target", "qa", "--output", output, "--store", store,
             "--policy", drill.waves.policy, "--pin", selected["receipt"],
             "--manifest-digest", selected["manifest"], "--platform", drill.platform,
             "--snapshots", drill.output / "snapshots"]
    index = load(store / selected["manifest"][7:])
    changed = ["release.json", "provenance.sigstore.json", "sbom.json", "controller.oci.tar",
               "apsides-controller", "build-inputs.json", "ir.json"]
    for name in changed:
        path = store / index["release"]["files"][name][7:]
        data = path.read_bytes()
        path.write_bytes(b"damaged")
        refused(drill, [*flags, "--trust-policy", drill.trust], "integrity")
        require(not output.exists(), "partial signed release was published")
        path.write_bytes(data)

    refused(drill, flags, "requires the matching external trust")
    trust = load(drill.trust)
    trust["approvedCompilerDigests"].append(digest("another approved compiler"))
    alternate = drill.output / "alternate-trust.json"
    write(alternate, trust)
    refused(drill, [*flags, "--trust-policy", alternate], "trust differs from retained evidence")
    require(not output.exists(), "changed trust recovered release bytes")

    # An explicit request for source must never emit prior executable bytes.
    catalog = drill.output / "original/catalog.json"
    fresh = drill.output / "source-rebuild"
    target = flags.index("--output") + 1
    flags[target] = fresh
    from demo import run
    proof = run(drill.aps, *flags, "--for-rebuild", "--catalog", catalog,
                "--catalog-digest", digest(load(catalog)))
    require(proof["forRebuild"] and not proof["releaseRestored"]
            and not (fresh / "release").exists()
            and (fresh / "source/apsides.lock.json").is_file(), "unsafe source-only rebuild")
    return changed


def checks(drill, invocation):
    start = drill.waves.read()["head"]
    damaged = storage(drill)
    path = Path(load(Path(invocation))["retention"])
    receipt = load(path)
    report = receipt["payload"]
    flags = ["preflight", "--context", invocation]

    def reject(payload, why, signer="retention"):
        write(path, drill.waves.sign(signer, "rollback-availability", payload))
        refused(drill, flags, why)

    try:
        reject(report, "signature does not match", signer="review")
        reject({**report, "expiresAt": now()}, "stale or mismatched rollback")
        reject({**report, "ticketDigest": digest("other")}, "stale or mismatched rollback")
        reject({k: v for k, v in report.items() if k != "previous"}, "rollback baseline")
        prior = deepcopy(report["previous"]["payload"])
        prior["retainedUntil"] = now() + 600
        short = drill.waves.sign("retention", "rollback-archive", prior)
        reject({**report, "previous": short}, "shorter than the reviewed window")
        current = deepcopy(report["current"]["payload"])
        current["archive"].pop("artifact")
        source = drill.waves.sign("retention", "rollback-archive", current)
        reject({**report, "current": source}, "requires a retained signed release")
    finally:
        write(path, receipt)
    require(drill.waves.read()["head"] == start, "denied storage attempts changed the journal")
    return {"testSignedReleases": 2, "damagedFilesDenied": damaged,
            "changedTrust": "denied", "missingTrust": "denied", "sourceOnlyActivation": "denied",
            "wrongSigner": "denied", "expired": "denied", "wrongTicket": "denied",
            "missingPredecessor": "denied", "shortWindow": "denied", "journalUnchanged": True,
            "externalReceipts": "simulated"}
