"""Exercise all-or-nothing import and the separate API evidence contract."""
from copy import deepcopy
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import Mock, call, patch

from guestbook_api import COLLECTIONS, dry_run, retained
from lab import Hold
from native import compile_native
from pins import ARGO
from qualify import GUESTBOOK

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from fleet_drills import check_guestbook


class GuestbookTests(unittest.TestCase):
    def test_failed_round_trip_never_publishes_a_partial_release(self):
        def drop_one(argv, **_):
            if argv[1] == "import":
                return b'{"normalizations":[]}'
            self.assertEqual(argv[1], "compile")
            folder = Path(argv[-1])
            folder.mkdir()
            (folder / "ir.json").write_text(json.dumps({
                "testOnly": False, "inputs": [], "outputs": [], "handlers": [], "reactions": [],
                "resources": [{"desired": docs[0]}],
            }))

        docs = [{"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": name, "namespace": GUESTBOOK},
                 "data": {"one": "1"}} for name in ("first", "second")]
        with tempfile.TemporaryDirectory() as root, patch("native.run", drop_one):
            output = Path(root) / "candidate"
            with self.assertRaisesRegex(Hold, "lost or added semantics"):
                compile_native("unused", docs, GUESTBOOK, output)
            self.assertEqual(list(Path(root).iterdir()), [])

    def test_dry_run_is_strict_and_checks_absence_afterwards(self):
        api = Mock()
        obj = {"kind": "Service", "metadata": {"namespace": GUESTBOOK, "name": GUESTBOOK},
               "spec": {"ports": [{"targetPort": "http"}]}}
        api.request.side_effect = [obj, {"reason": "NotFound"}]
        self.assertEqual(dry_run(api, obj), "Service")
        path = COLLECTIONS["Service"]
        self.assertEqual(api.request.call_args_list, [
            call(path + "?dryRun=All&fieldValidation=Strict", "POST", obj, expect=(201,)),
            call(path + "/" + GUESTBOOK, expect=(404,)),
        ])
        api.request.side_effect = [obj, {"reason": "Forbidden"}]
        with self.assertRaisesRegex(Hold, "absent"):
            dry_run(api, obj)

    def test_boolean_cannot_stand_in_for_a_defaulted_probe_integer(self):
        probe = {"httpGet": {"path": "/", "port": "http"}}
        desired = {"kind": "Deployment", "metadata": {"namespace": GUESTBOOK, "name": GUESTBOOK},
                   "spec": {"template": {"spec": {"containers": [
                       {"readinessProbe": probe, "livenessProbe": probe}]}}}}
        defaulted = deepcopy(desired)
        for item in defaulted["spec"]["template"]["spec"]["containers"][0].values():
            item["httpGet"]["scheme"] = "HTTP"
            item.update(timeoutSeconds=True, periodSeconds=10, successThreshold=1, failureThreshold=3)
        api = Mock()
        api.request.side_effect = [defaulted, {"reason": "NotFound"}]
        with self.assertRaisesRegex(Hold, "probe defaults"):
            dry_run(api, desired)

    def test_defaulting_cannot_hide_lost_or_retyped_fields(self):
        original = {"ports": [{"name": "http"}, {"name": "https"}], "replicas": 1, "resources": {}}
        self.assertTrue(retained(original, {**original, "revisionHistoryLimit": 10}))
        for diff in [{"replicas": True}, {"ports": []}, {"ports": original["ports"][::-1]}, {"resources": None}]:
            self.assertFalse(retained(original, {**original, **diff}))
        self.assertFalse(retained(original, {"ports": original["ports"], "replicas": 1}))

    def test_every_profile_requires_distinct_plans_and_both_api_observations(self):
        profiles = {name: {"irDigest": str(size) * 64, "replicas": size, "dryRunAndAbsent": ["Deployment", "Service"]}
                    for name, size in (("stg-eu", 2), ("stg-us", 3), ("production", 6))}
        report = {"chartRevision": ARGO, "kubernetes": "v1.34.3", "profiles": profiles}
        check_guestbook(report)
        for diff in [{"replicas": 2}, {"replicas": 3.0}, {"irDigest": "2" * 64}, {"dryRunAndAbsent": ["Deployment"]}]:
            invalid = deepcopy(report)
            invalid["profiles"]["stg-us"].update(diff)
            with self.assertRaisesRegex(RuntimeError, "Guestbook"):
                check_guestbook(invalid)
        invalid = deepcopy(report)
        invalid["profiles"]["production"]["replicas"] = 6.0
        with self.assertRaisesRegex(RuntimeError, "Guestbook"):
            check_guestbook(invalid)
        del profiles["production"]
        with self.assertRaisesRegex(RuntimeError, "Guestbook"):
            check_guestbook(report)
