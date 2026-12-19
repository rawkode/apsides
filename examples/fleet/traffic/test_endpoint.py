"""Response, credential and cleanup boundaries of the opt-in local traffic lab."""
from copy import deepcopy
import json
import unittest
from unittest.mock import patch

import endpoint


class EndpointTest(unittest.TestCase):
    def setUp(self):
        self.identity = endpoint.expected("stg-us", "shop.us.staging.example.com")
        self.container = {
            "ports": [{"containerPort": 8080}], "image": endpoint.PODINFO,
            "env": [{"name": "PUBLIC_URL", "value": self.identity["url"]},
                    {"name": "PODINFO_PORT", "value": "8080"},
                    {"name": "PODINFO_UI_MESSAGE", "value": json.dumps(self.identity)}]}
        self.valid = {"version": "6.17.0", "hostname": "abc", "message": json.dumps(self.identity)}

    def test_no_credentials_or_substitute_images(self):
        endpoint.settings(self.container, self.identity)
        extra = deepcopy(self.container)
        extra["env"].append({"name": "TOKEN", "value": "example"})
        modified = deepcopy(self.container)
        modified["env"][0]["value"] = "https://other.example.com"
        for obj in (extra, modified, {**self.container, "image": "podinfo:latest"}):
            with self.assertRaises(ValueError):
                endpoint.settings(obj, self.identity)

    def test_probes_are_scoped_to_replica_route_and_image(self):
        def check(**diff):
            return endpoint.validate(json.dumps({**self.valid, **diff}), self.identity, {"abc"})
        self.assertEqual("abc", check())
        for row in ({"hostname": "def"}, {"version": "6.16.0"},
                    {"message": json.dumps({**self.identity, "target": "stg-eu"})},
                    {"message": json.dumps({**self.identity, "image": "old"})}):
            with self.assertRaises(ValueError):
                check(**row)

    def test_only_local_example_hosts(self):
        with self.assertRaises(ValueError):
            endpoint.expected("prod", "shop.example.com")

    @patch("endpoint.docker")
    def test_container_cannot_take_unreviewed_images_or_settings(self, docker):
        for image, values in (("busybox:latest", {}), (endpoint.NGINX, {"PATH": "/tmp"}),
                              (endpoint.PODINFO, {"TOKEN": "fixture"})):
            with self.assertRaises(ValueError):
                with endpoint.local_container(image, values):
                    self.fail("unapproved container started")
        docker.assert_not_called()

    @patch("endpoint.docker")
    def test_mapping_must_be_loopback(self, docker):
        uid = "1" * 64
        docker.side_effect = [uid, "", "0.0.0.0:32145", uid, ""]
        with self.assertRaisesRegex(ValueError, "unexpected bind address"):
            with endpoint.instance({}, self.identity):
                self.fail("untrusted mapping became reachable")
        docker.assert_called_with("rm", "-f", uid)

    @patch("endpoint.docker")
    def test_ambiguous_cleanup_never_removes_an_unrelated_container(self, docker):
        docker.side_effect = ["1" * 64, RuntimeError("uncertain start"), "2" * 64]
        with self.assertRaisesRegex(ValueError, "ambiguous container"):
            with endpoint.instance({}, self.identity):
                self.fail("partial start succeeded")
        self.assertFalse(any(call.args[0] == "rm" for call in docker.call_args_list))
