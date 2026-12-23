"""A build may outlast a checkpoint, but it cannot choose its successor."""
from copy import deepcopy
import os
from pathlib import Path
import tempfile
import unittest

from demo import ROOT, digest, platform_fixtures, write
from drill.fixture import FENCE_KEYS, WAVE_KEYS, Fixture, Journal, attestation, load


class BuildWitnessTest(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        root = Path(folder.name)
        fixture = Fixture(Path(os.environ.get("APS", ROOT / "target/debug/aps")), root)
        fixture.secrets = root / "keys"
        fixture.secrets.mkdir()
        platform = platform_fixtures(root, fixture.secrets)
        self.fixture = fixture
        fixture.registry = platform
        fixture.platform = root / "platform.json"
        self.wave = Journal(fixture, "waves", "delivery", {
            "fleetId": "shop-test", "repository": platform["repository"],
            "application": platform["application"], "targets": platform["targets"],
            "maxParallel": 2, "healthTtlSeconds": 180, "rollbackWindowSeconds": 3600,
        }, WAVE_KEYS)
        self.fence = Journal(fixture, "fence", "fence", {
            "instance": "drill-qa", "clusterBinding": "qa-01", "maxTargets": 16,
            "cluster": platform["clusters"]["qa-01"],
        }, FENCE_KEYS)

    def test_planned_rotation_requires_matching_independent_capture(self):
        drill = self.fixture
        drill.observers, drill.snapshots = {}, {}
        drill.capture()
        current = drill.resolve(drill.catalog)
        drill.rotation = ("qa-01", "next.qa.example.com")
        proposed = drill.planned_rotation(drill.catalog)
        self.assertEqual(current, drill.resolve(drill.catalog))
        self.assertEqual([k for k, v in current["targets"].items() if v != proposed["targets"][k]], ["qa"])
        with self.assertRaisesRegex(ValueError, "fleet inputs changed"):
            drill.check_resolution(proposed, drill.catalog)

        sample = deepcopy(drill.snapshots["qa-01"]["payload"])
        sample.update(epoch=2, resourceVersion="117")
        sample["observation"]["profileRevision"] = sample["profile"]["profileRevision"] = 18
        sample["profile"]["routing"]["dnsZone"] = "next.qa.example.com"
        drill.registry["clusters"]["qa-01"].update(epoch=2, profileRevision=18,
                                                   profileDigest=digest(sample["profile"]))
        write(drill.platform, drill.registry)
        write(drill.output / "snapshots/qa-01.json",
              attestation(drill.secrets / "qa-01.der", "environment-snapshot", sample))
        drill.check_resolution(proposed, drill.catalog)

    def test_unchanged_attestation_preserves_both_journals(self):
        for journal in (self.wave, self.fence):
            with self.subTest(kind=journal.kind):
                before = deepcopy(journal.state)
                self.assertEqual(journal.attest_unchanged(), before)
                self.assertEqual(load(journal.pin)["payload"]["head"], before["head"])

    def test_changed_checkpoint_cannot_be_overwritten(self):
        for journal in (self.wave, self.fence):
            with self.subTest(kind=journal.kind):
                changed = load(journal.pin)
                changed["payload"]["head"]["sequence"] += 1
                write(journal.pin, changed)
                with self.assertRaisesRegex(ValueError, "checkpoint changed"):
                    journal.attest_unchanged()
                self.assertEqual(load(journal.pin), changed)

    def test_unwitnessed_successor_cannot_be_renewed(self):
        old = deepcopy(self.fence.state)
        sample = load(self.fence.folder.parent / "snapshots/qa-01.json")
        self.fence.apply("observer", "refresh", snapshot=sample)
        self.fence.state = old
        self.fence.last_pin = load(self.fence.folder / "0000.json")["pin"]
        write(self.fence.pin, self.fence.last_pin)
        with self.assertRaisesRegex(ValueError, "different fence"):
            self.fence.attest_unchanged()
