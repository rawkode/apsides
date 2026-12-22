"""Negative controls for the live B7/B8 application evidence."""
from hashlib import sha256
import json
from pathlib import Path
import unittest
from unittest.mock import Mock, patch

from config_delivery import (AFTER, BASE, BEFORE, IMAGE, Reading, check_source, config_delivery,
                             observe, reader, reader_spec, retire, status, verify_reader)
from lab import Hold


UID = "31354f11-b2ac-40d1-a9d5-0337d04d6990"
OTHER = "089dd1a0-a8a8-4ed0-9463-13a7cebd41e4"


def pod(uid=UID, *, restarts=0, container="one", version="21", exit_code=None, name="reader"):
    current = {"name": "reader", "restartCount": restarts, "containerID": container, "ready": True}
    state = {"phase": "Running", "conditions": [{"type": "Ready", "status": "True"}],
             "containerStatuses": [current]}
    if exit_code is not None:
        name = "candidate"
        state["phase"] = "Failed"
        current.update(ready=False, state={"terminated": {"reason": "Error", "exitCode": exit_code}})
    return {"metadata": {"name": name, "namespace": "compat", "uid": uid, "resourceVersion": version},
            "spec": reader_spec(name), "status": state}


def line(pattern, sequence, uid=UID):
    values = [BEFORE if label == "A" else AFTER for label in pattern]
    record = ["CONFIG", uid, str(sequence), *(sha256(value.encode()).hexdigest() for value in values)]
    return (" ".join(record) + "\n").encode()


class DeliveryTests(unittest.TestCase):
    def setUp(self):
        self.c = Mock()
        self.c.get.return_value = pod()
        self.prior = Reading("21", "one", 2, "AAA")

    @patch("config_delivery.until", side_effect=lambda check, _: check())
    def test_only_advance_after_fresh_in_place_volume_update(self, _):
        for pattern, sequence in [("AAA", 3), ("AAA", 2)]:
            self.c.k.return_value = line(pattern, sequence)
            self.assertIsNone(observe(self.c, "reader", UID, "ABA", self.prior))
        self.c.k.return_value = line("ABA", 3)
        self.assertEqual(observe(self.c, "reader", UID, "ABA", self.prior), Reading("21", "one", 3, "ABA"))
        self.c.get.side_effect = [pod(), pod(version="22")]
        self.assertIsNone(observe(self.c, "reader", UID, "ABA", self.prior))

    @patch("config_delivery.until", side_effect=lambda check, _: check())
    def test_reject_stale_or_mixed_replica_observations(self, _):
        for record, before, after in (
            (line("ABA", 3), pod(), pod(OTHER)),
            (line("ABA", 3), pod(restarts=1), pod()),
            (line("ABA", 3), pod(restarts=False), pod()),
            (line("ABA", 3), pod(container="two"), pod(container="two")),
            (line("ABA", 3, OTHER), pod(), pod()),
            (line("ABA", 1), pod(), pod()),
            (line("ABA", 2), pod(), pod()),
            (line("ABB", 3), pod(), pod()),
            (b"invalid log data", pod(), pod()),
        ):
            self.c.get.side_effect = [before, after]
            self.c.k.return_value = record
            with self.assertRaises(Hold):
                observe(self.c, "reader", UID, "ABA", self.prior)

    def test_every_coherent_sample_advances_the_floor(self):
        def poll_twice(check, _):
            self.assertIsNone(check())
            return check()

        with patch("config_delivery.until", side_effect=poll_twice):
            for sequence in (4, 5):
                self.c.k.side_effect = [line("AAA", 5), line("ABA", sequence)]
                with self.assertRaises(Hold):
                    observe(self.c, "reader", UID, "ABA", self.prior)
            self.c.k.side_effect = [line("AAA", 5), line("ABA", 6)]
            self.assertEqual(observe(self.c, "reader", UID, "ABA", self.prior).sequence, 6)

    def test_frozen_stable_log_after_failure_prevents_deletion(self):
        # Exercise the complete ordering up to the unsafe deletion boundary.
        def poll(check, message):
            result = check() or check()
            if not result:
                raise Hold(message)
            return result

        def get(_, resource):
            name = resource.removeprefix("pod/")
            return pod(name=name, exit_code=7 if name == "candidate" else None)

        settings = {"metadata": {"uid": OTHER, "resourceVersion": "1"}}
        updated = {"metadata": {"uid": OTHER, "resourceVersion": "2"}}
        self.c.get.side_effect = get
        self.c.k.side_effect = [line("AAA", 2), line("AAA", 3), line("ABA", 6), line("BBB", 1),
                                line("AAA", 10), line("AAA", 10), line("AAA", 10)]
        with (patch("config_delivery.config", return_value=settings),
              patch("config_delivery.mutate", return_value=updated),
              patch("config_delivery.reader", return_value=UID),
              patch("config_delivery.check_source"), patch("config_delivery.retire") as retire_call,
              patch("config_delivery.until", side_effect=poll),
              self.assertRaisesRegex(Hold, "reader did not load")):
            config_delivery(self.c)
        retire_call.assert_not_called()
        self.assertEqual(self.c.k.call_count, 7)

    def test_reject_redirected_config_references_even_if_values_match(self):
        for field in ("source", "both", "key", "mount", "subPath"):
            stable = pod(name="stable")
            spec = stable["spec"]
            container = spec["containers"][0]
            ref = container["env"][1]["valueFrom"]["configMapKeyRef"]
            if field in ("source", "both"):
                spec["volumes"][0]["configMap"]["name"] = "other-rollback"
                if field == "both":
                    ref["name"] = "other-rollback"
            elif field == "key":
                ref["key"] = "other"
            elif field == "mount":
                container["volumeMounts"][0]["mountPath"] = "/other"
            else:
                container["volumeMounts"][1]["subPath"] = "other"
            with self.assertRaises(Hold):
                verify_reader(stable, "stable")

    def test_reader_uses_the_reviewed_fixture_base_and_command(self):
        fixture = Path(__file__).resolve().parents[1] / "scripts/fixture-image/Dockerfile"
        self.assertIn("FROM " + IMAGE.removeprefix("docker.io/library/"), fixture.read_text().splitlines())

        def create(*_, data):
            body = json.loads(data)
            body["metadata"].update(uid=UID, resourceVersion="21")
            body["spec"]["containers"][0].update(edit)
            return json.dumps(body).encode()

        self.c.k.side_effect = create
        edit = {}
        self.assertEqual(reader(self.c, "reader"), UID)
        for edit in ({"image": "unreviewed"}, {"command": ["/bin/false"]}):
            with self.assertRaises(Hold):
                reader(self.c, "reader")

    def test_candidate_must_exit_for_the_injected_failure(self):
        for code in (137, 7.0):
            self.c.get.return_value = pod(exit_code=code)
            with self.assertRaises(Hold):
                status(self.c, "candidate", UID, failure=True)
        self.c.get.return_value = pod(exit_code=7)
        self.assertEqual(status(self.c, "candidate", UID, failure=True), ("21", "one"))

    def test_stable_delete_includes_both_preconditions_and_never_retries(self):
        self.c.k.return_value = b"{}"
        self.c.get.return_value = pod(OTHER)
        with self.assertRaises(Hold):
            retire(self.c, UID, "21")
        self.c.k.assert_called_once()
        self.assertEqual(self.c.k.call_args.args, ("delete", "--raw", BASE + "pods/stable", "-f", "-"))
        self.assertEqual(json.loads(self.c.k.call_args.kwargs["data"])["preconditions"],
                         {"uid": UID, "resourceVersion": "21"})

    def test_recovery_requires_immutable_original_at_the_same_version(self):
        meta = {"uid": UID, "resourceVersion": "20"}
        stored = {"metadata": meta, "data": {"version": BEFORE}, "immutable": True}
        for edit in ({"metadata": {**meta, "uid": OTHER}}, {"metadata": {**meta, "resourceVersion": "21"}},
                     {"immutable": 1}, {"data": {"version": AFTER}}, {"metadata": {}}):
            self.c.get.return_value = {**stored, **edit}
            with self.assertRaises(Hold):
                check_source(self.c, "rollback", stored, BEFORE)
