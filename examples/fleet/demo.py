"""Exercise an isolated seven-target fleet. Uses NO cluster or deploy credentials."""
import argparse
import base64
from datetime import datetime, timezone
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[2]
EXAMPLE = Path(__file__).resolve().parent
CATALOG = EXAMPLE / "catalog.json"
# Independent platform and sample collector inputs, not application defaults.
CLUSTERS = {
    "qa-01": ("qa", "qa.example.com", "internal", 1, ["qa"]),
    "stg-eu": ("staging", "eu.staging.example.com", "nginx-internal", 2, ["stg-eu"]),
    "stg-us": ("staging", "us.staging.example.com", "gateway-us", 3, ["stg-us"]),
    "preprod-01": ("pre-production", "preprod.example.com", "internal", 3, ["preprod"]),
    "prod-01": ("production", "example.com", "gateway-prod", 6, ["prod"]),
    "preview-01": ("preview", "preview.example.com", "preview", 1, ["pr-142", "pr-143"]),
}


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode()


def digest(value):
    return "sha256:" + sha256(canonical(value)).hexdigest()


def write(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n")


def key_pair(key):
    subprocess.run(["openssl", "genpkey", "-algorithm", "ED25519", "-outform", "DER",
                    "-out", key], check=True)
    der = subprocess.check_output(["openssl", "pkey", "-inform", "DER", "-in", key,
                                   "-pubout", "-outform", "DER"])
    return base64.b64encode(der[-32:]).decode()


def sign(key, purpose, payload):
    with tempfile.NamedTemporaryFile() as msg:
        msg.write(canonical([purpose, payload]))
        msg.flush()
        signature = subprocess.check_output(["openssl", "pkeyutl", "-sign", "-inkey", key,
                                             "-keyform", "DER", "-rawin", "-in", msg.name])
    return {"signature": base64.b64encode(signature).decode(), "payload": payload}


def synthetic_observation(profile, at):
    """Sample the fixed five-node test topology at the requested instant."""
    return {"profileRevision": profile["profileRevision"], "nodesTotal": 5, "nodesReadySchedulable": 4,
            "observedAt": datetime.fromtimestamp(at, timezone.utc).isoformat()}


def platform_fixtures(output, secret_dir):
    snapshots = output / "snapshots"
    snapshots.mkdir()
    registry = {"schemaVersion": 1, "repository": "example/shop", "application": "shop",
                "clusters": {}, "targets": {}}
    now = int(time.time())
    for cluster, (stage, zone, route, replicas, ids) in CLUSTERS.items():
        profile = {"schemaVersion": 1, "profileRevision": 17, "clusterBinding": cluster,
                   "region": "us" if cluster == "stg-us" else "eu",
                   "routing": {"dnsZone": zone, "ingressClasses": [route],
                               "defaultClass": route, "tlsProfile": stage},
                   "scaling": {"mode": "fixed", "min": 1, "default": replicas, "max": 8}}
        observations = synthetic_observation(profile, now)
        source_uid = "profile-" + cluster
        system_uid = "system-" + cluster
        key = secret_dir / (cluster + ".der")
        registry["clusters"][cluster] = {
            "endpoint": f"https://api.{cluster}.example.com", "caSha256": digest(cluster),
            "kubeSystemUid": system_uid, "controlNamespace": "apsides-system",
            "sourceUid": source_uid, "profileRevision": 17, "profileDigest": digest(profile),
            "epoch": 1, "publisherKey": key_pair(key), "dnsSuffix": zone,
            "ingressClasses": [route], "tlsProfiles": [stage], "maxReplicas": 8,
        }
        snapshot = {"sourceUid": source_uid, "kubeSystemUid": system_uid,
                    "resourceVersion": "11", "capturedAt": now, "epoch": 1,
                    "profile": profile, "observation": observations}
        write(snapshots / (cluster + ".json"),
              sign(key, "apsides.dev/environment-snapshot/v1", snapshot))
        for target in ids:
            name = "shop-" + target
            binding = {"stage": stage, "clusterBinding": cluster, "policyRef": "platform/shop",
                       "namespaceUid": "ns-" + target, "projectionUid": "projected-" + target,
                       "domain": name, "namespace": name, "dnsLabel": "shop"}
            if stage == "preview":
                number = int(target.split("-")[1])
                name += "-" + digest(["example/shop", number, 1])[7:19]
                # Fixture images have synthetic digests. They are never pulled.
                binding.update({"domain": name, "namespace": name, "dnsLabel": name, "preview": {
                    "pullRequest": number, "lifecycle": 1, "head": sha256(name.encode()).hexdigest()[:40],
                    "image": "example.com/shop@" + digest(name), "expiresAt": now + 3600}})
            elif stage == "staging":
                binding["namespace"] = "shop-staging"
            registry["targets"][target] = binding
    write(output / "platform.json", registry)
    return registry


def run(aps, *args):
    return json.loads(subprocess.check_output([aps, "fleet", *args]))


def fixtures(output):
    output.mkdir(parents=True)
    with tempfile.TemporaryDirectory() as folder:
        platform_fixtures(output, Path(folder))


def demo(aps, output):
    fixtures(output)
    inputs = ["--catalog", CATALOG, "--platform", output / "platform.json",
              "--snapshots", output / "snapshots"]
    plan = run(aps, "resolve", *inputs)
    frozen = output / "plan.json"
    write(frozen, plan)
    if run(aps, "triage", *inputs, "--previous", frozen)["planChanged"]:
        raise ValueError("identical inputs produced different plans")
    results = {}
    for target, settings in plan["targets"].items():
        review = run(aps, "compile", "--plan", frozen, "--target", target,
                     "--source", EXAMPLE / "program.tsx", "--output", output / target)
        if review["inputDigest"] != settings["inputDigest"]:
            raise ValueError("source enrichment differs from plan")
        results[target] = {"hostname": review["route"]["hostname"],
                           "replicas": settings["input"]["replicas"],
                           "irDigest": review["irDigest"]}
    if len({r["hostname"] for r in results.values()}) != 7:
        raise ValueError("unexpected number of disjoint hosts")
    print(json.dumps(results, indent=2))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--aps", type=Path, default=ROOT / "target/debug/aps")
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--fixtures-only", action="store_true",
                        help="Create fresh signed synthetic snapshots for a separate catalog resolution.")
    args = parser.parse_args()
    if args.fixtures_only:
        fixtures(args.output)
    else:
        demo(args.aps, args.output)
