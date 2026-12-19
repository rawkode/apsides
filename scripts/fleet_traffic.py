"""Independent acceptance checks for the native and partner traffic fixtures."""
from hashlib import sha256
import json
import re


TRAFFIC_IMAGES = {
    "blue": "ghcr.io/stefanprodan/podinfo@sha256:fa2f27c1a8561097e5144bfc0853eba6054d743b68b03de4cad4675616ddefb0",
    "green": "docker.io/nginxinc/nginx-unprivileged@sha256:9b87ad3dd9f431c733f19dfb278c7eb3dba9dca381942c79818bb42f1a566a83",
}


def check_window(row, weight, stable, errors):
    def sample(actual, count, failures):
        if (not isinstance(actual, dict) or type(actual["requests"]) is not int
                or type(actual["errors"]) is not int or actual["requests"] != count
                or actual["errors"] != failures or type(actual["p95Micros"]) is not int
                or not 0 < actual["p95Micros"] <= 60_000_000
                or actual["p95BucketMs"] != 10 * ((actual["p95Micros"] + 9999) // 10000)):
            raise RuntimeError("inconsistent measured response evidence")

    if (type(row["weight"]) is not int or type(row["liveStableRequests"]) is not int
            or row["weight"] != weight or row["liveStableRequests"] != stable):
        raise RuntimeError("inconsistent live traffic counts")
    # At full weight compare the candidate with a separate 1,000-request
    # reference. The recovery window has no remaining candidate traffic.
    sample(row["stable"], stable or 1000, 0)
    if weight:
        sample(row["candidate"], 1000, errors)
    elif row["candidate"] is not None:
        raise RuntimeError("unexpected traffic after recovery")


def check_routing(report):
    blue, canary = report["blueGreen"], report["canary"]
    if (report["productionTouched"] is not False or report["routing"] != "client-side loopback"
            or report["images"] != TRAFFIC_IMAGES
            or blue["switches"] != ["blue", "green", "blue"] or len(blue["inFlightProbes"]) != 2
            or any(type(p[key]) is not int or not 1 <= p[key] <= 20_000
                   for p in blue["inFlightProbes"] for key in ("blue", "green"))
            or len(blue["mirrored"]) != 2 or canary["weights"] != [5, 25, 50, 100, 0]
            or canary["dwell"] != "simulated" or canary["routeDrift"] != "held"
            or canary["backendDrift"] != "held" or canary["abort"] != "regression"
            or [(m["decision"], m["reason"]) for m in canary["measurements"]]
            != [("advance", "stable-window")] * 3 + [
                ("complete", "verified-full-traffic"), ("abort", "regression")]):
        raise RuntimeError("incomplete routing evidence")
    for mirror, errors in zip(blue["mirrored"], (0, 20), strict=True):
        check_window(mirror, 50, 1000, errors)
    expected = [(5, 19_000, 0), (25, 3000, 0), (50, 1000, 0), (100, 0, 0), (100, 0, 20)]
    for row, counts in zip(canary["measurements"], expected, strict=True):
        check_window(row, *counts)
        if (row["decision"] != "abort"
                and row["candidate"]["p95BucketMs"] * 4 > row["stable"]["p95BucketMs"] * 5):
            raise RuntimeError("missing latency regression")
    check_window(canary["recovery"], 0, 1000, 0)


def probe_digest(probe):
    raw = json.dumps({k: v for k, v in probe.items() if k != "evidenceDigest"},
                     ensure_ascii=False, separators=(",", ":"), sort_keys=True).encode()
    return "sha256:" + sha256(raw).hexdigest()


def podinfo_config(target, host):
    identity = {"target": target, "image": TRAFFIC_IMAGES["blue"], "url": "https://" + host}
    raw = json.dumps(identity, separators=(",", ":")).encode()
    return identity, sha256(raw).hexdigest()


def check_probe(row, target, rotated, *, mixed=False, initial=False):
    eu = target == "stg-eu"
    host = ("shop.next." if eu and rotated else "shop.") + ("eu" if eu else "us") + ".staging.example.com"
    identity, expected = podinfo_config(target, host)
    replicas = row.get("replicaConfigSha256")
    if (not isinstance(replicas, dict) or len(replicas) != row["replicasVerified"]
            or any(not re.fullmatch("[a-f0-9]{12}", uid) for uid in replicas)
            or row["expectedConfigSha256"] != expected):
        raise RuntimeError("incomplete replica config evidence")
    if mixed:
        _, previous = podinfo_config("stg-us", "previous.us.staging.example.com")
        if ("reported" in row or row["failure"] != "staleConfig"
                or sorted(replicas.values()) != sorted([expected, expected, previous])):
            raise RuntimeError("missing stale replica")
    elif "failure" in row or row["reported"] != identity or set(replicas.values()) != {expected}:
        raise RuntimeError("incorrect replica config")
    digests = ("irDigest", "candidateDigest", "inputDigest", "reviewDigest")
    numeric = ("reviewRevision", "observationSequence", "observedAt", "expiresAt",
               "tlsValidUntil", "deploymentGeneration", "replicasVerified")
    if (row.get("evidenceDigest") != probe_digest(row)
            or any(type(row[key]) is not int or row[key] <= 0 for key in numeric)
            or any(not re.fullmatch("sha256:[a-f0-9]{64}", row[key]) for key in digests)
            or any(not re.fullmatch("[a-f0-9]{8}(-[a-f0-9]{4}){3}-[a-f0-9]{12}", row[k])
                   for k in ("deploymentUid", "serviceUid"))
            or row["hostname"] != host or row["version"] != "6.17.0"
            or row["ingressClass"] != ("nginx-internal" if eu else "gateway-us")
            or not re.fullmatch("[a-f0-9]{64}", row["certificateSha256"])
            or row["expiresAt"] != row["observedAt"] + 120 or row["tlsValidUntil"] <= row["expiresAt"]
            or row["deploymentGeneration"] != (1 if initial or (eu and not rotated) else 2)
            or row["replicasVerified"] != (2 if eu else 3)
            or row["reviewRevision"] != (3 if rotated else 1)):
        raise RuntimeError("invalid application, identity or TLS evidence")


def check_sites(observations, rotated, *, initial=False):
    if set(observations) != {"stg-eu", "stg-us"}:
        raise RuntimeError("wrong staging sites")
    for name, row in observations.items():
        check_probe(row, name, rotated, initial=initial)
    eu, us = observations["stg-eu"], observations["stg-us"]
    if max(r["observedAt"] for r in observations.values()) >= min(r["expiresAt"] for r in observations.values()):
        raise RuntimeError("staging observations have no common validity window")
    if len({r[k] for r in observations.values() for k in ("serviceUid", "deploymentUid")}) != 4:
        raise RuntimeError("ambiguous object identities")
    if (eu["replicaConfigSha256"].keys() & us["replicaConfigSha256"].keys()
            or eu["reviewDigest"] != us["reviewDigest"] or eu["candidateDigest"] != us["candidateDigest"]
            or any(eu[k] == us[k] for k in ("serviceUid", "deploymentUid", "certificateSha256",
                                            "inputDigest", "irDigest"))):
        raise RuntimeError("staging sites were not independently verified under one review")


def check_probes(old, new):
    for observations, rotated in ((old, False), (new, True)):
        check_sites(observations, rotated)
    if max(r["observedAt"] for r in old.values()) >= min(r["observedAt"] for r in new.values()):
        raise RuntimeError("staging reviews out of order")
    for site in old:
        if (new[site]["reviewDigest"] == old[site]["reviewDigest"]
                or new[site]["observationSequence"] <= old[site]["observationSequence"]
                or new[site]["observedAt"] <= old[site]["observedAt"]):
            raise RuntimeError("replayed staging observation")
    dynamic = {"reviewRevision", "reviewDigest", "observedAt", "expiresAt", "observationSequence",
               "evidenceDigest"}
    unchanged = [{k: v for k, v in view["stg-us"].items() if k not in dynamic} for view in (old, new)]
    if unchanged[0] != unchanged[1]:
        raise RuntimeError("US identity changed during EU rotation")


def check_replacement(trial, staging):
    before, stale, after = (trial[name] for name in ("before", "stale", "after"))
    us, eu = staging["stg-us"], staging["stg-eu"]
    stable = ("candidateDigest", "reviewDigest", "inputDigest", "irDigest", "deploymentUid", "serviceUid",
              "certificateSha256", "tlsValidUntil")
    for row in (before, stale, after):
        check_probe(row, "stg-us", False, mixed=row is stale)
        if (row["replicaConfigSha256"].keys() & eu["replicaConfigSha256"].keys()
                or any(row[k] != us[k] for k in stable)):
            raise RuntimeError("replacement changed the reviewed workload")
    current = stale["expectedConfigSha256"]
    retained = {k for k, v in stale["replicaConfigSha256"].items() if v == current}
    pools = [set(r["replicaConfigSha256"]) for r in (before, stale, after)]
    if (trial["whileStale"] != "refused" or trial["afterReplacement"] != "eligible"
            or any(a & b != retained for a, b in ((pools[0], pools[1]), (pools[1], pools[2]), (pools[0], pools[2])))
            or not eu["observedAt"] <= before["observedAt"] <= stale["observedAt"] <= after["observedAt"]
            or not after["observedAt"] <= us["observedAt"] < eu["expiresAt"]
            or stale["observedAt"] >= before["expiresAt"]
            or stale["observationSequence"] != before["observationSequence"] + 1
            or after["observationSequence"] != stale["observationSequence"] + 1
            or us["observationSequence"] != after["observationSequence"] + 2):
        raise RuntimeError("missing refusal or recovery with two retained replicas")


def check_traffic(summary):
    if (summary["mode"] != "local-containers-and-isolated-apis" or summary["approval"] != "test keys"
            or summary["qa"] != "simulated" or summary["registry"] != "simulated"
            or summary["audit"]["replayed"] is not True or summary["audit"]["anchored"] is not True
            or summary["productionTouched"] is not False or summary["editedIR"] != "rejected"
            or any(summary[key] != "unchanged" for key in ("sameInput", "equivalentEdit", "restart"))
            or summary["sharedCertificate"] != "refused"
            or summary["partialPromotion"] != "held" or summary["outage"] != "held"
            or summary["completePromotion"] != "eligible"
            or {k: v["replicasVerified"] for k, v in summary["staging"].items()} != {"stg-eu": 2, "stg-us": 3}):
        raise RuntimeError("incomplete traffic evidence")
    rotation = summary["retarget"]
    old = summary["staging"]
    new = rotation["newEvidence"]
    check_probes(old, new)
    check_replacement(summary["mixedReplicas"], old)
    before, after = old["stg-eu"], new["stg-eu"]
    if (rotation["changed"] != ["stg-eu"] or rotation["retained"] != ["qa", "stg-us"]
            or rotation["candidate"] != "unchanged" or rotation["euHost"] != "shop.next.eu.staging.example.com"
            or rotation["euGeneration"] != 2 or rotation["usGeneration"] != 2
            or rotation["usObjects"] != "unchanged" or rotation["preprodBeforeReadback"] != "held"
            or rotation["preprod"] != "eligible"
            or rotation["oldListener"] != "refused"
            or before["deploymentGeneration"] != 1 or after["deploymentGeneration"] != 2
            or after["hostname"] != rotation["euHost"] or after["replicasVerified"] != 2
            or any(before[k] != after[k] for k in ("serviceUid", "deploymentUid", "candidateDigest"))
            or any(before[k] == after[k] for k in ("inputDigest", "irDigest", "hostname", "certificateSha256"))):
        raise RuntimeError("incomplete staging revalidation")
