"""Exercise the actual archive CLI. External storage receipts are synthetic."""
from pathlib import Path

from demo import digest, run, write
from journal import load, now, require


def preserve(drill, target, label, *, release=None, trust=None):
    store = drill.output / "objects"
    store.mkdir(mode=0o700, exist_ok=True)
    options = ["--release", release, "--trust-policy", trust] if release else []
    reference = run(drill.aps, "archive", "--target", target, "--source", drill.source,
                    "--platform", drill.platform, "--snapshots", drill.output / "snapshots",
                    "--catalog", drill.output / "original/catalog.json", "--store", store, *options)
    require(("artifact" in reference) == bool(release), "incomplete archive")
    # Production needs independently backed-up image bytes and dependencies,
    # plus their own proof of custody. This lab has no external storage service.
    at = now()
    payload = {"fleetId": drill.waves.pins["fleetId"], "archive": reference,
               "archivedAt": at, "retainedUntil": at + 86400,
               "imageReceiptDigest": digest(["fixture-image", reference["image"]]),
               "dependencyReceiptDigest": digest(["fixture-dependencies", reference["sourcesDigest"]])}
    receipt = drill.output / "evidence" / (label + "-custody.json")
    write(receipt, drill.waves.sign("retention", "rollback-archive", payload))
    # Put the independently reviewed selector outside the archive.
    return {"target": target, "manifest": reference["manifestDigest"], "receipt": receipt}


def restore(drill, selection, output, *, trust=None):
    options = ["--trust-policy", trust] if trust else []
    result = run(drill.aps, "restore", "--target", selection["target"],
                    "--manifest-digest", selection["manifest"], "--pin", selection["receipt"],
                    "--policy", drill.waves.policy, "--store", drill.output / "objects",
                    "--platform", drill.platform, "--snapshots", drill.output / "snapshots",
                    "--output", Path(output), *options)
    reference = result["archive"]
    require(not result["forRebuild"] and result["releaseRestored"] == bool(trust)
            and result["resolutionDigest"] == digest(load(Path(output) / "resolution.json"))
            and reference == load(selection["receipt"])["payload"]["archive"],
            "restored bytes differ from independent receipt")
    return reference
