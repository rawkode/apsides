"""Missing or negative replay and recovery evidence must prevent a passing CI result."""
from copy import deepcopy
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
from fleet_check import TRAFFIC_IMAGES, check_routing, check_traffic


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

    def test_require_each_check(self):
        eu = {"hostname": "shop.eu.staging.example.com", "replicasVerified": 2, "deploymentGeneration": 1,
              "deploymentUid": "eu", "serviceUid": "svc-eu", "candidateDigest": "c", "inputDigest": "i1",
              "irDigest": "ir1", "certificateSha256": "c1"}
        us = {"replicasVerified": 3, "deploymentGeneration": 2}
        host = "shop.next.eu.staging.example.com"
        rotated = {**eu, "hostname": host, "deploymentGeneration": 2, "inputDigest": "i2",
                   "irDigest": "ir2", "certificateSha256": "c2"}
        report = {
            "audit": {"anchored": True, "replayed": True}, "productionTouched": False,
            "partialPromotion": "held", "completePromotion": "eligible", "outage": "held",
            "editedIR": "rejected", "sameInput": "unchanged", "equivalentEdit": "unchanged",
            "restart": "unchanged", "staging": {"stg-eu": eu, "stg-us": us},
            "retarget": {"changed": ["stg-eu"], "retained": ["qa", "stg-us"], "candidate": "unchanged",
                         "euHost": host, "euGeneration": 2, "usGeneration": 2, "usObjects": "unchanged",
                         "preprodBeforeReadback": "held", "preprod": "eligible",
                         "newEvidence": {"stg-eu": rotated, "stg-us": dict(us)}}}
        check_traffic(report)
        for key in rotated:
            changed = deepcopy(report)
            changed["retarget"]["newEvidence"]["stg-eu"][key] = eu[key] if rotated[key] != eu[key] else "wrong"
            with self.subTest(key=key), self.assertRaises(RuntimeError):
                check_traffic(changed)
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
