"""Negative controls for the local observer and evidence gates."""
import json
from pathlib import Path
import unittest

from measure import metrics, p95, qualify
from observer import check


POLICY = json.loads(Path(__file__).with_name("budget.json").read_bytes())


def example():
    trace = [{"domain": "shop", "sample": i, "decision": kind, "effect": "verified",
              "queueMs": 1, "lagMs": 2}
             for i, kind in [(1, "watch"), (2, "watch"), (3, "watch"),
                             (4, "relist"), (5, "watch"), (5, "replay")]]
    return {**dict.fromkeys(POLICY["limits"], 0), "domains": 1, "kubernetes": "v1.34.3",
            "builds": 1, "lists": 5, "streams": 5, "peakWatches": 1, "verified": 4,
            "lagRefusals": 5, "outageAttempts": 3, "peerGate": "held", "recovered": 1,
            "maxApiRequestsPerDomain": 140, "trace": trace}


class CapacityTests(unittest.TestCase):
    def test_all_limits_independently_fail_closed(self):
        self.assertFalse(qualify(POLICY, example()))
        for key, limit in POLICY["limits"].items():
            for invalid in (-1, limit + 1, True, float("nan")):
                with self.subTest(key=key, value=invalid):
                    self.assertIn(key, qualify(POLICY, {**example(), key: invalid}))

    def test_incomplete_evidence(self):
        for key in ("builds", "lists", "streams", "peakWatches", "lagRefusals", "outageAttempts",
                    "verified", "recovered", "peerGate", "kubernetes"):
            with self.subTest(key=key):
                self.assertIn(key, qualify(POLICY, {**example(), key: 0}))
        row = example()
        row["trace"][3] = row["trace"][0]
        self.assertIn("trace", qualify(POLICY, row))

    def test_metrics_include_namespaces_and_configmaps_only(self):
        class Api:
            @staticmethod
            def request(path):
                return """
process_cpu_seconds_total 2.2
process_resident_memory_bytes 10485760
apiserver_request_total{code="200",group="",resource="configmaps",verb="LIST"} 11
apiserver_request_total{code="403",group="",resource="namespaces",verb="PUT"} 1
apiserver_request_total{code="200",group="",resource="secrets",verb="GET"} 200
apiserver_longrunning_requests{group="",resource="configmaps",verb="WATCH"} 2
"""
        snapshot = metrics(Api())
        self.assertEqual(snapshot, {"cpu": 2.2, "rss": 10, "requests": 12, "writes": 1,
                                    "lists": 11, "errors": 1, "streams": 0, "watches": 2})

    def test_observer_rejects_replacements(self):
        meta = {"namespace": "lab", "name": "projection", "uid": "a", "resourceVersion": "opaque"}
        self.assertEqual(check({"metadata": meta}, "projection", "lab", "a"), "opaque")
        for bad in ({"uid": "b"}, {"namespace": "other"}, {"deletionTimestamp": "today"}):
            with self.assertRaises(RuntimeError):
                check({"metadata": {**meta, **bad}}, "projection", "lab", "a")

    def test_nearest_rank(self):
        self.assertEqual(p95([20, *range(1, 20)]), 19)
        self.assertEqual(p95([3]), 3)


if __name__ == "__main__":
    unittest.main()
