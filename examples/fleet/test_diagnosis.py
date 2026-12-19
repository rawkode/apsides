"""Compare signed discovery to current witnessed progress without new commands."""
from copy import deepcopy
import json
import os
from pathlib import Path
from shutil import copytree
import tempfile
import unittest

from demo import ROOT, digest, run, write
from drill.fixture import Fixture, attestation, load


class DiagnosisTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        folder = tempfile.TemporaryDirectory()
        cls.addClassCleanup(folder.cleanup)
        cls.drill = Fixture(Path(os.environ.get("APS", ROOT / "target/debug/aps")),
                            Path(folder.name) / "run")
        cls.drill.__enter__()
        cls.addClassCleanup(cls.drill.__exit__, None, None, None)
        cls.drill.activate("qa")

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.platform = deepcopy(self.drill.registry)
        self.catalog = load(self.drill.catalog)
        self.folder = copytree(self.drill.output / "snapshots", self.root / "snapshots")

    def diagnose(self):
        write(self.root / "catalog.json", self.catalog)
        write(self.root / "platform.json", self.platform)
        lane = self.drill.waves
        before = lane.state["head"]
        result = run(self.drill.aps, "diagnose", "--platform", self.root / "platform.json",
                     "--snapshots", self.folder, "--catalog", self.root / "catalog.json",
                     "--policy", lane.policy, "--database", lane.database)
        self.assertEqual(result["schemaVersion"], "apsides.dev/fleet-diagnosis/v1")
        self.assertIs(result["diagnosticOnly"], True)
        self.assertEqual(result["delivery"]["head"], before)
        self.assertEqual(lane.read()["head"], before)
        raw = json.dumps(result)
        for restricted in ('"signature":', "checkpointPath", "nonce", "publisherKey",
                           "private-marker", "executor", "eligible", "idTokenFile"):
            self.assertNotIn(restricted, raw)
        return result

    def update(self, cluster, change):
        path = self.folder / (cluster + ".json")
        sample = load(path)["payload"]
        change(sample)
        write(path, attestation(self.drill.secrets / (cluster + ".der"), "environment-snapshot", sample))

    def test_witnessed_state_and_live_telemetry_have_different_lifetimes(self):
        self.update("stg-eu", lambda s: s["observation"].update(nodesReadySchedulable=1))
        report = self.diagnose()
        self.assertEqual(report["plan"]["state"], "matched")
        self.assertEqual(report["clusters"]["stg-eu"]["sample"]["nodesReadySchedulable"], 1)
        self.assertEqual(report["plan"]["targets"]["stg-eu"]["changes"], [])
        self.assertEqual(report["plan"]["targets"]["stg-eu"]["replicaOrigin"], "cluster")
        self.assertEqual(report["plan"]["targets"]["prod"]["replicaOrigin"], "environment")
        progress = report["delivery"]["targets"]
        self.assertEqual(progress["qa"]["lifecycle"], "committed")
        self.assertEqual(progress["qa"]["health"], "matched")
        self.assertEqual(progress["stg-eu"]["unverifiedPredecessors"], [])
        self.assertEqual(progress["preprod"]["unverifiedPredecessors"], ["stg-eu", "stg-us"])

    def test_only_the_changed_staging_profile_diverges(self):
        def rotate(sample):
            profile = sample["profile"]
            profile["routing"]["dnsZone"] = "next.eu.staging.example.com"
            profile["profileRevision"] += 1
            sample["observation"]["profileRevision"] = profile["profileRevision"]
            sample["epoch"] += 1
            self.platform["clusters"]["stg-eu"].update(
                epoch=sample["epoch"], profileDigest=digest(profile), profileRevision=profile["profileRevision"])
        self.update("stg-eu", rotate)
        plan = self.diagnose()["plan"]
        self.assertEqual(plan["state"], "changed")
        self.assertEqual(plan["retirementReviewRequired"], [])
        targets = plan["targets"]
        self.assertEqual([t for t in targets if targets[t]["changes"]], ["stg-eu"])
        self.assertEqual(targets["stg-eu"]["changes"], ["enrollment", "input"])
        self.assertEqual(targets["stg-eu"]["hostname"], "shop.next.eu.staging.example.com")
        self.assertEqual(targets["stg-us"]["hostname"], "shop.us.staging.example.com")

    def test_invalid_samples_do_not_publish_untrusted_values_or_partial_plans(self):
        (self.folder / "qa-01.json").unlink()
        self.update("stg-us", lambda s: s.update(capturedAt=s["capturedAt"] - 700))
        self.update("stg-eu", lambda s: s.update(sourceUid="private-marker"))
        path = self.folder / "prod-01.json"
        unsigned = load(path)
        unsigned["payload"]["observation"]["nodesTotal"] = 12345
        write(path, unsigned)
        report = self.diagnose()
        self.assertEqual(report["plan"]["state"], "unresolved")
        self.assertNotIn("targets", report["plan"])
        clusters = report["clusters"]
        self.assertEqual(clusters["qa-01"]["state"], "unavailable")
        self.assertIn("stale", clusters["stg-us"]["reason"])
        self.assertIn("replaced", clusters["stg-eu"]["reason"])
        self.assertIn("signature", clusters["prod-01"]["reason"])
        for name in ("qa-01", "stg-eu", "stg-us", "prod-01"):
            self.assertNotIn("sample", clusters[name])
        self.assertEqual(clusters["preprod-01"]["state"], "current")

    def test_reopening_the_same_preview_requires_retiring_its_prior_lifecycle(self):
        target = self.platform["targets"]["pr-142"]
        previous = target["namespace"]
        target["preview"]["lifecycle"] = 2
        name = "shop-pr-142-" + digest(["example/shop", 142, 2])[7:19]
        target.update(domain=name, namespace=name, dnsLabel=name, namespaceUid="ns-new",
                      projectionUid="projected-new")
        report = self.diagnose()
        self.assertIs(report["platformValid"], True)
        self.assertIs(report["enrollmentMatchesPolicy"], False)
        self.assertEqual(report["plan"]["retirementReviewRequired"], ["pr-142"])
        old = report["delivery"]["targets"]["pr-142"]["reviewedDestination"]
        new = report["plan"]["targets"]["pr-142"]["destination"]
        self.assertEqual((old["namespace"], old["previewLifecycle"]), (previous, 1))
        self.assertEqual((new["namespace"], new["previewLifecycle"]), (name, 2))
        self.assertEqual(old["pullRequest"], new["pullRequest"])

    def test_replacement_behind_an_unchanged_name_requires_retirement_review(self):
        for field in ("namespaceUid", "projectionUid"):
            with self.subTest(field=field):
                target = self.platform["targets"]["stg-us"]
                old = target[field]
                target[field] = "replacement"
                report = self.diagnose()
                self.assertEqual(report["plan"]["retirementReviewRequired"], ["stg-us"])
                target[field] = old

    def test_invalid_inventory_cannot_report_a_policy_match(self):
        self.platform["clusters"]["stg-eu"]["endpoint"] = "http://invalid.example"
        report = self.diagnose()
        self.assertIs(report["platformValid"], False)
        self.assertIs(report["enrollmentMatchesPolicy"], False)
        self.assertEqual(report["clusters"], {})
        self.assertEqual(report["plan"]["state"], "unresolved")

    def test_inventory_change_requires_review_for_target_retirement(self):
        del self.platform["targets"]["pr-142"]
        del self.catalog["targets"]["pr-142"]
        report = self.diagnose()
        self.assertIs(report["enrollmentMatchesPolicy"], False)
        self.assertEqual(report["plan"]["retirementReviewRequired"], ["pr-142"])
        self.assertEqual(report["plan"]["targets"]["prod"]["changes"], [])
