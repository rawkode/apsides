"""Rollback reads across independent processes and fresh trust boundaries."""
from copy import deepcopy
from hashlib import sha256
import os
from pathlib import Path
from shutil import copytree
import subprocess
import tempfile
import unittest

from demo import EXAMPLE, ROOT, digest, run, write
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

    def test_custom_handler_round_trip_preserves_bundle_bytes(self):
        source = EXAMPLE / "signals"
        catalog = load(self.fixture.catalog)
        lock = (source / "apsides.lock.json").read_bytes()
        catalog["sources"]["application"]["lockDigest"] = "sha256:" + sha256(lock).hexdigest()
        path = self.root / "signals.json"
        write(path, catalog)
        aps = self.fixture.aps
        plan = self.root / "plan.json"
        write(plan, run(aps, "resolve", "--catalog", path, "--platform", self.platform,
                        "--snapshots", self.fixture.output / "snapshots"))
        original = self.root / "before"
        before = run(aps, "compile", "--plan", plan, "--target", "qa",
                     "--source", source / "program.tsx", "--output", original)
        selection = preserve(self.fixture, "qa", "signals", source=source / "program.tsx", catalog=path)
        restore(self.fixture, selection, self.output)
        self.assertEqual((source / "refresh.ts").read_bytes(),
                         (self.output / "source/refresh.ts").read_bytes())
        restored = self.root / "after"
        after = run(aps, "compile", "--plan", self.output / "resolution.json", "--target", "qa",
                    "--source", self.output / "source/program.tsx", "--output", restored)
        self.assertEqual(before, after)
        handler, = load(restored / "artifact/ir.json")["handlers"]
        self.assertEqual(handler["id"], "refresh")
        bundle = Path("artifact.source/handlers/refresh.js")
        data = (restored / bundle).read_bytes()
        self.assertEqual(data, (original / bundle).read_bytes())
        self.assertEqual(sha256(data).hexdigest(), handler["bundleSha256"])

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

    def enroll(self, platform):
        write(self.platform, platform)
        policy = self.root / "policy.json"
        write(policy, {**self.fixture.waves.pins, "targets": platform["targets"]})
        self.arguments["--policy"] = policy

    def catalog(self, current):
        path = self.root / "catalog.json"
        write(path, current)
        self.arguments["--catalog"] = path
        self.arguments["--catalog-digest"] = digest(current)

    def test_storage_key_must_not_be_any_cluster_publisher(self):
        policy = self.root / "policy.json"
        self.arguments["--policy"] = policy
        publisher = self.fixture.registry["clusters"]["stg-eu"]["publisherKey"]
        write(policy, {**self.fixture.waves.pins, "retentionKey": publisher})
        from journal import attestation
        write(self.pin, attestation(self.fixture.secrets / "stg-eu.der", "rollback-archive",
                                    self.receipt["payload"]))
        self.reject("publishers cannot attest")

    def test_production_restores_across_abandoned_preview(self):
        selected = preserve(self.fixture, "prod", "prod")
        self.arguments.update({"--target": "prod", "--manifest-digest": selected["manifest"],
                               "--pin": selected["receipt"], "--store": self.fixture.output / "objects"})
        current = deepcopy(self.fixture.registry)
        del current["targets"]["pr-142"]
        self.enroll(current)
        self.reject("target set")
        catalog = load(self.fixture.catalog)
        del catalog["targets"]["pr-142"]
        self.catalog(catalog)
        self.arguments["--catalog-digest"] = digest("other")
        self.reject("reviewed catalog")
        self.catalog(catalog)
        run(self.fixture.aps, *self.command())
        updated = load(self.output / "resolution.json")
        self.assertNotIn("pr-142", updated["targets"])
        self.assertEqual(updated["targets"]["prod"], self.fixture.plan["targets"]["prod"])

    def test_added_preview_and_forged_source(self):
        current = deepcopy(self.fixture.registry)
        preview = deepcopy(current["targets"]["pr-142"])
        suffix = digest(["example/shop", 144, 1])[7:19]
        name = "shop-pr-144-" + suffix
        preview.update({"domain": name, "namespace": name, "dnsLabel": name,
                        "namespaceUid": "ns-pr-144", "projectionUid": "projection-pr-144"})
        preview["preview"]["pullRequest"] = 144
        current["targets"]["pr-144"] = preview
        self.enroll(current)
        catalog = load(self.fixture.catalog)
        catalog["targets"]["pr-144"] = {}
        forged = deepcopy(catalog)
        forged["sources"]["application"]["revision"] = "2" * 40
        self.catalog(forged)
        self.reject("archived source vector")
        self.catalog(catalog)
        run(self.fixture.aps, *self.command())
        result = load(self.output / "resolution.json")
        self.assertIn("pr-144", result["targets"])
        self.assertEqual(result["targets"]["qa"], self.fixture.plan["targets"]["qa"])

    def test_rotated_transport_requires_explicit_source_only_rebuild(self):
        current = deepcopy(self.fixture.registry)
        current["clusters"]["qa-01"]["caSha256"] = digest("new TLS policy")
        self.enroll(current)
        self.catalog(load(self.fixture.catalog))
        self.reject("differs from retained input")
        result = run(self.fixture.aps, *self.command(), "--for-rebuild")
        self.assertTrue(result["forRebuild"])
        self.assertFalse(result["releaseRestored"])
        self.assertNotEqual(load(self.output / "resolution.json")["targets"]["qa"]["enrollmentDigest"],
                            self.fixture.plan["targets"]["qa"]["enrollmentDigest"])
