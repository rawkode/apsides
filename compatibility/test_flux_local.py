"""Read-back and integrity regressions without Docker or Kubernetes."""
from copy import deepcopy
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

from flux_local.binaries import PINS, verified
from flux_local.review import (APP, HELM_LABELS, KUSTOMIZE_LABELS, REF, SYNC_SPEC, source_spec, sync_spec,
                               verify_chain, verify_workload)
from lab import Hold
from pins import PODINFO, pinned

ROOT = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(ROOT / path) for path in ("scripts", "examples/fleet", "examples/reactive/kubernetes")]
from flux_local import reconcile
from flux_local.reconcile import APPS, REQUEST, REVIEW, point
from fleet_drills import FLUX_VALUES, check_flux


class ControllerTests(unittest.TestCase):
    def test_restart_requires_a_new_successful_reconciliation(self):
        initial = {"kind": "GitRepository", "spec": {"interval": "5s"},
                   "metadata": {"uid": "source", "generation": 2},
                   "status": {"lastHandledReconcileAt": "old", "observedGeneration": 2,
                              "conditions": [{"type": "Ready", "observedGeneration": 2, "status": "True"}]}}
        written = deepcopy(initial)
        written["metadata"]["annotations"] = {REQUEST: "new"}
        acknowledged = deepcopy(written)
        acknowledged["status"]["lastHandledReconcileAt"] = "new"
        failed = deepcopy(acknowledged)
        failed["status"]["conditions"][0]["status"] = "False"
        stale = deepcopy(acknowledged)
        stale["status"]["observedGeneration"] = 1

        api = Mock()
        api.request.side_effect = [initial, written, written, failed, stale, acknowledged]
        with patch.object(reconcile.secrets, "token_hex", return_value="new"), patch.object(reconcile.time, "sleep"):
            self.assertEqual(reconcile.refresh(api, REVIEW, lambda: None), "GitRepository")
        self.assertEqual(api.request.call_count, 6)
        self.assertEqual(api.request.call_args_list[1].args, (
            REVIEW + "?fieldManager=restart-probe", "PATCH",
            {"metadata": {"uid": "source", "annotations": {REQUEST: "new"}}}))
        for update in ({"uid": "replacement"}, {"generation": 3}, {"deletionTimestamp": "terminating"}):
            changed = deepcopy(acknowledged)
            changed["metadata"].update(update)
            api.request.side_effect = [initial, written, changed]
            with self.subTest(update=update), self.assertRaisesRegex(Hold, "replaced or changed"):
                reconcile.refresh(api, REVIEW, lambda: None)

    def test_drift_probe_cannot_hide_a_rollout_during_restart(self):
        promoted = {"commit": "a" * 40, "uids": ["deployment", "service", "route"],
                    "generation": 2, "version": 2, "configDigest": "expected"}
        for key in ("uids", "generation", "version", "configDigest"):
            api = Mock()
            with (self.subTest(key=key), patch.object(reconcile, "observe", return_value={**promoted, key: None}),
                  self.assertRaisesRegex(Hold, "restart changed")):
                reconcile.repair(api, None, None, promoted, {}, lambda: None)
            api.request.assert_not_called()

    def test_timeout_names_unready_controllers_without_exposing_messages(self):
        good = {"metadata": {"generation": 1}, "status": {"observedGeneration": 1, "conditions": [
            {"type": "Ready", "observedGeneration": 1, "status": "True"}]}}
        broken = {"status": {"message": "private response"}}
        with (patch.object(reconcile, "until", side_effect=TimeoutError),
              patch.object(reconcile, "get", side_effect=[good, good, good, broken]),
              self.assertRaisesRegex(TimeoutError, r"^promotion \(waiting for HelmRelease\)$")):
            reconcile.wait_for_revision(None, None, None, None, {}, False, None, "promotion")

    def test_point_checks_both_identities_before_any_write(self):
        url, rev = "http://127.0.0.1:10000/review.git", "a" * 40
        existing = {"spec": source_spec(url, rev), "metadata": {"uid": "source"}}
        us = {"spec": sync_spec("stg-us"), "metadata": {"uid": "sync"}}
        eu = {**us, "spec": sync_spec("stg-eu")}
        pair = (rev, "source", "sync")

        class Api:
            def request(self, path, **kwargs):
                return deepcopy({REVIEW: source, APPS: overlay}[path])

        # The read-only fake fails immediately on POST or PUT.
        for source, overlay, prior in (({}, us, None), (existing, {}, None), (existing, eu, None),
                                       ({}, {}, pair), (existing, us, pair), (existing, {}, pair),
                                       (existing, eu, ("1" * 40, "source", "sync")),
                                       (existing, eu, (rev, "source", "retired")),
                                       (existing, eu, (rev, "retired", "sync"))):
            with self.subTest(prior=prior, overlay=overlay), self.assertRaises(Hold):
                point(Api(), url, "b" * 40, site="stg-eu", prior=prior)

    def test_source_chain_cannot_follow_another_reference(self):
        url, sha = "http://127.0.0.1:10000/review.git", "a" * 40
        status = {"artifact": {"digest": "sha256:" + "c" * 64}}
        chart = {"sourceRef": REF, "chart": "./chart", "reconcileStrategy": "Revision", "version": "*"}
        approved = {"chart": {"spec": chart}}

        def tracked(label, manager):
            return {"labels": label, "managedFields": [{"manager": manager, "fieldsV1": {"f:spec": {}}}]}

        args = [{"spec": source_spec(url, sha), "status": status}, {"spec": SYNC_SPEC},
                {"spec": approved, "metadata": tracked(KUSTOMIZE_LABELS, "kustomize-controller"),
                 "status": {"history": [{"version": 1, "namespace": APP, "name": APP, "chartName": APP}]}},
                {"spec": chart, "metadata": tracked(HELM_LABELS, "helm-controller"), "status": status}, None]
        verify_chain(url, sha, approved, *args)
        staging = deepcopy(args)
        staging[1]["spec"] = sync_spec("stg-eu")
        verify_chain(url, sha, approved, *staging, site="stg-eu")
        for site in ("stg-us", None, "stg-eu/../stg-us", "production"):
            with self.subTest(site=site), self.assertRaises(Hold):
                verify_chain(url, sha, approved, *staging, site=site)
        for resource, field, bad in ((0, "url", "http://127.0.0.1:20000/review.git"),
                                     (1, "sourceRef", {**REF, "name": "other"}), (3, "chart", "./other"),
                                     (3, "sourceRef", {**REF, "namespace": "other"})):
            changed = deepcopy(args)
            changed[resource]["spec"][field] = bad
            with self.subTest(field=field), self.assertRaises(Hold):
                verify_chain(url, sha, approved, *changed)

    def test_helm_identity_and_all_admitted_fields_are_bound(self):
        revision = "c" * 40
        metadata = {"name": APP, "namespace": APP,
                    "labels": {**HELM_LABELS, "app.kubernetes.io/managed-by": "Helm",
                               "helm.sh/chart": f"podinfo-{PODINFO}_{revision[:12]}"},
                    "annotations": {"meta.helm.sh/release-name": APP, "meta.helm.sh/release-namespace": APP},
                    "managedFields": [{"manager": "helm-controller", "fieldsV1": {"f:spec": {"f:replicas": {}}}}]}
        for kind, reference, injected in (
                ("Deployment", {"replicas": 2, "template": {"spec": {"containers": [{"name": APP}]}}},
                 {"template": {"spec": {"containers": [{"name": APP, "command": ["unexpected"]}]}}}),
                ("HTTPRoute", {"parentRefs": [{"name": "envoy"}]},
                 {"parentRefs": [{"name": "envoy", "port": 8090}]})):
            obj = {"kind": kind, "metadata": metadata, "spec": reference}
            verify_workload(obj, reference, revision)
            foreign = deepcopy(obj)
            foreign["metadata"]["annotations"]["meta.helm.sh/release-name"] = "foreign"
            owner = deepcopy(obj)
            owner["metadata"]["managedFields"][0]["manager"] = "other"
            for changed in (foreign, owner, {**obj, "spec": {**reference, **injected}}):
                with self.subTest(kind=kind), self.assertRaises(Hold):
                    verify_workload(changed, reference, revision)

    def test_controller_pins_reject_replacement(self):
        with tempfile.TemporaryDirectory() as root:
            for name, (version, _) in PINS.items():
                self.assertRegex(pinned(f"ghcr.io/fluxcd/{name}:{version}"), r"@sha256:[a-f0-9]{64}$")
                fake = Path(root) / name
                fake.write_bytes(b"wrong")
                with self.assertRaisesRegex(ValueError, "unpinned"):
                    verified(name, fake)

    def test_hold_mixed_or_stale_evidence(self):
        def step(index, count, generation):
            sha = str(index) * 40
            values, config = FLUX_VALUES[count]
            return {"commit": sha, "marker": index == 1, "version": index, "generation": generation,
                    "sourceArtifact": "sha256:" + str(index) * 64, "chartArtifact": "sha256:" + str(index + 4) * 64,
                    "values": values, "configDigest": config, "replicas": count,
                    "chart": PODINFO + "+" + sha[:12],
                    "uids": [f"00000000-0000-0000-0000-00000000000{n}" for n in range(3)]}

        result = {"steps": [step(1, 2, 1), step(2, 3, 2), step(3, 2, 5)], "scope": "loopback",
                  "conflict": 409, "pruned": True, "driftRecovered": 4,
                  "restart": ["GitRepository", "HelmChart", "Kustomization", "HelmRelease"],
                  "sourceCommit": "4" * 40, "render": "sha256:" + "a" * 64, "staleRevision": "held",
                  "applicationReadiness": "untested"}
        parent = {"gitCommit": result["sourceCommit"], "render": result["render"], "flux": result,
                  "readBack": "verified", "effectCount": 1, "remote": False, "wave": "pre-production",
                  "approval": "fixture", "excluded": "Helm test hooks", "cursor": 42,
                  **{k: "held" for k in ("staleApproval", "conflict", "replay", "changedInput",
                                         "delayedExpiry", "clockRollback")}}
        report = {"version": "v1.34.3", "fixtures": 12, "invocations": 70, "gitPromotion": parent}
        check_flux(report)
        for key, value in (("approval", "forged"), ("wave", "production"), ("excluded", ""), ("cursor", 0)):
            with self.subTest(key=key), self.assertRaises(RuntimeError):
                check_flux({**report, "gitPromotion": {**parent, key: value}})
        for key in ("commit", "chart", "values", "configDigest", "generation", "marker",
                    "version", "replicas", "sourceArtifact", "chartArtifact"):
            mixed = deepcopy(report)
            steps = mixed["gitPromotion"]["flux"]["steps"]
            steps[1][key] = steps[0][key]
            with self.subTest(key=key), self.assertRaises(RuntimeError):
                check_flux(mixed)
        for key, forged in (("sourceCommit", "5" * 40), ("render", "sha256:" + "b" * 64),
                            ("restart", True), ("restart", ["GitRepository", "HelmChart"]),
                            ("driftRecovered", 3), ("applicationReadiness", "verified")):
            with self.subTest(key=key), self.assertRaises(RuntimeError):
                check_flux({**report, "gitPromotion": {**parent, "flux": {**result, key: forged}}})
