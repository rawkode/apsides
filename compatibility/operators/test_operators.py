"""Network-free negative controls. No Docker, kubeconfig or credentials required."""
import base64
import copy
import json
import os
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest.mock import patch

import run as runner
import admission
import disposable
import kind_cluster
from fixtures import CHARTS, PEER, overlay, target, validate
from lab import Hold, run, select, verified
from probes import b64, operator_result, result


class RenderControls(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cache = Path(os.environ.get("APSIDES_OPERATOR_CACHE", "work/compatibility/cache"))
        with runner.lab(cache) as l:
            cls.docs = {name: l.render(l.root / (name + ".tgz"), name, overlay(name, "v1")) for name in CHARTS}

    def test_real_charts(self):
        for chart, docs in self.docs.items():
            validate(chart, docs, "v1")

    def test_chart_renders_are_separate_from_the_compiled_peer(self):
        def compile_peer(aps, docs, chart, output):
            self.assertEqual(aps, "aps")
            self.assertEqual(docs, [{"apiVersion": "v1", "kind": "ConfigMap",
                                     "metadata": {"name": PEER, "namespace": chart},
                                     "data": {"profile": "stg-eu", "partner": chart}}])
            output.mkdir()
            (output / "ir.json").write_text(json.dumps({"resources": [{"desired": docs[0]}]}))
            return "peer-digest"

        rows = []
        cache = Path(os.environ.get("APSIDES_OPERATOR_CACHE", "work/compatibility/cache"))
        with runner.lab(cache) as lab, patch.object(runner, "compile_native", side_effect=compile_peer) as compiler:
            cases = runner.prepare(lab, "aps", rows, "stg-eu")
        self.assertEqual(set(cases), set(CHARTS))
        self.assertEqual(compiler.call_count, len(CHARTS))
        for case in cases.values():
            row = case["row"]
            self.assertEqual(row["peerImport"], "passed")
            self.assertEqual(row["peerIrDigest"], "peer-digest")
            for revision in (row, row["candidate"]):
                self.assertEqual(revision["render"], "passed")
                self.assertEqual(revision["import"], "untested")
                if "Secret" in revision["kinds"]:
                    self.assertNotIn("manifestDigest", revision)

    def test_disjoint_inventory(self):
        peer = {"kind": "ConfigMap", "metadata": {"name": PEER}}
        for chart, docs in self.docs.items():
            for extra in (peer, docs[0], {"kind": "CronJob", "metadata": {"name": "other"}}):
                with self.assertRaises(Hold):
                    validate(chart, [*docs, extra], "v1")

    def test_no_mutable_images_or_unapproved_sidecars(self):
        for chart, docs in copy.deepcopy(self.docs).items():
            pod = select(docs, "Deployment", target(chart))["spec"]["template"]["spec"]
            pod.setdefault("initContainers", []).append({"image": "example.test/foreign:latest"})
            with self.assertRaisesRegex(Hold, "unlocked"):
                validate(chart, docs, "v1")
            pod["initContainers"].pop()
            pod["containers"][0]["image"] = "wrong.example.test/app@sha256:" + "f" * 64
            with self.assertRaisesRegex(Hold, "unlocked"):
                validate(chart, docs, "v1")

    def test_reject_stale_dashboard_or_scrape_plan(self):
        for chart, name, key in (("grafana", "lab-dashboard", "probe.json"),
                                 ("prometheus", "prometheus-server", "prometheus.yml")):
            docs = copy.deepcopy(self.docs[chart])
            cm = select(docs, "ConfigMap", name)
            cm["data"][key] = cm["data"][key].replace("v1", "old")
            with self.assertRaises(Hold):
                validate(chart, docs, "v1")

    def test_reject_absent_crd(self):
        docs = self.docs["cert-manager"]
        with self.assertRaisesRegex(Hold, "CRD"):
            validate("cert-manager", [d for d in docs if d["metadata"]["name"] != "issuers.cert-manager.io"], "v1")


class ProbeControls(unittest.TestCase):
    def test_stale_or_unprovisioned_dashboard(self):
        body = {"meta": {"provisioned": True}, "dashboard": {"title": "v1", "uid": "lab-probe"}}
        self.assertTrue(result("grafana", "v1", body))
        self.assertFalse(result("grafana", "v2", body))
        body["meta"]["provisioned"] = False
        self.assertFalse(result("grafana", "v1", body))

    def test_up_requires_exact_target(self):
        sample = {"metric": {"__name__": "up", "job": "v2", "instance": "localhost:9090"}, "value": [1, "1"]}
        body = {"status": "success", "data": {"result": [sample]}}
        self.assertTrue(result("prometheus", "v2", body))
        self.assertFalse(result("prometheus", "v1", body))
        sample["value"][1] = "0"
        self.assertFalse(result("prometheus", "v2", body))

    def sample(self, kind, data):
        resource = {"metadata": {"uid": "current"}, "kind": kind,
                    "status": {"conditions": [{"type": "Ready", "status": "True"}]}}
        secret = {"metadata": {"ownerReferences": [{"uid": "current", "kind": kind}]}, "data": data}
        return resource, secret

    def test_external_secret_requires_current_owner_and_data(self):
        obj, secret = self.sample("ExternalSecret", {"version": b64("public-v1")})
        self.assertTrue(operator_result("external-secrets", "v1", obj, secret))
        self.assertFalse(operator_result("external-secrets", "v2", obj, secret))
        obj["metadata"]["uid"] = "replacement"
        self.assertFalse(operator_result("external-secrets", "v1", obj, secret))

    def test_real_certificate_matching_key_and_dns(self):
        with TemporaryDirectory() as tmp:
            cert, key = Path(tmp) / "cert", Path(tmp) / "key"
            run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1", "-subj",
                 "/CN=lab", "-addext", "subjectAltName=DNS:v1.example.test", "-out", cert, "-keyout", key])
            obj, secret = self.sample("Certificate", {"tls.crt": b64(cert.read_text()), "tls.key": b64(key.read_text())})
            secret["type"] = "kubernetes.io/tls"
            self.assertTrue(operator_result("cert-manager", "v1", obj, secret))
            self.assertFalse(operator_result("cert-manager", "v2", obj, secret))
            other = run(["openssl", "genpkey", "-algorithm", "RSA"])
            secret["data"]["tls.key"] = base64.b64encode(other).decode()
            with self.assertRaisesRegex(Hold, "mismatched"):
                operator_result("cert-manager", "v1", obj, secret)


class SafetyControls(unittest.TestCase):
    def test_timed_out_admission_is_reported_without_replaying_a_write(self):
        cases = {"cert-manager": {"row": {}}, "grafana": {"row": {}}}
        with (patch.object(admission, "verified"),
              patch.object(admission, "control_plane") as plane,
              patch.object(admission, "chart_checks", side_effect=TimeoutError("sensitive body")) as check):
            plane.return_value.__enter__.return_value.request.return_value = {"gitVersion": "v" + admission.KUBE}
            with self.assertRaisesRegex(Hold, "^cert-manager API request timed out after 30s$"):
                admission.check_api(cases)
        plane.assert_called_once_with(request_timeout=30)
        check.assert_called_once()
        self.assertEqual(cases["cert-manager"]["row"]["api"], {"status": "failed"})
        self.assertEqual(cases["grafana"]["row"], {})

    def test_tool_mismatch_blocks_execution(self):
        with self.assertRaisesRegex(Hold, "unpinned"):
            verified("openssl", "0" * 64)

    def test_kubeconfig_target_and_exec_plugin_rejected(self):
        name = "aps-acc-ops-study"
        context = "kind-" + name
        endpoint = {"server": "https://127.0.0.1:12345", "certificate-authority-data": "temporary"}
        identity = {"client-certificate-data": "local", "client-key-data": "local"}
        doc = {"current-context": context, "clusters": [{"name": context, "cluster": endpoint}],
               "users": [{"name": context, "user": identity}],
               "contexts": [{"name": context, "context": {"cluster": context, "user": context}}]}
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "file"
            path.write_text(json.dumps(doc))
            kind_cluster.check_config(path, name)
            for obj, field, value in [(endpoint, "server", "https://prod.example.test"),
                                      (identity, "exec", {}), (doc, "current-context", "prod")]:
                with patch.dict(obj, {field: value}):
                    path.write_text(json.dumps(doc))
                    with self.assertRaisesRegex(Hold, "unexpected kind"):
                        kind_cluster.check_config(path, name)

    def test_mocked_cluster_name_collision_and_failed_create_cleanup(self):
        with TemporaryDirectory() as tmp, patch.object(kind_cluster, "verified", return_value="kind"), \
                patch.object(kind_cluster.shutil, "which", return_value="/bin/mock"), \
                patch.object(Path, "is_socket", return_value=True), \
                patch.object(kind_cluster.secrets, "token_hex", return_value="test"), \
                patch.object(kind_cluster, "run") as invoke:
            l = SimpleNamespace(env={}, root=Path(tmp))
            invoke.side_effect = [b"", b"aps-acc-ops-test\n"]
            with self.assertRaisesRegex(Hold, "existing cluster"):
                disposable.check_kind(l, {}, {})
            self.assertEqual(invoke.call_count, 2)
            report = {}
            invoke.reset_mock()
            invoke.side_effect = [b"", b"", Hold("creation failed"), b"", b""]
            with self.assertRaisesRegex(Hold, "creation failed"):
                disposable.check_kind(l, {}, report)
            self.assertEqual(invoke.call_args_list[3].args[0][1:5], ["delete", "cluster", "--name", "aps-acc-ops-test"])
            self.assertEqual(report["kindCleanup"], "passed")
            self.assertEqual(report["kind"], "failed")


if __name__ == "__main__":
    unittest.main()
