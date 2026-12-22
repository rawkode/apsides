"""Response, credential and cleanup boundaries of the opt-in local traffic lab."""
from copy import deepcopy
import json
import ssl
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

    @patch("endpoint.request", return_value=(200, b"", 1234, "shared"))
    def test_shared_certificate_is_a_probe_failure(self, request):
        with self.assertRaisesRegex(ValueError, "cross-target certificate accepted"):
            endpoint.verify(None, 0, "stg-us", "shop.us.staging.example.com", {"abc": 1},
                            "shop.eu.staging.example.com")
        request.assert_called_once()

    def test_ambiguous_response_is_rejected(self):
        with self.assertRaisesRegex(ValueError, "ambiguous"):
            endpoint.application('{"hostname":"old","hostname":"abc"}', ["abc"])

    def test_compare_exact_loaded_config_bytes_for_every_member(self):
        expected = json.dumps(self.identity, separators=(",", ":"))
        host = "shop.us.staging.example.com"
        members = dict.fromkeys(["a", "b", "c"])
        cert = ssl.SSLCertVerificationError()
        cert.verify_code = 62

        def probe(messages):
            answers = [(200, json.dumps({**self.valid, "hostname": uid, "message": message}),
                        1234, "certificate") for uid, message in messages]
            with patch("endpoint.request", side_effect=[cert, (421,), *answers]):
                return endpoint.verify(None, 0, "stg-us", host, members, "other")

        first = [("a", expected), ("b", expected)]
        complete = probe(first + [("c", expected)])
        self.assertEqual(complete["replicaConfigSha256"],
                         dict.fromkeys(members, endpoint.config_digest(expected)))
        with self.assertRaisesRegex(ValueError, "coverage"):
            probe(first + [("b", expected)])
        for old in (json.dumps(self.identity), "unreviewed message"):
            with self.assertRaises(endpoint.StaleConfiguration) as error:
                probe(first + [("c", old)])
            report = error.exception.report
            self.assertNotIn("reported", report)
            self.assertNotIn(old, str(report))
            self.assertEqual(report["replicaConfigSha256"]["c"], endpoint.config_digest(old))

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
        for image, argv in ((endpoint.NGINX, endpoint.PODINFO_CHART_COMMAND),
                            (endpoint.PODINFO, ("./podinfo", "--port=8080", "--other"))):
            with self.assertRaises(ValueError):
                with endpoint.local_container(image, {}, argv=argv):
                    self.fail("unreviewed command started")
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
