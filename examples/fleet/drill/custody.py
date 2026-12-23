"""Exercise the actual archive CLI. External storage receipts are synthetic."""
from pathlib import Path

from demo import digest, run, write
from journal import load, now, require


def preserve(drill, target, label, *, release=None, trust=None, source=None, catalog=None):
    store = drill.output / "objects"
    store.mkdir(mode=0o700, exist_ok=True)
    options = ["--release", release, "--trust-policy", trust] if release else []
    reference = run(drill.aps, "archive", "--target", target, "--source", source or drill.source,
                    "--platform", drill.platform, "--snapshots", drill.output / "snapshots",
                    "--catalog", catalog or drill.output / "original/catalog.json", "--store", store, *options)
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

def probe_archives(drill, ticket):
    """Verify both complete test-signed releases from storage in fresh processes."""
    from hashlib import sha256
    proofs, receipts = {}, {}
    for key, selection in drill.custody.items():
        folder = drill.output / ("probe-" + digest(ticket)[7:19] + "-" + key)
        receipts[key] = load(selection["receipt"])
        reference = restore(drill, selection, folder, trust=drill.trust)
        artifact = reference["artifact"]
        signed = folder / "release"
        expected = load(signed / "release.json")["files"]
        proofs[key] = {name: "sha256:" + sha256((signed / name).read_bytes()).hexdigest()
                       for name in (*expected, "release.json", "provenance.sigstore.json")}
        require(proofs[key] == {**expected, "release.json": artifact["releaseDigest"],
                                "provenance.sigstore.json": artifact["provenanceDigest"]},
                "custodian read-back differs from signed release")
    release = ticket["subject"]["release"]
    require(proofs["current"]["release.json"] == release["releaseDigest"]
            and proofs["previous"]["release.json"] != release["releaseDigest"],
            "missing current or predecessor custody")
    at = now()
    status = {"ticketDigest": digest(ticket), "observedAt": at, "expiresAt": at + 240,
              "readbackDigest": drill.evidence(proofs), **receipts}
    write(drill.output / "retention.json",
          drill.waves.sign("retention", "rollback-availability", status))


def archive_fleet(drill):
    """Store every target before upgrade. Keep only digests in the rollback request."""
    selectors = {}
    for target in drill.plan["targets"]:
        stored = preserve(drill, target, target)
        selectors[target] = stored["manifest"]
    # The simulated change authority reviews this exact set separately from
    # the local archive. Never select an unverified "latest" in the store.
    proof = drill.waves.sign("review", "drill-rollback-request", selectors)
    write(drill.output / "rollback-request.json", proof)
    return digest(proof)


def recover_fleet(drill, request_digest):
    """Rebuild a candidate after discarding the in-memory compilation."""
    from concurrent.futures import ThreadPoolExecutor
    request = load(drill.output / "rollback-request.json")
    require(digest(request) == request_digest, "rollback selection changed")
    selectors = request["payload"]
    approved = load(drill.waves.folder / "0001.json")["proposal"]["review"]["payload"]
    require(selectors.keys() == approved["releases"].keys(), "missing target archive")
    work = drill.output / "recovered"
    work.mkdir(mode=0o700)

    # Verify every selection against the same fresh snapshots before any
    # compiler starts. Re-resolve from fresh observations before approval.
    for target in selectors:
        selection = {"receipt": drill.output / "evidence" / (target + "-custody.json"),
                     "target": target, "manifest": selectors[target]}
        root = work / target
        reference = restore(drill, selection, root)
        require("artifact" not in reference and load(root / "resolution.json") == approved["resolution"],
                "restored source differs from the witnessed baseline")

    def rebuild(target):
        root = work / target
        plan = root / "resolution.json"
        entry = load(root / "source/apsides.lock.json")["entry"]
        review = run(drill.aps, "compile", "--plan", plan, "--target", target,
                     "--source", root / "source" / entry, "--output", root / "compiled")
        require(digest(review) == approved["releases"][target]["releaseDigest"],
                "recompiled rollback differs from the witnessed baseline")
        return target, review

    with ThreadPoolExecutor(max_workers=2) as pool:
        reviews = dict(pool.map(rebuild, selectors))
    return load(work / "qa/resolution.json"), reviews
