"""Negative tests for the two-site fixture. No cluster, chart cache or container needed."""
from unittest.mock import Mock, patch
import json
import unittest

# The entrypoint sets the same isolated fixture imports as the lab.
from flux_local import staging_wave
from flux_local.overlay import CHART_IMAGE, IMAGE, check_workload, gateway
from flux_local.reconcile import APPS, REVIEW, SOURCE_URL, SYNC, point
from endpoint import PODINFO_CHART_COMMAND, expected
from lab import Hold


class AuthorityTests(unittest.TestCase):
    def setUp(self):
        self.wall, self.age = 99, 0
        self.drill = Mock()
        self.drill.pending_deadline.side_effect = lambda site, _: 100 if site == "stg-eu" else 110
        pending = {site: {"ticket": {"issuedAt": 98}} for site in ("stg-eu", "stg-us")}
        self.guard = staging_wave.Admission(self.drill, pending, lambda: self.wall, lambda: self.age)

    def test_both_deadlines_apply_after_the_last_site_read(self):
        def delayed(site, _):
            if site == "stg-us":
                self.wall = 100
                return 110
            return 100

        self.drill.pending_deadline.side_effect = delayed
        with self.assertRaisesRegex(Hold, "expired"):
            self.guard.publish()
        self.drill.repo.git.assert_not_called()

    def test_frozen_or_regressing_wall_clock_cannot_extend_the_interval(self):
        for wall, age in ((99, 1), (98, 0)):
            self.wall, self.age = wall, age
            with self.subTest(wall=wall), self.assertRaisesRegex(Hold, "expired"):
                self.guard.publish()
        self.drill.repo.git.assert_not_called()

    def test_delay_after_reads_or_source_creation_cannot_activate_a_site(self):
        def exercise(delay, expected):
            writes = []
            self.wall = 99
            def request(path, method="GET", body=None, **kwargs):
                if path == delay:
                    self.wall = 100
                if method == "GET":
                    return {"kind": "Status"}
                writes.append(path)
                return {**body, "metadata": {"uid": "fixture"}}

            api = Mock(request=request)
            with self.assertRaisesRegex(Hold, "expired"):
                point(api, "http://127.0.0.1:10000/review.git", "a" * 40, site="stg-eu",
                      authorize=lambda: self.guard.require_current("stg-eu"))
            self.assertEqual(writes, expected)
            self.assertNotIn(SYNC, writes)
        for delay in (REVIEW, APPS, SOURCE_URL):
            with self.subTest(delay=delay):
                exercise(delay, [SOURCE_URL] if delay == SOURCE_URL else [])


class ProbeTests(unittest.TestCase):
    def test_discard_a_sample_when_status_changes_during_a_read(self):
        check = staging_wave.stable_probe
        read = Mock(side_effect=[None, 1, None, 1, 1])
        request = Mock(side_effect=["discarded", "fresh"])
        self.assertIsNone(check(1, read, request))
        request.assert_not_called()
        self.assertIsNone(check(1, read, request))
        self.assertEqual(check(1, read, request), "fresh")

    def test_do_not_retry_changed_identity_or_failed_traffic(self):
        for sequence in ([2], [1, 2]):
            with self.subTest(sequence=sequence), self.assertRaises(Hold):
                staging_wave.stable_probe(1, Mock(side_effect=sequence), Mock())
        with self.assertRaises(ValueError):
            staging_wave.stable_probe(1, Mock(return_value=1), Mock(side_effect=ValueError))


class WorkloadTests(unittest.TestCase):
    def setUp(self):
        self.site = staging_wave.EU
        self.host = "shop.eu.staging.example.com"
        identity = expected(self.site, self.host)
        shared = {"namespace": "shop-staging", "hostname": self.host,
                  "ingressClass": "nginx-internal", "tlsProfile": "staging"}
        self.entry = {
            "stage": "staging",
            "input": {**shared, "clusterBinding": self.site, "id": self.site,
                      "image": IMAGE, "replicas": 2, "application": "shop"},
            "route": {**shared, "service": "shop", "port": 80},
        }
        self.parent = {"name": "europe", "namespace": "network-system", "sectionName": "https"}
        self.backend = {"name": "podinfo", "weight": 1, "port": 80}
        self.route = {"hostnames": [self.host], "parentRefs": [self.parent], "rules": [{"backendRefs": [self.backend]}]}
        labels = {"app.kubernetes.io/name": "podinfo"}
        self.service = {"ports": [{"port": 80, "targetPort": "http"}], "selector": labels}
        self.container = {"image": CHART_IMAGE, "command": list(PODINFO_CHART_COMMAND),
                          "env": [{"name": "PUBLIC_URL", "value": identity["url"]},
                                  {"name": "PODINFO_UI_MESSAGE",
                                   "value": json.dumps(identity, separators=(",", ":"))}],
                          "ports": [{"name": "http", "containerPort": 8080}]}
        self.spec = {"replicas": 2, "selector": {"matchLabels": labels},
                     "template": {"metadata": {"labels": labels}, "spec": {"containers": [self.container]}}}
        self.objects = {"Deployment": {"spec": self.spec}, "Service": {"spec": self.service},
                        "HTTPRoute": {"spec": self.route}}

    def check(self):
        return check_workload(self.site, self.entry, self.objects)

    def test_allow_only_declared_defaults(self):
        self.assertEqual(gateway(self.site, self.entry), self.parent)
        before = self.check()
        self.parent.update(group="gateway.networking.k8s.io", kind="Gateway")
        self.backend.update(group="", kind="Service")
        self.assertEqual(before, self.check())

    def test_cross_site_substitution_or_another_process_cannot_supply_health(self):
        self.check()
        for obj, key, value in (
                (self.entry["input"], "clusterBinding", "stg-us"),
                (self.entry["route"], "ingressClass", "gateway-us"),
                (self.parent, "name", "america"), (self.parent, "group", "other"),
                (self.route, "hostnames", ["shop.us.staging.example.com"]),
                (self.backend, "kind", "Bucket"), (self.backend, "name", "other"),
                (self.service, "selector", {"app": "other"}),
                (self.service["ports"][0], "targetPort", "grpc"),
                (self.container, "command", ["./podinfo"]), (self.container, "image", IMAGE),
                (self.container, "args", ["--grpc-port=4444"]), (self.spec, "replicas", 3),
                (self.container["env"][0], "value", "https://other.example.com"),
                (self.container["env"][1], "value", "{}"),
                (self.container, "envFrom", [{"configMapRef": {"name": "extra"}}])):
            with self.subTest(key=key, value=value), patch.dict(obj, {key: value}), self.assertRaises(Hold):
                self.check()
