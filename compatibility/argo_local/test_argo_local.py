"""Offline negative controls. No cluster, network access or credentials required."""
from copy import deepcopy
from hashlib import sha256
from pathlib import Path
from types import SimpleNamespace
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from argo_local.evidence import Drill, PATH, timestamp, tracked, verified
from lab import Hold, digest, guestbook_values
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
from fleet_drills import ARGO_COMMITS, check_argo
from argo_local.fixture import APP, DEPLOY, NS
from argo_local.advisor import AUTOSCALERS, Capacity
from objects import Hold as CapacityHold
from argo_local.images import checked
from argo_local.sandbox import verify_private


class EvidenceTests(unittest.TestCase):
    def setUp(self):
        sha = "1" * 40
        self.spec = {"source": {"targetRevision": sha, "path": NS}, "destination": {"namespace": NS}}
        self.app = {"spec": deepcopy(self.spec), "status": {
            "sourceType": "Helm", "health": {"status": "Healthy"},
            "sync": {"revision": sha, "status": "Synced", "comparedTo": deepcopy(self.spec)},
            "operationState": {"phase": "Succeeded", "operation": {"initiatedBy": {"automated": True}},
                               "syncResult": {"revision": sha}, "startedAt": "2025-01-01T00:00:01Z",
                               "finishedAt": "2025-01-01T00:00:02Z"},
            "resources": [{"name": NS, "namespace": NS, "kind": kind, "status": "Synced",
                           "group": "apps" if kind == "Deployment" else ""}
                          for kind in ("Deployment", "Service")]}}
        self.assertTrue(verified(self.app, self.spec, False, "2025-01-01T00:00:00Z"))

    def test_earlier_operation_is_insufficient_for_healing(self):
        self.assertFalse(verified(self.app, self.spec, False, "2025-01-01T00:00:01Z"))
        self.app["status"]["operationState"]["syncResult"]["revision"] = "2" * 40
        self.assertFalse(verified(self.app, self.spec, False, "2025-01-01T00:00:00Z"))

    def test_strictly_new_automatic_sync_after_injection(self):
        previous = "2025-01-01T00:00:00Z"
        for start, end in (("2024-12-31T00:00:01Z", "2025-01-01T00:00:02Z"),
                           ("2025-01-01T00:00:02Z", "2025-01-01T00:00:01Z"),
                           ("bogus", "2025-01-01T00:00:01Z"),
                           ("2025-01-01T00:00:01Z", "2099-01-01T00:00:01Z")):
            candidate = deepcopy(self.app)
            candidate["status"]["operationState"].update(startedAt=start, finishedAt=end)
            self.assertFalse(verified(candidate, self.spec, False, previous))
        self.assertFalse(verified(self.app, self.spec, False, previous, timestamp("2025-01-01T00:00:02Z")))
        self.app["status"]["resources"][0]["group"] = "foreign.example"
        self.assertFalse(verified(self.app, self.spec, False, previous))

    def test_capacity_is_guarded_after_every_application_read(self):
        for attempt in (1, 2):
            for cause in ("expired", "autoscaler", "replaced", "output"):
                reads, patches = [], []
                before = {"metadata": {"uid": "workload", "resourceVersion": "2"}}

                def invalid(reason):
                    return cause == reason and len(reads) == attempt

                def request(path, method="GET", *args, **kwargs):
                    if path == PATH and method == "GET":
                        reads.append(method)
                        return {"metadata": {"uid": "app", "resourceVersion": str(len(reads))},
                                "spec": self.spec}
                    if path == PATH and method == "PATCH":
                        patches.append(method)
                        return {"code": 409}
                    if path == DEPLOY:
                        return ({"metadata": {"uid": "other", "resourceVersion": "2"}}
                                if invalid("replaced") else before)
                    self.assertEqual(path, AUTOSCALERS)
                    hpa = {"spec": {"scaleTargetRef": {"name": NS}}}
                    return {"metadata": {}, "items": [hpa] if invalid("autoscaler") else []}

                def validate(record, *, subject):
                    if invalid("output"):
                        raise CapacityHold("output moved")

                drill = Drill.__new__(Drill)
                drill.api, drill.uid, drill.spec = SimpleNamespace(request=request), "app", self.spec
                advisor = Capacity.__new__(Capacity)
                advisor.lab = SimpleNamespace(api=drill.api, validate=validate, now=99)
                advisor.before = before
                advisor.record = SimpleNamespace(result={"expiresAt": "100"})
                with (self.subTest(attempt=attempt, cause=cause), self.assertRaises(CapacityHold),
                      patch("argo_local.advisor.time.time", lambda: 100 if invalid("expired") else 99)):
                    drill.target("a" * 40, guard=advisor.guard)
                self.assertEqual(len(reads), attempt)
                self.assertEqual(len(patches), attempt - 1)

    def test_timeout_after_observation_does_not_count(self):
        drill = Drill.__new__(Drill)
        drill.check = lambda: None
        drill.read = lambda: self.app
        with patch("argo_local.evidence.time.monotonic", side_effect=[0, 74, 76]):
            with self.assertRaisesRegex(Hold, "late"):
                drill.wait(lambda _: True, "late")

    def test_manual_or_in_progress_cannot_prove_auto_sync(self):
        manual = deepcopy(self.app)
        manual["status"]["operationState"]["operation"]["initiatedBy"] = {"username": "fixture"}
        self.assertFalse(verified(manual, self.spec, False, "2025-01-01T00:00:00Z"))
        self.app["operation"] = {"sync": {}}
        self.assertFalse(verified(self.app, self.spec, False, "2025-01-01T00:00:00Z"))

    def test_capacity_report_rejects_replayed_values_and_readiness(self):
        values = guestbook_values(3)
        decision = {"scenario": "capacity", "reason": "scheduled-demand", "replicas": 3, "namespace": NS,
                    "subject": values["image"]["tag"].split("@")[1], "hpa": "held", "stale": "held",
                    "values": digest(values), "parent": ARGO_COMMITS[1], "commit": ARGO_COMMITS[2],
                    "remote": False}
        report = {"passed": True, "argo": "v3.3.8", "kubernetes": "v1.34.3", "commits": ARGO_COMMITS.copy(),
                  "missingValues": "ComparisonError", "markerPruned": True, "generations": [1, 2, 3, 4],
                  "replicas": [2, 3, 1, 3], "stableUIDs": True, "selfHealed": True, "readiness": "simulated",
                  "fixtures": 12, "invocations": 26, "decision": decision}
        check_argo(report)
        for change in ({"values": digest(guestbook_values(2))}, {"parent": ARGO_COMMITS[0]}, {"replicas": 2},
                       {"commit": "a" * 40}, {"remote": True}, {"stale": "allowed"}):
            with self.assertRaises(RuntimeError):
                check_argo({**report, "decision": {**decision, **change}})
        for change in ({"readiness": "ready"}, {"markerPruned": 1}, {"replicas": [2, 3, 3, 3]}):
            with self.assertRaises(RuntimeError):
                check_argo({**report, **change})

    def test_compared_source_is_bound_to_the_requested_chart(self):
        self.app["status"]["sync"]["comparedTo"]["source"]["path"] = "other"
        self.assertFalse(verified(self.app, self.spec, False, "2025-01-01T00:00:00Z"))

    def test_inventory_and_tracking_must_match(self):
        self.assertFalse(verified(self.app, self.spec, True, "2025-01-01T00:00:00Z"))
        self.app["status"]["resources"][0]["namespace"] = "another"
        self.assertFalse(verified(self.app, self.spec, False, "2025-01-01T00:00:00Z"))
        obj = {"kind": "Service", "apiVersion": "v1", "metadata": {"name": NS, "namespace": NS,
               "annotations": {"argocd.argoproj.io/tracking-id": f"{APP}:/Service:{NS}/{NS}"},
               "managedFields": [{"manager": "argocd-controller"}]}}
        self.assertTrue(tracked(obj))
        obj["metadata"]["managedFields"][0]["manager"] = "other"
        self.assertFalse(tracked(obj))


class IsolationTests(unittest.TestCase):
    def test_shared_network_and_extra_interface_are_each_refused(self):
        status = "NoNewPrivs: 1\n" + "".join(f"Cap{field}: 0\n" for field in ("Inh", "Prm", "Eff", "Bnd", "Amb"))
        with (patch("argo_local.sandbox.os.getuid", return_value=1000),
              patch("argo_local.sandbox.Path.read_text", return_value=status),
              patch("argo_local.sandbox.socket.if_nameindex") as interfaces):
            interfaces.return_value = [(1, "lo")]
            with self.assertRaisesRegex(RuntimeError, "isolation"):
                verify_private(Path("/proc/self/ns/net").stat().st_ino)
            interfaces.return_value.append((2, "eth0"))
            with self.assertRaisesRegex(RuntimeError, "isolation"):
                verify_private(0)

    def test_cache_tampering_stops_before_extraction(self):
        digest = sha256(b"example").hexdigest()
        with self.assertRaises(ValueError):
            checked(b"changed", digest, 7)


if __name__ == "__main__":
    unittest.main()
