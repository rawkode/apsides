"""Exercise separate real Kubernetes APIs with namespaced profiles. No ambient kubeconfig."""
import argparse
import copy
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time

from access_probe import overgrant
from control_plane import control_plane

HERE = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE / "platform"))
from access import CONTROL, PROFILE, identity, resources
from demo import CATALOG, ROOT, platform_fixtures, run, write


NS = "/api/v1/namespaces/"
USERS = [identity(user) for user in ("reader", "publisher", "telemetry", "verifier")]


def role_label(server, ns, role):
    server.request(NS + ns, "PATCH", {"metadata": {"labels": {"apsides.dev/profile-role": role}}},
                   content_type="application/merge-patch+json")


def create(server, ns, data):
    namespace = server.request(NS.rstrip("/"), "POST", {
        "apiVersion": "v1", "kind": "Namespace", "metadata": {"name": ns}})
    body = {"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": PROFILE}}
    if data:
        body["data"] = data
    cm = server.request(NS + ns + "/configmaps", "POST", body)
    return namespace["metadata"]["uid"], cm["metadata"]["uid"]


def cm_url(ns):
    return NS + ns + "/configmaps/" + PROFILE


def status_rejection(status):
    if status.get("reason") not in ("Invalid", "Forbidden") or "apsides-reserved-profile" not in status["message"]:
        raise AssertionError("expected admission denial by named policy")


def wait_admission(server):
    # Informer caches are asynchronous. Probe forbidden mutations with dry-run only.
    end = time.monotonic() + 25
    while time.monotonic() < end:
        output = server.request(cm_url(CONTROL) + "?dryRun=All", "PATCH", {"data": {"spoof": "x"}},
                                content_type="application/merge-patch+json", expect=(200, 403, 422))
        if output.get("kind") == "Status":
            status_rejection(output)
            return
        time.sleep(.15)
    raise AssertionError("admission policy did not activate")


def enroll(server, registry, folder, target):
    snapshot = json.loads((folder / "snapshots" / (target + ".json")).read_bytes())["payload"]
    zone = registry["clusters"][target]
    mapping = registry["targets"][target]
    ns = mapping["namespace"]
    server.apply(HERE / "platform" / "profiles.yaml")
    _, source_uid = create(server, CONTROL, {
        "profile.json": json.dumps(snapshot["profile"]),
        "observations.json": json.dumps(snapshot["observation"])})
    ns_uid, projection_uid = create(server, ns, None)
    role_label(server, CONTROL, "source")
    role_label(server, ns, "projection")
    wait_admission(server)
    access = server.folder / "access.json"
    write(access, resources([ns]))
    server.apply(access)
    zone.update(endpoint=server.endpoint,
                caSha256="sha256:" + hashlib.sha256(server.ca.read_bytes()).hexdigest(),
                kubeSystemUid=server.request(NS + "kube-system")["metadata"]["uid"], sourceUid=source_uid)
    mapping.update(namespaceUid=ns_uid, projectionUid=projection_uid)
    for user in ("reader", "publisher", "verifier", "telemetry"):
        (server.folder / user).write_text(server.identities[identity(user)])


def cli(aps, server, folder, target, action, user, error=None, **override):
    platform = override.get("platform", folder / "platform.json")
    ca = override.get("ca", server.ca)
    token = override.get("token", server.folder / user)
    args = [aps, "fleet", action, "--platform", platform, "--cluster", override.get("cluster", target),
            "--ca", ca, "--token-file", token]
    if action in ("capture", "project"):
        args.extend(["--signing-key", override.get("signing_key", folder / (target + ".der"))])
    if action != "capture":
        args.extend(["--target", target])
    result = subprocess.run(args, capture_output=True, text=True, timeout=30)
    if any(t in result.stderr + result.stdout for t in server.identities.values()):
        raise AssertionError("leaked token")
    if error is not None:
        if result.returncode == 0 or error.lower() not in result.stderr.lower():
            raise AssertionError(f"expected {error}, got {result.returncode} {result.stderr[:200]}")
        return None
    if result.returncode:
        raise AssertionError(result.stderr[:300])
    return json.loads(result.stdout)


def checks(aps, server, peer, folder, registry, target):
    ns = registry["targets"][target]["namespace"]
    reader, publisher, telemetry, verifier = USERS
    source = cm_url(CONTROL)
    projection = cm_url(ns)
    # The baseline role grants no fleet-wide discovery path.
    for path in [NS.rstrip("/"), "/api/v1/nodes", NS + CONTROL + "/configmaps",
                 NS + CONTROL + "/secrets", projection]:
        server.request(path, user=reader, expect=(403,))
    # Even lab-admin has enough RBAC to write, but admission forbids it.
    for path in (source, projection):
        status_rejection(server.request(path, "PATCH", {"data": {"spoof": "x"}}, expect=(403, 422),
                                       content_type="application/merge-patch+json"))
        status_rejection(server.request(path, "DELETE", expect=(403, 422)))
    for user, path in [(publisher, source), (reader, source), (telemetry, projection),
                       (verifier, projection)]:
        server.request(path, "PUT", server.request(path), user=user, expect=(403,))
    for principal, url in [(publisher, projection), (telemetry, source)]:
        for field in ("labels", "annotations"):
            altered = server.request(url)
            if url == projection:
                altered["data"] = {"projection.json": "{}"}
            altered["metadata"][field] = {"example.org/unsafe": "true"}
            status_rejection(server.request(url, "PUT", altered, user=principal, expect=(403, 422)))
    cm = server.request(source)
    spoof = copy.deepcopy(cm)
    spoof["data"]["profile.json"] = "{}"
    status_rejection(server.request(source, "PUT", spoof, user=telemetry, expect=(403, 422)))
    # A different staging server's CA, token and namespace are all rejected.
    cli(aps, server, folder, target, "capture", "reader", "CA differs", ca=peer.ca)
    cli(aps, server, folder, target, "capture", "reader", "identity", token=peer.folder / "reader")
    wrong = copy.deepcopy(registry)
    wrong["clusters"][target]["kubeSystemUid"] = "wrong"
    write(folder / "substituted.json", wrong)
    cli(aps, server, folder, target, "capture", "reader", "identity", platform=folder / "substituted.json")
    cli(aps, server, folder, target, "verify", "verifier", "uninitialized")
    for grant in ((CONTROL, "get", "secrets", "apsides-probe"),
                  (CONTROL, "create", "rolebindings"),
                  (CONTROL, "create", "serviceaccounts/token", "profile-publisher"),
                  ("kube-system", "create", "pods")):
        with overgrant(server, reader, *grant):
            cli(aps, server, folder, target, "capture", "reader", "unexpected additive fleet permission")
    capture = cli(aps, server, folder, target, "capture", "reader")
    write(folder / "snapshots" / (target + ".json"), capture)
    first = cli(aps, server, folder, target, "project", "publisher")
    if first != cli(aps, server, folder, target, "verify", "verifier"):
        raise AssertionError("projection read-back differs")
    original = server.request(projection)
    stale = copy.deepcopy(original)
    obs = json.loads(cm["data"]["observations.json"])
    obs["nodesReadySchedulable"] = 3
    cm["data"]["observations.json"] = json.dumps(obs)
    server.request(source, "PUT", cm, user=telemetry)
    cli(aps, server, folder, target, "verify", "verifier", "lags")
    after = cli(aps, server, folder, target, "project", "publisher")
    if after["nodesReadySchedulable"] != 3 or first["profileDigest"] != after["profileDigest"]:
        raise AssertionError("telemetry refresh changed stable config or lost observation")
    server.request(projection, "PUT", stale, user=publisher, expect=(409,))
    projected = server.request(projection)
    projected["data"]["projection.json"] = original["data"]["projection.json"]
    server.request(projection, "PUT", projected, user=publisher)
    cli(aps, server, folder, target, "verify", "verifier", "lags")
    projected = server.request(projection)
    envelope = json.loads(projected["data"]["projection.json"])
    envelope["payload"]["expiresAt"] += 60
    projected["data"]["projection.json"] = json.dumps(envelope)
    server.request(projection, "PUT", projected, user=publisher)
    cli(aps, server, folder, target, "verify", "verifier", "signature")
    cli(aps, server, folder, target, "project", "publisher")
    wrong = copy.deepcopy(registry)
    wrong["targets"][target]["projectionUid"] = "replacement"
    write(folder / "substituted.json", wrong)
    cli(aps, server, folder, target, "verify", "verifier", "projection identity",
        platform=folder / "substituted.json")
    write(folder / "snapshots" / (target + ".json"), cli(aps, server, folder, target, "capture", "reader"))
    return {"cluster": target, "version": server.request("/version")["gitVersion"],
            "profileDigest": after["profileDigest"], "observation": 3,
            "overgrantsRejected": 4, "wrongCredential": "rejected", "spoof": "rejected", "staleVersion": "conflict",
            "projectionLag": "held", "replacement": "rejected"}


def exercise(aps):
    with tempfile.TemporaryDirectory() as scratch, control_plane(USERS) as eu, control_plane(USERS) as us:
        folder = Path(scratch)
        registry = platform_fixtures(folder, folder)
        for target, server in [("stg-eu", eu), ("stg-us", us)]:
            enroll(server, registry, folder, target)
        write(folder / "platform.json", registry)
        observations = [checks(aps, eu, us, folder, registry, "stg-eu"),
                        checks(aps, us, eu, folder, registry, "stg-us")]
        plan = run(aps, "resolve", "--platform", folder / "platform.json", "--catalog", CATALOG,
                   "--snapshots", folder / "snapshots")
        write(folder / "plan.json", plan)
        for item in observations:
            target = item["cluster"]
            review = run(aps, "compile", "--plan", folder / "plan.json", "--target", target,
                         "--source", HERE / "program.tsx", "--output", folder / ("compile-" + target))
            item.update(hostname=review["route"]["hostname"], irDigest=review["irDigest"])
        print(json.dumps({"scope": "local API servers only, other targets are synthetic",
                          "staging": observations}, indent=2))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--aps", type=Path, default=ROOT / "target/debug/aps")
    exercise(parser.parse_args().aps.resolve())
