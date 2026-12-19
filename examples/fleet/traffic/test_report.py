"""Missing or negative replay and recovery evidence must prevent a passing CI result."""
from copy import deepcopy
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
from fleet_check import check_routing, check_traffic


class ReportTest(unittest.TestCase):
    def test_routing_evidence(self):
        def window(weight, decision, errors):
            live = (100 - weight) * 1000 // weight
            return {"weight": weight, "decision": decision, "liveStableRequests": live,
                    "stable": {"requests": live or 1000, "errors": 0},
                    "candidate": {"requests": 1000, "errors": errors}}

        measured = [window(weight, "advance", 0) for weight in (5, 25, 50)]
        measured.extend([window(100, "complete", 0), window(100, "abort", 20)])
        report = {"productionTouched": False, "routing": "client-side loopback",
                  "blueGreen": {"switches": ["blue", "green", "blue"],
                                "inFlightProbes": [{"blue": 10, "green": 10}] * 2,
                                "mirrored": [window(50, "switch-green", 0), window(50, "rollback-blue", 20)]},
                  "canary": {"weights": [5, 25, 50, 100, 0], "dwell": "simulated",
                             "measurements": measured, "abort": "regression",
                             "recovery": {"liveStableRequests": 1000, "candidate": None,
                                          "stable": {"errors": 0}}}}
        check_routing(report)
        for path, value in ((["productionTouched"], True), (["canary", "dwell"], "actual"),
                            (["canary", "measurements", 0, "liveStableRequests"], 5),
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
        report = {
            "audit": {"anchored": True, "replayed": True}, "productionTouched": False,
            "partialPromotion": "held", "completePromotion": "eligible", "outage": "held",
            "editedIR": "rejected", "sameInput": "unchanged", "equivalentEdit": "unchanged",
            "restart": "unchanged", "staging": {"stg-eu": {"replicasVerified": 2},
                                                "stg-us": {"replicasVerified": 3}}}
        check_traffic(report)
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
