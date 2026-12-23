"""Reject stale, incomplete or overbroad release evidence without running a cluster."""
from copy import deepcopy
import json
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "examples/fleet/lab"))
from gitops import academy, publication, reconcile, sources, tartan, waddle
from gitops.reconcile import CONFIG, GROUP, NAMESPACE, OWNER, RELEASE, REPOSITORIES, SYNCS, converged

REPOSITORY = REPOSITORIES + RELEASE
SYNC = SYNCS + OWNER


class WaddleEvidence(unittest.TestCase):
    def test_consumer_still_depends_on_the_watched_image_release(self):
        source = {"kind": "OCIRepository", "name": "bootstrap"}
        substitute = {"substituteFrom": [{"kind": "ConfigMap", "name": RELEASE}]}
        original = {"spec": {"sourceRef": source, "path": "./waddle-next", "wait": True, "prune": True,
                             "dependsOn": [{"name": "operator"}, {"name": OWNER}],
                             "postBuild": substitute, "healthChecks": [{"kind": "WaddleServer"}]}}
        snapshot = deepcopy(original)
        actual = waddle.consumer(original)
        self.assertEqual(original, snapshot)
        self.assertEqual(actual["spec"], {
            "sourceRef": source, "path": "./waddle-next", "wait": False, "prune": True,
            "dependsOn": [{"name": OWNER}], "postBuild": substitute})
        for change in ({"sourceRef": {"name": RELEASE}}, {"postBuild": {}}, {"dependsOn": []},
                       {"path": "./"}, {"prune": False}, {"wait": False}, {"healthChecks": []}):
            with self.subTest(change=change), patch.dict(original["spec"], change):
                with self.assertRaisesRegex(ValueError, "consumer"):
                    waddle.consumer(original)

    def test_inventory_retains_every_tenant_and_all_declared_fields(self):
        sync = {"status": {"inventory": {"entries": [
            {"id": "waddle-next_" + name + "_waddle.social_WaddleTenant", "v": "v1alpha1"}
            for name in ("a", "b")
        ]}}}
        version = "waddle.social/v1alpha1"
        objects = [{"apiVersion": version, "kind": "WaddleTenant",
                    "metadata": {"name": name, "namespace": "waddle-next"}, "spec": {"enabled": True}}
                   for name in ("a", "b")]
        live = {}
        for obj in deepcopy(objects):
            name = obj["metadata"]["name"]
            obj["metadata"].update(uid=name, labels={GROUP + "/name": waddle.OWNER, GROUP + "/namespace": NAMESPACE})
            live[name] = obj

        class Server:
            def request(self, path, **kwargs):
                return live[path.rsplit("/", 1)[1]]

        mapping = {(version, "WaddleTenant"): {"name": "waddletenants", "namespaced": True}}
        def inspect():
            return reconcile.inventory(Server(), objects, sync, mapping, waddle.OWNER)

        self.assertEqual({item["uid"] for item in inspect().values()}, {"a", "b"})
        with patch.dict(live["b"]["spec"], enabled=False):
            with self.assertRaisesRegex(ValueError, "readback"):
                inspect()
        with patch.dict(live["a"]["metadata"]["labels"], {GROUP + "/name": OWNER}):
            with self.assertRaisesRegex(ValueError, "readback"):
                inspect()
        sync["status"]["inventory"]["entries"].pop()
        with self.assertRaisesRegex(ValueError, "inventory"):
            inspect()


class AcademyInputs(unittest.TestCase):
    def test_only_the_exact_public_path_stays_outside_the_plan(self):
        secret = deepcopy(academy.PATH_SECRET)
        text = json.dumps(secret)
        projected = sources.documents(academy.platform(text))
        self.assertEqual(projected, [{k: v for k, v in secret.items() if k != "stringData"}])
        for other in ({"stringData": {"path": "changed"}}, {"data": {"key": "AA=="}},
                      {"metadata": {"namespace": "other", "name": secret["metadata"]["name"]}}):
            with self.subTest(other=other), self.assertRaisesRegex(ValueError, "unexpected Secret"):
                academy.platform(text + "\n---\n" + json.dumps({**secret, **other}))
        for wrong in ("", text + "\n---\n" + text):
            with self.assertRaisesRegex(ValueError, "exactly once"):
                academy.platform(wrong)

    def test_tartan_pins_each_image_and_the_telemetry_revision(self):
        ref = academy.IMAGE + ":reviewed"
        revision = {"name": "TARTAN_REVISION", "value": "reviewed"}
        containers = [{"image": ref, "env": [revision]}, {"image": ref}, {"image": ref}]
        pod = {"containers": containers[:1], "initContainers": containers[1:]}
        app = {"metadata": {"namespace": academy.NAMESPACE}, "spec": {"template": {"spec": pod}}}
        academy.check_release(app, ref, "reviewed")
        for container in containers:
            with patch.dict(container, image=academy.IMAGE + ":latest"), self.assertRaises(ValueError):
                academy.check_release(app, ref, "reviewed")
        with patch.dict(revision, value="stale"), self.assertRaises(ValueError):
            academy.check_release(app, ref, "reviewed")


class TartanEvidence(unittest.TestCase):
    def test_image_job_cannot_change_companions_or_configuration_authority(self):
        change = {"kind": "Deployment", "name": "tartan", "change": "changed", "truncated": False,
                  "namespace": academy.NAMESPACE, "paths": sorted(academy.IMAGE_PATHS | {academy.REVISION_PATH})}
        permissions = {"added": [], "removed": [], "changed": []}
        comparison = {"desired": {"baseIrDigest": "base", "headIrDigest": "head", "changes": [change]},
                      "diff": {"permissions": permissions}}

        def promote():
            publication.review_tartan(comparison, ("old", "base"), ("old", "head"), rotate=False)

        promote()
        for edit in ({"truncated": True}, {"name": "tartan-collector"}, {"namespace": "another"},
                     {"paths": [*change["paths"], "/spec/template/spec/volumes/1/configMap/name"]}):
            with patch.dict(change, edit), self.assertRaises(ValueError):
                promote()
        with patch.dict(permissions, added=[{"resource": "secrets"}]), self.assertRaises(ValueError):
            promote()
        with self.assertRaises(ValueError):
            publication.review_tartan(comparison, ("old", "base"), ("new", "head"), rotate=True)

    def test_rotation_may_only_move_the_named_configmap_permissions(self):
        def change(action, kind, name, paths):
            return {"change": action, "kind": kind, "name": name, "namespace": academy.NAMESPACE,
                    "truncated": False, "paths": paths}

        changes = [change("added", "ConfigMap", "new", []), change("removed", "ConfigMap", "old", []),
                   change("changed", "Deployment", "tartan", ["/spec/template/spec/volumes/1/configMap/name"])]
        verbs = [{"verb": verb, "namesAdded": ["new"], "namesRemoved": ["old"]} for verb in ("create", "list", "patch")]
        grant = {"apiGroup": "", "resource": "configmaps", "namespace": academy.NAMESPACE, "verbsChanged": verbs}
        comparison = {"desired": {"baseIrDigest": "a", "headIrDigest": "b", "changes": changes},
                      "diff": {"permissions": {"added": [], "removed": [], "changed": [grant]}}}

        def rotate(*, promote=False):
            publication.review_tartan(comparison, ("old", "a"), ("new", "b"), rotate=True, promote=promote)

        rotate()
        with self.assertRaises(ValueError):
            rotate(promote=True)
        combined = sorted(academy.IMAGE_PATHS | {academy.REVISION_PATH, *changes[-1]["paths"]})
        with patch.dict(changes[-1], paths=combined):
            rotate(promote=True)
            with self.assertRaises(ValueError):
                rotate()
            with patch.dict(changes[-1], paths=combined + ["/spec/replicas"]), self.assertRaises(ValueError):
                rotate(promote=True)
        with patch.dict(verbs[0], namesAdded=["new", "other"]), self.assertRaises(ValueError):
            rotate()
        changes[-1]["paths"].append(academy.REVISION_PATH)
        with self.assertRaises(ValueError):
            rotate()

    def test_defaulted_fields_must_preserve_declared_types_and_order(self):
        desired = {"spec": {"replicas": 1, "containers": [{"name": "a"}, {"name": "b"}]}}
        live = deepcopy(desired)
        live["spec"]["containers"][0]["imagePullPolicy"] = "Always"
        self.assertTrue(reconcile.includes(live, desired))
        with patch.dict(live["spec"], replicas=True):
            self.assertFalse(reconcile.includes(live, desired))
        live["spec"]["containers"].reverse()
        self.assertFalse(reconcile.includes(live, desired))

    def test_config_rotation_must_reach_the_pod_template(self):
        name = "tartan-config-test"
        config = {"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": name},
                  "data": {"forge.cue": "package forge"}}
        volume = {"configMap": {"name": name}}
        deployment = {"apiVersion": "apps/v1", "kind": "Deployment",
                      "metadata": {"name": "tartan", "namespace": academy.NAMESPACE},
                      "spec": {"template": {"spec": {"volumes": [volume]}}}}
        unrelated = [{**config, "metadata": {"name": "tartan-env-test"}},
                     {**deployment, "metadata": {"name": "tartan-collector", "namespace": academy.NAMESPACE}}]
        self.assertEqual(tartan.config_name([*unrelated, config, deployment]), name)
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
