"""Reject stale, incomplete or overbroad release evidence without running a cluster."""
from copy import deepcopy
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "examples/fleet/lab"))
from gitops import tartan
from gitops.reconcile import CONFIG, GROUP, NAMESPACE, OWNER, RELEASE, REPOSITORIES, SYNCS, converged

REPOSITORY = REPOSITORIES + RELEASE
SYNC = SYNCS + OWNER


class TartanEvidence(unittest.TestCase):
    def test_defaulted_fields_must_preserve_declared_types_and_order(self):
        desired = {"spec": {"replicas": 1, "containers": [{"name": "a"}, {"name": "b"}]}}
        live = deepcopy(desired)
        live["spec"]["containers"][0]["imagePullPolicy"] = "Always"
        self.assertTrue(tartan.includes(live, desired))
        with patch.dict(live["spec"], replicas=True):
            self.assertFalse(tartan.includes(live, desired))
        live["spec"]["containers"].reverse()
        self.assertFalse(tartan.includes(live, desired))

    def test_config_rotation_must_reach_the_pod_template(self):
        name = "tartan-config-test"
        config = {"kind": "ConfigMap", "metadata": {"name": name}, "data": {"forge.cue": "package forge"}}
        volume = {"configMap": {"name": name}}
        deployment = {"kind": "Deployment", "spec": {"template": {"spec": {"volumes": [volume]}}}}
        self.assertEqual(tartan.config_name([config, deployment]), name)
        volume["configMap"]["name"] = "tartan-config-previous"
        with self.assertRaisesRegex(ValueError, "does not use"):
            tartan.config_name([config, deployment])


class ReleaseEvidence(unittest.TestCase):
    def setUp(self):
        self.revision = "latest@sha256:" + "b" * 64
        self.expected = {"metadata": {"labels": {"app": "server"}}, "data": {"version": "2"}}
        current = {"metadata": {"generation": 3}, "status": {
            "observedGeneration": 3,
            "conditions": [{"type": "Ready", "status": "True", "observedGeneration": 3}]}}
        self.objects = {REPOSITORY: deepcopy(current), SYNC: deepcopy(current), CONFIG: deepcopy(self.expected)}
        self.objects[REPOSITORY]["status"]["artifact"] = {"revision": self.revision}
        self.objects[SYNC]["status"].update(lastAppliedRevision=self.revision, inventory={
            "entries": [{"id": f"{NAMESPACE}_{RELEASE}__ConfigMap", "v": "v1"}]})
        self.objects[CONFIG]["metadata"].update(uid="same", labels={
            "app": "server", GROUP + "/name": OWNER, GROUP + "/namespace": NAMESPACE})

    def request(self, path, **_):
        return self.objects[path]

    def observe(self):
        return converged(self, self.expected, self.revision)

    def test_both_controllers_must_observe_the_same_current_revision(self):
        self.assertEqual(self.observe(), "same")
        for path in (REPOSITORY, SYNC):
            with self.subTest(path=path):
                with patch.dict(self.objects[path]["metadata"], generation=4):
                    self.assertIsNone(self.observe())
                with patch.dict(self.objects[path]["status"]["conditions"][0], observedGeneration=2):
                    self.assertIsNone(self.observe())
        old = "latest@sha256:" + "a" * 64
        with patch.dict(self.objects[REPOSITORY]["status"]["artifact"], revision=old):
            self.assertIsNone(self.observe())
        with patch.dict(self.objects[SYNC]["status"], lastAppliedRevision=old):
            self.assertIsNone(self.observe())

    def test_the_exact_release_must_exist_under_the_expected_owner(self):
        actual = self.objects[CONFIG]
        for change in ({"data": {"version": "1"}}, {"binaryData": {"other": "AA=="}},
                       {"metadata": {**actual["metadata"], "deletionTimestamp": "now"}}):
            with patch.dict(actual, change):
                self.assertIsNone(self.observe())
        with patch.dict(actual["metadata"]["labels"], {GROUP + "/name": "other"}):
            self.assertIsNone(self.observe())
        with patch.dict(actual["metadata"]["labels"], app="unknown"):
            self.assertIsNone(self.observe())
        self.assertEqual(self.observe(), "same")

    def test_pruning_must_be_limited_to_the_single_release(self):
        self.objects[SYNC]["status"]["inventory"]["entries"].append({"id": "other", "v": "v1"})
        with self.assertRaisesRegex(ValueError, "inventory"):
            self.observe()


if __name__ == "__main__":
    unittest.main()
