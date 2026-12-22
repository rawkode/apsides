"""Routing invariants and one end-to-end run against the disposable API."""
from copy import deepcopy
from pathlib import Path
import struct
import sys
from tempfile import TemporaryDirectory
import unittest

import run
import loopback as wire

sys.path.insert(0, str(run.ROOT / "scripts"))
from fleet_drills import check_edge


class Controls(unittest.TestCase):
    def test_dns_requires_single_exact_authoritative_answer(self):
        tx = 0x29B7
        query = struct.pack("!6H", tx, 0, 1, 0, 0, 0) + wire.QUESTION
        reply = wire.answer(query, wire.RECORD)
        self.assertEqual(wire.address(reply, tx), "127.0.0.1")
        self.assertIsNone(wire.answer(query.replace(b"shop", b"evil"), wire.RECORD))
        self.assertIsNone(wire.answer(query + b"\0", wire.RECORD))
        for label, wrong in {
            "no AA": reply[:2] + b"\x80\x00" + reply[4:],
            "NXDOMAIN": reply[:2] + b"\x84\x03" + reply[4:],
            "wrong id": b"\0\0" + reply[2:],
            "wrong host": reply.replace(b"shop", b"evil"),
            "wrong TTL": wire.answer(query, {**wire.RECORD, "ttl": "59"}),
            "wrong A": wire.answer(query, {**wire.RECORD, "address": "127.0.0.2"}),
            "extra record": reply + reply[-16:],
            "truncated": reply[:-1],
        }.items():
            with self.subTest(label), self.assertRaises(ValueError):
                wire.address(wrong, tx)

    def test_check_original_ingress_and_pinned_owner(self):
        owner = {"metadata": {"name": run.APPROVED, "uid": "known"},
                 "spec": {"controller": run.CONTROLLER}}
        plan = run.ingress("shop")
        legacy = deepcopy(plan)
        legacy["metadata"]["annotations"] = {"kubernetes.io/ingress.class": "other"}
        wrong = deepcopy(plan)
        wrong["spec"]["ingressClassName"] = "other"
        run.verify_ingress(plan, owner, "known")
        for obj, cls in [
            (run.ingress("shop", False), owner), (legacy, owner), (wrong, owner),
            (plan, {**owner, "metadata": {"uid": "replacement", "name": run.APPROVED}}),
            (plan, {**owner, "spec": {"controller": "other.apsides.test/owner"}}),
        ]:
            with self.subTest(obj=obj, cls=cls), self.assertRaises(ValueError):
                run.verify_ingress(obj, cls, "known")

    def test_only_complete_current_owner_acknowledgement_can_switch(self):
        conditions = [{"type": key, "status": "True", "observedGeneration": 2}
                      for key in ("Accepted", "ResolvedRefs")]
        parent = {"parentRef": run.PARENT, "controllerName": run.CONTROLLER, "conditions": conditions}
        route = {"metadata": {"generation": 2}, "spec": run.route_spec(run.GREEN),
                 "status": {"parents": [parent]}}
        self.assertEqual(run.accepted_backend(route, run.GREEN), run.GREEN)
        for key, change in [
            ("missing condition", conditions[:1]),
            ("duplicated condition", [conditions[0]] * 2),
            ("rejected", [{**conditions[0], "status": "False"}, conditions[1]]),
            ("unresolved", [conditions[0], {**conditions[1], "status": "Unknown"}]),
            ("stale", [conditions[0], {**conditions[1], "observedGeneration": 1}]),
        ]:
            with self.subTest(key), self.assertRaises(ValueError):
                run.accepted_backend({**route, "status": {"parents": [{**parent, "conditions": change}]}},
                                     run.GREEN)
        for parents in [[], [parent, parent], [{**parent, "controllerName": "other.apsides.test/owner"}],
                        [{**parent, "parentRef": {**run.PARENT, "name": "other"}}]]:
            with self.subTest(parents=parents), self.assertRaises(ValueError):
                run.accepted_backend({**route, "status": {"parents": parents}}, run.GREEN)
        altered = run.route_spec(run.GREEN)
        altered["rules"][0]["backendRefs"][0]["namespace"] = "foreign"
        for spec in [run.route_spec(run.BLUE), altered,
                     {**route["spec"], "rules": route["spec"]["rules"] * 2}]:
            with self.subTest(spec=spec), self.assertRaises(ValueError):
                run.accepted_backend({**route, "spec": spec}, run.GREEN)


class Loopback(unittest.TestCase):
    def test_wrong_leaf_and_unexpected_backend(self):
        with TemporaryDirectory(prefix="routing-test-") as folder:
            edge = wire.Edge(Path(folder))
            with edge.listen(wire.RECORD):
                edge.select(run.BLUE)
                pin = edge.fingerprint
                edge.fingerprint = "wrong"
                with self.assertRaisesRegex(ValueError, "certificate identity"):
                    edge.probe(run.BLUE)
                self.assertEqual(edge.hits, [])
                edge.fingerprint = pin
                with self.assertRaisesRegex(ValueError, "unexpected routed application"):
                    edge.probe(run.GREEN)
                self.assertEqual(edge.hits, [run.BLUE])

    def test_disposable_kubernetes(self):
        report = run.run()
        check_edge(report)
        with self.assertRaises(RuntimeError):
            check_edge({**report, "gatewaySchemaSourceSha256": "0" * 64})
        mislabeled = deepcopy(report)
        mislabeled["A6"][-1]["step"] = "candidate-rejected"
        with self.assertRaises(RuntimeError):
            check_edge(mislabeled)
        self.assertEqual(report["result"], "passed")
        self.assertEqual(report["D3"], [{"defaults": i, "implicit": value, "explicit": "lab-approved"}
                                        for i, value in enumerate((None, "default-a", "default-z"))])
        self.assertEqual(report["denials"], {"class": 403, "rbac": 4, "wrongHost": 421,
                                            "wrongSan": "rejected", "unapproved": 503})
        self.assertTrue(report["dns"]["authoritative"] and report["dns"]["unchangedUidVersion"])
        self.assertEqual(report["dns"]["ttl"], "60")
        self.assertEqual(report["tls"]["san"], report["dns"]["host"])
        self.assertRegex(report["tls"]["leafSha256"], "^[0-9a-f]{64}$")
        self.assertEqual(report["requests"], 13)
        samples = report["A6"]
        self.assertEqual([s["generation"] for s in samples], [1]*4 + [2]*2 + [3]*2 + [4]*2 + [5]*3)
        self.assertEqual([s["backend"] for s in samples], [run.BLUE]*9 + [run.GREEN]*3 + [run.BLUE])
        self.assertEqual([s["revision"] for s in samples], ["shop-v1"]*9 + ["shop-v2"]*3 + ["shop-v1"])
        self.assertEqual([s["step"] for s in samples if s["decision"] == "route rejected"],
                         ["candidate-rejected", "rollback-rejected"])
        self.assertEqual([s["generation"] for s in samples if s["decision"] == "stale acknowledgement"],
                         [2, 3, 4, 5])
        self.assertEqual((samples[-1]["step"], samples[-1]["decision"]), ("rollback", "accepted"))


if __name__ == "__main__":
    unittest.main()
