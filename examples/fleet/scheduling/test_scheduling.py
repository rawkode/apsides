"""Guard the approved input across admission and the last blocking IR read."""
from copy import deepcopy
import unittest
from unittest.mock import Mock, patch

import run


class Controls(unittest.TestCase):
    def setUp(self):
        self.pod = {"containers": [{"name": "shop", "image": "example.invalid/shop@sha256:" + "0" * 64,
                                   "resources": {"requests": {"memory": "16Mi", "cpu": "10m"}}}]}
        self.expected = run.footprint(self.pod)
        self.workload = {"kind": "Deployment", "spec": {"replicas": 1, "template": {"spec": self.pod}}}
        self.ir = {"resources": [{"kind": "Deployment", "desired": self.workload}]}
        self.pin = run.digest(self.ir)

    def test_mutated_resource_and_image_at_each_admission(self):
        for field, bad in (("image", "different"), ("resources", {"requests": {"cpu": "9m"}})):
            forged = deepcopy(self.pod)
            forged["containers"][0][field] = bad
            for kind in ("Deployment", "ReplicaSet", "Pod"):
                spec = forged if kind == "Pod" else {"replicas": 1, "template": {"spec": forged}}
                obj = {"kind": kind, "spec": spec}
                with self.subTest(kind=kind, changed=field), self.assertRaisesRegex(ValueError, "unreviewed"):
                    run.verify_workload(obj, self.expected)

    def test_crossing_expiry_during_ir_read_cannot_post(self):
        for finished in (7, 9, 10):
            api = Mock()
            clock = [8]

            def read(_):
                clock[0] = finished
                return self.ir

            with patch.object(run, "load", read), patch.object(run, "now", lambda: clock[0]):
                with self.assertRaisesRegex(ValueError, "expired"):
                    run.submit(api, "ignored", self.pin, 9, self.expected)
            api.request.assert_not_called()

    def test_mutated_post_rejected_against_independent_approval(self):
        def replace(_path, _method, body):
            body["spec"]["template"]["spec"]["containers"][0]["image"] = "other"
            return body

        api = Mock()
        api.request.side_effect = replace
        with patch.object(run, "load", return_value=self.ir), patch.object(run, "now", return_value=8):
            with self.assertRaisesRegex(ValueError, "unreviewed image"):
                run.submit(api, "ignored", self.pin, 9, self.expected)
        api.request.assert_called_once()
