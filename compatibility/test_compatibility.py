"""Fast policy and fixture regressions. No cluster or downloads."""
import base64
import copy
import io
import json
import os
import subprocess
import sys
import tarfile
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import Mock, patch

from cluster import fast_import
from contracts import (argo_synced, compare_review, flux_config_digest, flux_hold, flux_synced,
                       reviewed_values, sources, substitute)
from fetch import verify
from lab import Hold, documents, run
from live import approved, prepare, route_ready, wait_for_flux
from native import compile_native, compile_reviewed, compiler_environment, normalize, review_chart
from pins import ARGO, PODINFO
from qualify import REJECTED, test_render

CM = {"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "sample"}, "data": {"a": "b"}}


class ImportTests(unittest.TestCase):
    def test_private_home_preserves_only_the_offline_toolchain(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            ambient = {"PATH": "/bin", "HOME": str(root), "KUBECONFIG": "private", "CANARY": "private"}
            with patch.dict(os.environ, ambient, clear=True):
                environment = compiler_environment(root / "lab")
                self.assertEqual(environment, {
                    "PATH": "/bin", "HOME": str(root / "lab"), "KUBECONFIG": os.devnull,
                    "CARGO_HOME": str(root / ".cargo"), "RUSTUP_HOME": str(root / ".rustup"),
                    "CARGO_NET_OFFLINE": "true",
                })
                os.environ.update(CARGO_HOME="/cache/cargo", RUSTUP_HOME="/cache/rustup")
                self.assertEqual(compiler_environment(root / "lab"), {
                    **environment, "CARGO_HOME": "/cache/cargo", "RUSTUP_HOME": "/cache/rustup",
                })

    def test_negative_fixture_requires_its_specific_reason(self):
        rows = []
        secret = {"apiVersion": "v1", "kind": "Secret", "metadata": {"name": "unsafe"}}
        test_render(rows, "secret", lambda: [secret], rejection="managed Secret")
        self.assertEqual(rows[-1]["import"], REJECTED)
        self.assertNotIn("manifestDigest", rows[-1])
        with self.assertRaisesRegex(Hold, "unexpected rejection"):
            test_render(rows, "wrong reason", lambda: [secret], rejection="mutable reference")
        with self.assertRaisesRegex(Hold, "missing compiler"):
            test_render(rows, "missing tools", lambda: [secret])
        with self.assertRaisesRegex(Hold, "became representable"):
            test_render(rows, "valid", lambda: [CM], rejection="managed Secret")

    def test_chart_review_is_exact_and_preserves_the_original(self):
        docs = [dict(CM, spec={"items": [{"optional": None, "value": 0}]})]
        path = "/spec/items/0/optional"
        expected, changes = review_chart(docs, omitted=[(1, path)])
        self.assertIn("optional", docs[0]["spec"]["items"][0])
        self.assertEqual(expected[0]["spec"]["items"], [{"value": 0}])
        self.assertEqual(changes, [{"action": "omit-optional-null", "object": 1, "path": path}])
        with self.assertRaisesRegex(Hold, "optional null"):
            review_chart(docs, omitted=[(1, "/spec/items/0/value")])
        with self.assertRaisesRegex(Hold, "destination"):
            review_chart(docs, podinfo=True)

    def test_partner_lifecycle_blocks_the_whole_set_before_compilation(self):
        for fields, reason in (({"finalizers": ["owner.test/hold"]}, "deletion lifecycle"),
                               ({"annotations": {"argocd.argoproj.io/hook": "Sync"}}, "hook"),
                               ({"annotations": {"helm.sh/hook": "test"}}, "hook")):
            docs = [CM, dict(CM, metadata={"name": "other", **fields})]
            with tempfile.TemporaryDirectory() as folder:
                output = Path(folder) / "candidate"
                with self.assertRaisesRegex(Hold, reason):
                    compile_reviewed("unused", docs, docs, "compat", output)
                self.assertFalse(output.exists())

    def test_whole_release_or_nothing(self):
        for invalid in (
            {**CM, "metadata": {"name": "other", "namespace": "foo"}},
            {**CM, "kind": "Namespace"},
            {**CM, "metadata": {"name": "other", "annotations": {"helm.sh/hook": "pre-install"}}},
            {**CM, "binaryData": {}},
            CM,
        ):
            with self.assertRaises(Hold):
                normalize([CM, invalid], "compat")

    def test_ambiguous_yaml_numbers_are_never_coerced(self):
        for literal in ("1:20", "1:20.5", "023", "0x10", "1e2", "2026-01-01", "y"):
            with self.subTest(literal=literal):
                with self.assertRaisesRegex(Hold, "ambiguous"):
                    documents("replicas: " + literal)
                self.assertEqual(documents(f'replicas: "{literal}"'), [{"replicas": literal}])

    def test_duplicate_keys(self):
        with self.assertRaises(Hold):
            documents("kind: Secret\nkind: ConfigMap")

    def test_c5_rejected_secret_and_tool_diagnostics(self):
        marker = "synthetic-redaction-marker-42"
        encoded = base64.b64encode(marker.encode()).decode()
        out = io.StringIO()
        secret = {"kind": "Secret", "metadata": {"name": "invalid"},
                  "stringData": {"marker": marker, "invalid": 42}, "data": {"canary": encoded}}
        with tempfile.TemporaryDirectory() as directory, redirect_stdout(out), redirect_stderr(out):
            path = Path(directory) / "candidate"
            with self.assertRaisesRegex(Hold, "document 2/kind") as rejected:
                compile_native("unused", [CM, secret], "compat", path)
            self.assertFalse(path.exists())
            with self.assertRaises(Hold) as failed:
                run([sys.executable, "-c", "import sys; print(sys.stdin.read()); sys.exit(1)"],
                    (marker + encoded).encode())
        for sensitive in (marker, encoded):
            self.assertNotIn(sensitive, out.getvalue() + str(rejected.exception) + str(failed.exception))

    def test_b4_reject_changed_chart_with_fixed_git(self):
        with self.assertRaisesRegex(ValueError, "digest mismatch"):
            verify(b"same Git, different chart", "podinfo.tgz")

    def test_b5_delegated_field_absent(self):
        obj = {"apiVersion": "apps/v1", "kind": "Deployment", "metadata": {"name": "scaled"},
               "spec": {"template": {"spec": {"containers": [
                   {"image": "registry.test/x@sha256:" + "0" * 64, "name": "one"}]}}}}
        self.assertNotIn("replicas", normalize([obj], "compat")[0]["spec"])


class PolicyTests(unittest.TestCase):
    def test_flux_retries_fit_inside_the_sync_deadline(self):
        with tempfile.TemporaryDirectory() as folder:
            tool = Mock(root=Path(folder))
            with tarfile.open(tool.root / "podinfo.tgz", "w:gz"):
                pass
            tool.flux_release.return_value = {"spec": {
                "install": {"strategy": {"name": "RetryOnFailure"}},
                "upgrade": {"strategy": {"name": "RetryOnFailure"}},
                "values": {"httpRoute": {}, "redis": {}},
            }}
            files, _, _ = prepare(tool, "flux", "stg-eu", 1, True)
            spec = json.loads(files["apps/release.yaml"])["spec"]
            self.assertEqual(spec["timeout"], "2m")
            for action in ("install", "upgrade"):
                self.assertEqual(spec[action], {"strategy": {"name": "RetryOnFailure", "retryInterval": "15s"}})

    def test_flux_timeout_names_the_blockers_without_raw_messages(self):
        client = Mock()
        unready = {"status": {"conditions": [{"type": "Ready", "status": "False", "reason": "PRIVATE"}]}}
        failed_install = {"status": {"conditions": [{"type": "Ready", "status": "False",
                                                     "reason": "InstallFailed", "message": "PRIVATE"}]}}
        pods = {"items": [{"status": {"containerStatuses": [
            {"name": "podinfo", "ready": True},
            {"name": "redis", "state": {"waiting": {"reason": "ImagePullBackOff", "message": "PRIVATE"}}},
            {"name": "PRIVATE", "state": {"waiting": {"reason": "PRIVATE"}}},
        ]}}]}
        client.get.side_effect = [{}, unready, failed_install, {}, pods]
        with patch("cluster.time.monotonic", side_effect=[0, 0, 300]), patch("cluster.time.sleep"), \
                self.assertRaises(Hold) as failed:
            wait_for_flux(client, ARGO, {"key": "PRIVATE"})
        self.assertEqual(str(failed.exception),
                         "Flux sync timed out (GitRepository missing, Kustomization not ready, HelmChart missing, "
                         "HelmRelease InstallFailed, podinfo ready, redis ImagePullBackOff)")

    def test_a1_old_commit_and_cached_ready_block(self):
        stale = {"status": {"sync": {"revision": ARGO, "status": "Synced"},
                            "health": {"status": "Healthy"}, "operationState": {
                                "phase": "Succeeded", "syncResult": {"revision": ARGO}}}}
        self.assertTrue(argo_synced(stale, ARGO))
        self.assertFalse(argo_synced(stale, "new-commit"))
        fresh = {"metadata": {"generation": 2}, "status": {"observedGeneration": 2,
                 "conditions": [{"type": "Ready", "status": "True", "observedGeneration": 2}]}}
        rev = "main@sha1:" + ARGO
        git = {**fresh, "status": {**fresh["status"], "artifact": {"revision": rev}}}
        applied = {**fresh, "status": {**fresh["status"], "lastAppliedRevision": rev}}
        values = {"hello": "world"}
        version = f"{PODINFO}+{ARGO[:12]}"
        chart = {"metadata": {"generation": 2, "namespace": "flux-system", "name": "podinfo-podinfo"},
                 "spec": {"sourceRef": {"kind": "GitRepository", "name": "review"}},
                 "status": {**fresh["status"], "artifact": {"revision": version},
                            "observedSourceArtifactRevision": rev}}
        config = flux_config_digest(values)
        deployed = {"version": 2, "status": "deployed", "chartVersion": version, "configDigest": config}
        release = {**fresh, "spec": {"values": values}, "status": {
            **fresh["status"], "helmChart": "flux-system/podinfo-podinfo",
            "lastAttemptedGeneration": 2, "lastAttemptedConfigDigest": config,
            "lastAttemptedRevision": version, "history": [deployed]}}
        for pending in (None, {}, {"metadata": {"generation": 1}}, fresh):
            self.assertFalse(flux_synced(git, applied, pending, ARGO, values, chart))
            self.assertFalse(flux_synced(git, applied, release, ARGO, values, pending))
        self.assertTrue(flux_synced(git, applied, release, ARGO, values, chart))
        self.assertFalse(flux_synced(git, applied, release, ARGO, {"hello": "other"}, chart))
        self.assertEqual(flux_hold(git, applied, release, ARGO, {"hello": "other"}, chart),
                         "HelmRelease config digest mismatch")
        stale = {**applied, "status": {**applied["status"], "lastAppliedRevision": "other"}}
        self.assertEqual(flux_hold(git, stale, release, ARGO, values, chart),
                         "Kustomization applied revision mismatch")
        client = Mock()
        client.get.side_effect = [git, stale, release, chart, git, applied, release, chart]
        with patch("cluster.time.sleep") as sleep:
            wait_for_flux(client, ARGO, values)
        sleep.assert_called_once()
        self.assertEqual(client.get.call_count, 8)
        # The new chart can be deployed against the previous replica values
        # before the updated HelmRelease has completed reconciliation.
        old = flux_config_digest({"hello": "previous"})
        for delta in ({"observedGeneration": 1}, {"lastAttemptedGeneration": 1},
                      {"lastAttemptedConfigDigest": old}, {"lastAttemptedConfigDigest": None},
                      {"history": [{**deployed, "configDigest": old}], "lastAttemptedConfigDigest": old},
                      {"conditions": [{"type": "Ready", "status": "True", "observedGeneration": 1}]},
                      {"conditions": fresh["status"]["conditions"] + [{"type": "Reconciling", "status": "True"}]}):
            pending = {**release, "status": {**release["status"], **delta}}
            self.assertFalse(flux_synced(git, applied, pending, ARGO, values, chart))
        # Keep Git, Kustomization, Ready and values green while the chart or
        # actually deployed Helm release is still on the preceding revision.
        for stale_part in ({"observedSourceArtifactRevision": "main@sha1:old"},
                           {"artifact": {"revision": "old"}}):
            stale_chart = {**chart, "status": {**chart["status"], **stale_part}}
            self.assertFalse(flux_synced(git, applied, release, ARGO, values, stale_chart))
        release["status"]["history"].append({**deployed, "version": 3, "chartVersion": "old"})
        self.assertFalse(flux_synced(git, applied, release, ARGO, values, chart))
        release["status"]["history"].pop()
        git["status"]["observedGeneration"] = 1
        self.assertFalse(flux_synced(git, applied, release, ARGO, values, chart))

    def test_a2_shared_repo_distinct_ids(self):
        entry = {"id": "a", "repo": "repo", "path": "apps", "revision": ARGO}
        chart = {**entry, "id": "b", "path": "helm-guestbook"}
        self.assertNotEqual(sources([entry, chart]), sources([entry, {**chart, "revision": "1" * 40}]))
        with self.assertRaises(Hold):
            sources([entry, {**chart, "id": "a"}])
        with self.assertRaises(Hold):
            sources([entry, {**chart, "revision": ""}])

    def test_a3_git_refuses_non_fast_forward_or_empty_tree(self):
        with tempfile.TemporaryDirectory() as repo:
            def git(*args, data=None):
                return subprocess.run(["git", "-C", repo, *args], capture_output=True, input=data, check=True)
            git("init", "--bare", "-b", "main")
            git("fast-import", "--quiet", data=fast_import({"a": b"0"}, ""))
            parent = git("rev-parse", "HEAD").stdout.decode().strip()
            git("fast-import", "--quiet", data=fast_import({"a": b"1"}, parent))
            with self.assertRaises(subprocess.CalledProcessError):
                git("fast-import", "--quiet", data=fast_import({"a": b"2"}, parent))
            self.assertEqual(git("show", "HEAD:a").stdout, b"1")
            with self.assertRaises(Hold):
                fast_import({}, parent)

    def test_b2_required_zone_and_literal(self):
        value = "shop.${ZONE} $${LITERAL} $SHELL"
        with self.assertRaises(Hold):
            substitute(value, [])
        settings = [("profile", {"ZONE": "example.test"})]
        with self.assertRaises(Hold):
            substitute(value, settings + settings)
        rendered, history = substitute(value, settings)
        self.assertEqual(rendered, "shop.example.test ${LITERAL} $SHELL")
        self.assertEqual(history["ZONE"]["origin"], "profile")

    def test_b3_reference_precedence(self):
        ref = {"kind": "ConfigMap", "name": "zone", "optional": True, "targetPath": "replicaCount"}
        inline = {"replicaCount": 2}
        self.assertEqual(reviewed_values([ref], {}, inline, {})[0], inline)
        with self.assertRaisesRegex(Hold, "missing valuesKey"):
            reviewed_values([ref], {"zone": {}}, inline, {})
        with self.assertRaisesRegex(Hold, "unreviewed"):
            reviewed_values([ref], {"zone": {"values.yaml": 3}}, inline, {})
        values, history = reviewed_values([ref], {"zone": {"values.yaml": 3}}, inline,
                                          {"replicaCount": ["inline", "zone"]})
        self.assertEqual(values["replicaCount"], 3)
        self.assertEqual(history["replicaCount"][0]["value"], 2)

    def test_b6_sidecar_and_metric_order(self):
        sidecar = {"name": "reviewed", "image": "fixed"}
        app = {"kind": "Deployment", "spec": {"template": {"spec": {"containers": [{"image": "good"}]}}}}
        observed = copy.deepcopy(app)
        containers = observed["spec"]["template"]["spec"]["containers"]
        containers.append(sidecar)
        self.assertTrue(compare_review(app, observed, sidecar))
        containers[0]["image"] = "bad"
        self.assertFalse(compare_review(app, observed, sidecar))
        metrics = [{"type": "Pods"}, {"type": "Resource"}]
        hpa = {"kind": "HorizontalPodAutoscaler", "spec": {"metrics": metrics}}
        self.assertTrue(compare_review(hpa, {**hpa, "spec": {"metrics": metrics[::-1]}}))

    def test_unapproved_replicas_and_stale_route(self):
        self.assertFalse(approved("stg-eu", {"count": 99}))
        self.assertTrue(approved("stg-eu", {"count": 2}))
        route = {"metadata": {"generation": 1}, "status": {"parents": [{
            "parentRef": {"name": "envoy", "namespace": "envoy-gateway-system"},
            "conditions": [{"type": k, "status": "True", "observedGeneration": 1}
                           for k in ("Accepted", "ResolvedRefs")]}]}}
        self.assertTrue(route_ready(route))
        route["metadata"]["generation"] += 1
        self.assertFalse(route_ready(route))
