"""Missing or negative replay and recovery evidence must prevent a passing CI result."""
from copy import deepcopy
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
from fleet_traffic import TRAFFIC_IMAGES, check_routing, check_traffic, podinfo_config, probe_digest
from fleet_drills import STAGING_OVERLAYS, FLUX, OFFLINE, check_flux_staging


def site_receipt(target, rotated):
    eu = target == "stg-eu"
    host = ("shop.next." if eu and rotated else "shop.") + ("eu" if eu else "us") + ".staging.example.com"
    uid = "11111111-2222-4333-8444-55555555555"
    cohort = ("b" if rotated else "a") if eu else "c"
    at = 140 if rotated else 100
    row = {
        "hostname": host, "replicasVerified": 2 if eu else 3,
        "reported": {"target": target, "url": "https://" + host, "image": TRAFFIC_IMAGES["blue"]},
        "version": "6.17.0", "ingressClass": "nginx-internal" if eu else "gateway-us",
        "deploymentGeneration": 1 if eu and not rotated else 2,
        "deploymentUid": uid + ("1" if eu else "2"), "serviceUid": uid + ("3" if eu else "4"),
        "candidateDigest": "sha256:" + "d" * 64, "inputDigest": "sha256:" + cohort * 64,
        "irDigest": "sha256:" + cohort * 63 + "f", "certificateSha256": cohort * 64,
        "tlsValidUntil": 300, "observedAt": at, "expiresAt": at + 120,
        "observationSequence": 7 if rotated else 6, "reviewRevision": 3 if rotated else 1,
        "reviewDigest": "sha256:" + ("e" if rotated else "f") * 64,
    }
    row["expectedConfigSha256"] = podinfo_config(target, host)[1]
    row["replicaConfigSha256"] = {cohort * 11 + str(i): row["expectedConfigSha256"]
                                  for i in range(row["replicasVerified"])}
    row["evidenceDigest"] = probe_digest(row)
    return row


class ReportTest(unittest.TestCase):
    def test_routing_evidence(self):
        def sample(count, errors):
            return {"requests": count, "errors": errors, "p95Micros": 152, "p95BucketMs": 10}

        def window(weight, decision, errors):
            live = (100 - weight) * 1000 // weight
            return {"weight": weight, "decision": decision, "liveStableRequests": live,
                    "reason": {"advance": "stable-window", "complete": "verified-full-traffic",
                               "abort": "regression"}.get(decision),
                    "stable": sample(live or 1000, 0), "candidate": sample(1000, errors)}

        measured = [window(weight, "advance", 0) for weight in (5, 25, 50)]
        measured.extend([window(100, "complete", 0), window(100, "abort", 20)])
        report = {"productionTouched": False, "routing": "client-side loopback", "images": TRAFFIC_IMAGES,
                  "blueGreen": {"switches": ["blue", "green", "blue"],
                                "inFlightProbes": [{"blue": 10, "green": 10}] * 2,
                                "mirrored": [window(50, "switch-green", 0), window(50, "rollback-blue", 20)]},
                  "canary": {"weights": [5, 25, 50, 100, 0], "dwell": "simulated",
                             "measurements": measured, "abort": "regression",
                             "backendDrift": "held", "routeDrift": "held",
                             "recovery": {"weight": 0, "liveStableRequests": 1000, "candidate": None,
                                          "stable": sample(1000, 0)}}}
        check_routing(report)
        for path, value in ((["productionTouched"], True), (["canary", "dwell"], "actual"),
                            (["images", "blue"], "wrong"),
                            (["canary", "routeDrift"], "missing"),
                            (["canary", "backendDrift"], "missing"),
                            (["canary", "measurements", 0, "liveStableRequests"], 5),
                            (["canary", "measurements", 0, "stable", "requests"], 1000),
                            (["canary", "measurements", 3, "stable", "requests"], 0),
                            (["canary", "measurements", -1, "liveStableRequests"], 1),
                            (["canary", "recovery", "weight"], 100),
                            (["canary", "recovery", "stable", "requests"], 0),
                            (["canary", "recovery", "candidate"], {}),
                            (["canary", "recovery", "stable", "p95BucketMs"], 20),
                            (["blueGreen", "mirrored", 0, "candidate", "requests"], 0),
                            (["blueGreen", "mirrored", 1, "stable", "errors"], 3000),
                            (["canary", "measurements", -1, "candidate", "errors"], 0),
                            (["canary", "recovery", "candidate"], {"requests": 1}),
                            (["blueGreen", "inFlightProbes", 1, "green"], 0)):
            changed = deepcopy(report)
            item = changed
            for part in path[:-1]:
                item = item[part]
            item[path[-1]] = value
            with self.subTest(path=path), self.assertRaises(RuntimeError):
                check_routing(changed)

    def test_flux_receipts_require_matching_source_and_per_site_review(self):
        commit = "a" * 40
        sites = {}
        for name, (values, config, rendered) in STAGING_OVERLAYS.items():
            row = site_receipt(name, False)
            row.update(observationSequence=2, deploymentGeneration=1)
            route = row["serviceUid"][:-1] + ("5" if name == "stg-eu" else "6")
            row["overlay"] = {"upstream": FLUX, "commit": commit, "path": f"reviewed/{name}/release.yaml",
                              "values": values, "configDigest": config, "render": rendered,
                              "chartDigest": "sha256:" + OFFLINE["podinfo.tgz"][1]}
            row["flux"] = {"commit": commit, "replicas": row["replicasVerified"], "values": values,
                           "configDigest": config, "version": 1, "marker": False, "generation": 1,
                           "uids": [row["deploymentUid"], row["serviceUid"], route],
                           "chart": "6.17.0+" + commit[:12], "sourceArtifact": "sha256:" + "e" * 64,
                           "chartArtifact": "sha256:" + "c" * 64}
            row["evidenceDigest"] = probe_digest(row)
            sites[name] = row
        report = {"mode": "flux-staging-loopback", "commit": commit, "staging": sites,
                  "audit": {"head": {"fleetId": "shop-test", "sequence": 12, "checksum": "sha256:" + "c" * 64},
                            "replayed": True, "anchored": True},
                  "productionTouched": False, "qa": "simulated", "registry": "simulated",
                  "approval": "test keys", "traffic": "local TLS containers", "orphan": "refused",
                  "partial": "refused", "peerReceipt": "retained", "preprod": "eligible"}
        check_flux_staging(report)
        for part, field, replacement in (
                ("flux", "commit", "9" * 40), ("flux", "marker", 0), ("flux", "replicas", 2),
                ("flux", "uids", sites["stg-eu"]["flux"]["uids"]), ("flux", "generation", True),
                ("flux", "chart", "6.17.0+" + "2" * 12), ("flux", "sourceArtifact", "sha256:" + "3" * 64),
                ("flux", "configDigest", "sha256:" + "0" * 64), ("overlay", "path", "reviewed/stg-eu/release.yaml"),
                ("overlay", "values", "sha256:" + "0" * 64), ("overlay", "upstream", "b" * 40),
                ("overlay", "render", "sha256:" + "0" * 64)):
            changed = deepcopy(report)
            row = changed["staging"]["stg-us"]
            row[part][field] = replacement
            row["evidenceDigest"] = probe_digest(row)
            with self.subTest(field=field), self.assertRaises(RuntimeError):
                check_flux_staging(changed)
        for key in ("partial", "orphan", "preprod", "productionTouched", "traffic", "peerReceipt"):
            with self.subTest(key=key), self.assertRaises(RuntimeError):
                check_flux_staging({**report, key: "other"})

    def test_require_each_check(self):
        sites = ("stg-eu", "stg-us")
        before = {k: site_receipt(k, False) for k in sites}
        after = {k: site_receipt(k, True) for k in sites}
        trial = {"whileStale": "refused", "afterReplacement": "eligible"}
        for index, field in enumerate(("before", "stale", "after"), 2):
            row = deepcopy(before["stg-us"])
            row["observationSequence"] = index
            last = row["replicaConfigSha256"].pop("c" * 11 + "2")
            if field == "stale":
                row["failure"] = "staleConfig"
                del row["reported"]
                last = podinfo_config("stg-us", "previous.us.staging.example.com")[1]
            row["replicaConfigSha256"]["d" * 11 + str(index)] = last
            row["evidenceDigest"] = probe_digest(row)
            trial[field] = row
        report = {
            "mixedReplicas": trial,
            "audit": {"anchored": True, "replayed": True}, "productionTouched": False,
            "mode": "local-containers-and-isolated-apis", "approval": "test keys",
            "qa": "simulated", "registry": "simulated",
            "sharedCertificate": "refused", "partialPromotion": "held", "completePromotion": "eligible", "outage": "held",
            "editedIR": "rejected", "sameInput": "unchanged", "equivalentEdit": "unchanged",
            "restart": "unchanged", "staging": before,
            "retarget": {"changed": ["stg-eu"], "retained": ["qa", "stg-us"], "candidate": "unchanged",
                         "euHost": after["stg-eu"]["hostname"], "euGeneration": 2, "usGeneration": 2,
                         "usObjects": "unchanged", "oldListener": "refused",
                         "preprodBeforeReadback": "held", "preprod": "eligible", "newEvidence": after}}
        check_traffic(report)
        for phase in ("before", "stale", "after"):
            for substitution in ("us-peer", "peer-certificate", "expiry"):
                changed = deepcopy(report)
                row = changed["mixedReplicas"][phase]
                if substitution == "us-peer":
                    members = row["replicaConfigSha256"]
                    members[next(iter(before["stg-eu"]["replicaConfigSha256"]))] = members.pop(
                        next(k for k in members if k.startswith("d")))
                elif substitution == "peer-certificate":
                    row["certificateSha256"] = before["stg-eu"]["certificateSha256"]
                else:
                    row["tlsValidUntil"] += 1
                row["evidenceDigest"] = probe_digest(row)
                with self.subTest(phase=phase, change=substitution), self.assertRaises(RuntimeError):
                    check_traffic(changed)
        for field, key, value in (("stale", "failure", "probe"), ("stale", "observationSequence", 2),
                                  ("after", "replicaConfigSha256", trial["before"]["replicaConfigSha256"]),
                                  ("after", "serviceUid", before["stg-eu"]["serviceUid"]),
                                  ("stale", "replicaConfigSha256", trial["after"]["replicaConfigSha256"]),
                                  ("before", "expectedConfigSha256", "0" * 64)):
            changed = deepcopy(report)
            row = changed["mixedReplicas"][field]
            row[key] = value
            row["evidenceDigest"] = probe_digest(row)
            with self.subTest(phase=field, key=key), self.assertRaises(RuntimeError):
                check_traffic(changed)
        for site in sites:
            for key in after[site]:
                changed = deepcopy(report)
                del changed["retarget"]["newEvidence"][site][key]
                with self.subTest(site=site, key=key), self.assertRaises((KeyError, RuntimeError)):
                    check_traffic(changed)
            for key, value in (
                    ("reported", before["stg-eu"]["reported"]),
                    ("reported", {**after[site]["reported"], "image": "other"}),
                    ("certificateSha256", "invalid"), ("tlsValidUntil", 260),
                    ("expectedConfigSha256", "f" * 64), ("replicaConfigSha256", {}),
                    ("replicaConfigSha256", trial["stale"]["replicaConfigSha256"]),
                    ("deploymentUid", "invalid"), ("irDigest", "sha256:abc"),
                    ("reviewDigest", before[site]["reviewDigest"]), ("observationSequence", 1),
                    ("observedAt", 100), ("expiresAt", 259), ("reviewRevision", 1)):
                changed = deepcopy(report)
                row = changed["retarget"]["newEvidence"][site]
                row[key] = value
                row["evidenceDigest"] = probe_digest(row)
                with self.subTest(site=site, field=key), self.assertRaises(RuntimeError):
                    check_traffic(changed)
        for delta in (0, 1):
            changed = deepcopy(report)
            row = changed["retarget"]["newEvidence"]["stg-eu"]
            row["observedAt"] = after["stg-us"]["expiresAt"] + delta
            row["expiresAt"] = row["observedAt"] + 120
            row["tlsValidUntil"] = row["expiresAt"] + 60
            row["evidenceDigest"] = probe_digest(row)
            with self.subTest(delay=delta), self.assertRaisesRegex(RuntimeError, "common validity"):
                check_traffic(changed)
        for key in ("qa", "registry", "approval", "mode", "sharedCertificate"):
            with self.subTest(scope=key), self.assertRaises(RuntimeError):
                check_traffic({**report, key: "real"})
        copied = deepcopy(report)
        copied["retarget"]["newEvidence"]["stg-us"] = before["stg-us"]
        with self.assertRaises(RuntimeError):
            check_traffic(copied)
        counts = deepcopy(report)
        for rows in (counts["staging"], counts["retarget"]["newEvidence"]):
            rows["stg-us"] = {"replicasVerified": 3, "deploymentGeneration": 2}
        with self.assertRaises(RuntimeError):
            check_traffic(counts)
        with self.assertRaises(RuntimeError):
            check_traffic({**report, "retarget": {**report["retarget"], "oldListener": "open"}})
        for key in report:
            with self.subTest(key=key):
                partial = deepcopy(report)
                del partial[key]
                with self.assertRaises((KeyError, RuntimeError)):
                    check_traffic(partial)
        for key in ("anchored", "replayed"):
            with self.subTest(key=key):
                changed = deepcopy(report)
                changed["audit"][key] = False
                with self.assertRaises(RuntimeError):
                    check_traffic(changed)
        for key in ("sameInput", "equivalentEdit", "restart"):
            with self.subTest(key=key), self.assertRaises(RuntimeError):
                check_traffic({**report, key: "changed"})
