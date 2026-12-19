"""Rollback reads across independent processes and fresh trust boundaries."""
from copy import deepcopy
import os
from pathlib import Path
from shutil import copytree
import subprocess
import tempfile
import unittest

from demo import ROOT, digest, run, write
from drill.fixture import Fixture, load, now
from drill.custody import preserve, restore


class ArchiveTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        folder = tempfile.TemporaryDirectory()
        cls.addClassCleanup(folder.cleanup)
        root = Path(folder.name)
        aps = Path(os.environ.get("APS", ROOT / "target/debug/aps"))
        cls.fixture = Fixture(aps, root / "fleet")
        cls.fixture.__enter__()
        cls.addClassCleanup(cls.fixture.__exit__, None, None, None)
        cls.qa = preserve(cls.fixture, "qa", "qa")

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.pin = self.root / "pin.json"
        self.receipt = load(self.qa["receipt"])
        write(self.pin, self.receipt)
        self.platform = self.root / "platform.json"
        write(self.platform, self.fixture.registry)
        self.store = copytree(self.fixture.output / "objects", self.root / "store")
        self.output = self.root / "recovered"
        self.arguments = {
            "--target": "qa", "--pin": self.pin, "--policy": self.fixture.waves.policy,
            "--store": self.store, "--manifest-digest": self.qa["manifest"],
            "--platform": self.platform, "--snapshots": self.fixture.output / "snapshots",
            "--output": self.output,
        }

    def command(self):
        return ["restore", *(item for pair in self.arguments.items() for item in pair)]

    def reject(self, why):
        result = subprocess.run([self.fixture.aps, "fleet", *self.command()], text=True,
                                check=False, capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(why, result.stderr)
        self.assertFalse(self.output.exists())

    def test_full_roundtrip_no_generated_input_or_credentials(self):
        original = self.fixture.source.parent
        reference = restore(self.fixture, self.qa, self.output)
        self.assertNotIn("artifact", reference)
        self.assertEqual({p.name for p in self.output.iterdir()},
                         {"catalog.json", "resolution.json", "source"})
        source = self.output / "source"
        self.assertEqual({p.name for p in source.iterdir()}, {"program.tsx", "apsides.lock.json"})
        for path in source.iterdir():
            self.assertEqual(path.read_bytes(), (original / path.name).read_bytes())
        self.assertEqual(load(self.output / "resolution.json"), self.fixture.plan)
        sentinel = self.output / "existing"
        sentinel.write_text("keep me")
        result = subprocess.run([self.fixture.aps, "fleet", *self.command()], text=True,
                                check=False, capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("fresh path", result.stderr)
        self.assertEqual(sentinel.read_text(), "keep me")

    def test_wrong_target_or_selector(self):
        self.arguments["--target"] = "stg-us"
        self.reject("invalid or expired")
        self.arguments["--target"] = "qa"
        self.arguments["--manifest-digest"] = digest("different")
        self.reject("rollback request differs")

    def test_expired_and_untrusted_receipts(self):
        payload = self.receipt["payload"]
        sign = self.fixture.waves.sign
        write(self.pin, sign("observer", "rollback-archive", payload))
        self.reject("signature")
        expired = {**payload, "archivedAt": now() - 60, "retainedUntil": now() - 1}
        write(self.pin, sign("retention", "rollback-archive", expired))
        self.reject("invalid or expired")
        payload["archive"]["inputDigest"] = digest("different")
        write(self.pin, sign("retention", "rollback-archive", payload))
        self.reject("differs from custody")

    def test_corruption_or_missing_source_leaves_no_partial_recovery(self):
        index = self.store / self.qa["manifest"].split(":")[1]
        source = self.store / load(index)["source"]["program.tsx"].split(":")[1]
        source.write_text("altered")
        self.reject("integrity")
        source.unlink()
        self.reject("No such file")
        index.write_text("changed")
        self.reject("integrity")

    def test_fresh_enrollment_required_even_with_a_valid_archive(self):
        changed = deepcopy(self.fixture.registry)
        changed["targets"]["qa"]["namespaceUid"] = "recreated"
        write(self.platform, changed)
        policy = self.root / "policy.json"
        self.arguments["--policy"] = policy
        write(policy, {**self.fixture.waves.pins, "targets": changed["targets"]})
        self.reject("differs from retained input")

    def test_peer_only_change_preserves_target_and_refreshes_plan(self):
        changed = deepcopy(self.fixture.registry)
        changed["targets"]["stg-eu"]["namespaceUid"] = "changed-peer"
        write(self.platform, changed)
        policy = self.root / "policy.json"
        self.arguments["--policy"] = policy
        write(policy, {**self.fixture.waves.pins, "targets": changed["targets"]})
        run(self.fixture.aps, *self.command())
        plan = load(self.output / "resolution.json")
        self.assertNotEqual(plan["platformDigest"], self.fixture.plan["platformDigest"])
        self.assertEqual(plan["targets"]["qa"], self.fixture.plan["targets"]["qa"])
        self.assertNotEqual(plan["targets"]["stg-eu"], self.fixture.plan["targets"]["stg-eu"])
