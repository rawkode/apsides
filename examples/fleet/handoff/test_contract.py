"""Deterministic policy and interrupted-request checks without a cluster."""
from copy import deepcopy
from dataclasses import replace
import unittest
from unittest.mock import Mock, patch

from contract import Hold, Review, availability, owners, payload
from fixture import OLD, deployment


class ContractTests(unittest.TestCase):
    def setUp(self):
        self.obj = deployment(OLD)
        self.obj["spec"]["replicas"] = 4
        self.obj["metadata"].update(uid="original", generation=3, resourceVersion="opaque",
            managedFields=[{"manager": "delivery", "operation": "Apply",
                            "fieldsV1": {"f:spec": {"f:template": {}, "f:selector": {}, "f:replicas": {}}}}])
        self.obj["status"] = {"replicas": 4, "availableReplicas": 4, "updatedReplicas": 4,
                              "readyReplicas": 4, "observedGeneration": 3}
        self.hpa = {"metadata": {"uid": "hpa", "resourceVersion": "one"}}
        route = {"metadata": {"uid": "service", "resourceVersion": "two"}}
        self.review = Review(None, self.obj, route, self.hpa)
        self.review.observe = Mock(return_value=(self.obj, self.hpa))
        self.review.retired.add("fixed")

    def test_delegated_payloads_are_conditional_and_omit_count(self):
        grant = self.review.approve("share")
        self.assertEqual(payload(grant)["spec"], {"replicas": 4})
        for action in ("omit", "sync", "rollback"):
            obj = payload(replace(grant, action=action))
            self.assertNotIn("replicas", obj["spec"])
            self.assertEqual(obj["metadata"]["uid"], "original")
            self.assertEqual(obj["metadata"]["resourceVersion"], "opaque")

    def test_changed_hpa_version_invalidates_grant(self):
        grant = self.review.approve("share")
        self.hpa["metadata"]["resourceVersion"] = "next"
        with self.assertRaisesRegex(Hold, "stale grant"):
            self.review.execute(grant)
        self.assertIsNone(self.review.grant)

    def test_unknown_owner_and_unowned_workload_are_held(self):
        entries = self.obj["metadata"]["managedFields"]
        extra = deepcopy(entries[0])
        extra["manager"] = "peer"
        entries.append(extra)
        with self.assertRaisesRegex(Hold, "conflicting lifecycle"):
            owners(self.obj)
        entries.clear()
        with self.assertRaisesRegex(Hold, "missing lifecycle"):
            owners(self.obj)

    def test_generation_and_availability_are_both_required(self):
        for key in ("availableReplicas", "observedGeneration", "readyReplicas"):
            obj = deepcopy(self.obj)
            obj["status"][key] -= 1
            with self.assertRaisesRegex(Hold, "unverified readiness"):
                availability(obj)

    def test_revocation_during_read_blocks_even_preview(self):
        grant = self.review.approve("share")

        def revoke():
            self.review.grant = None
            return self.obj, self.hpa

        self.review.observe.side_effect = revoke
        with self.assertRaisesRegex(Hold, "revoked grant"):
            self.review.execute(grant)

    def test_ambiguous_write_stops_retry_and_rollback(self):
        grant = self.review.approve("share")
        with patch("contract.apply", side_effect=[payload(grant), TimeoutError()]) as send:
            with self.assertRaises(TimeoutError):
                self.review.execute(grant)
        self.assertEqual(send.call_count, 2)  # One dry run and one attempted mutation.
        for action in ("share", "rollback"):
            with self.assertRaisesRegex(Hold, "unreviewed transition"):
                self.review.approve(action)
