"""Offline release regressions with disposable Ed25519 keys and no network access."""
import base64
import hashlib
import io
import json
import os
import re
import subprocess
import sys
import tarfile
import tempfile
import textwrap
import time
import unittest
from unittest.mock import patch
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts/release"))
import approval
import gate
import relocate
import shop_evidence as shop

COMMIT = "1" * 40
ENV = {
    "GITHUB_REPOSITORY": gate.REPO, "GITHUB_SHA": COMMIT, "GITHUB_WORKFLOW_SHA": COMMIT,
    "GITHUB_WORKFLOW_REF": gate.WORKFLOW, "GITHUB_REF": "refs/heads/main",
    "GITHUB_REF_PROTECTED": "true", "GITHUB_EVENT_NAME": "workflow_dispatch",
    "GITHUB_RUN_ID": "37", "GITHUB_RUN_ATTEMPT": "2",
}
WORKFLOW = (ROOT / ".github/workflows/release.yml").read_text()


def make_prefix(root):
    share = root / "share/apsides"
    share.mkdir(parents=True)
    (root / "bin").mkdir()
    executable = root / "bin/aps"
    executable.write_bytes(b"synthetic test binary")
    executable.chmod(0o755)
    (share / "Cargo.lock").write_text(
        'version=4\n[[package]]\nname="one"\nversion="2"\nsource="registry"\nchecksum="' + "a" * 64 + '"'
    )
    (share / "bun.lock").write_bytes(gate.encoded({"lockfileVersion": 2, "packages": {
        "two": ["two@1.0.0", "", {}, "sha512-" + base64.b64encode(b"a" * 64).decode()]
    }}))
    (share / "symlink").symlink_to("bun.lock")
    (root / "asset-manifest.json").write_bytes(
        gate.package_cli.manifest_bytes(gate.package_cli.asset_entries(share)))


def shop_example():
    def observe(index):
        gen, flag = (1, "true") if index < 3 else (2, "false")
        sets = {"set1": "sha256:" + "a" * 64}
        if gen == 2:
            sets["set2"] = "sha256:" + "b" * 64
        current = f"set{gen}"
        pods = {}
        for uid in (f"pod{gen}a", f"pod{gen}b"):
            body = f"{uid}\n1\n{flag}\nfalse\n".encode()
            pods[uid] = {"name": uid, "container": "container-" + uid, "imageId": "image",
                         "digest": "sha256:" + hashlib.sha256(body).hexdigest()}

        def objects(suffix):
            return {name + suffix: {"uid": name + suffix,
                                    "resourceVersion": str(index if name == "config" else 1)}
                    for name in shop.HANDLERS}
        return {"inputs": objects("-input"), "outputs": objects("-result"),
                "deploymentUid": "shop", "generation": gen, "revision": sets[current],
                "currentSet": current, "sets": sets, "pods": pods}

    def after_restart(index):
        return {"writer": {"previous": {"uid": "before", "container": "old"},
                           "current": {"uid": "after", "container": "new"},
                           "deploymentUid": "deployment", "replicaSetUid": "rs"},
                "shop": observe(index)}
    return {shop.INITIAL: observe(1), shop.EQUIVALENT: observe(2), shop.CHANGED: observe(3),
            shop.RESTARTED: after_restart(3), shop.RESUMED: after_restart(4)}


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.prefix = self.root / "prefix"
        self.dist = self.root / "dist"
        make_prefix(self.prefix)
        self.context = gate.trusted_context(ENV, COMMIT)
        self.expected = gate.stage(self.prefix, self.dist, self.context)

    def test_reject_forks_unprotected_refs_and_mismatched_workflows(self):
        for key, value in (
            ("GITHUB_REPOSITORY", "fork/apsides"), ("GITHUB_REF", "refs/heads/other"),
            ("GITHUB_SHA", "b" * 40), ("GITHUB_WORKFLOW_SHA", "b" * 40),
            ("GITHUB_EVENT_NAME", "pull_request_target"), ("GITHUB_REF_PROTECTED", "false"),
            ("GITHUB_WORKFLOW_REF", "other.yml"), ("GITHUB_RUN_ID", ""),
        ):
            with self.subTest(key=key), self.assertRaises(ValueError):
                gate.trusted_context({**ENV, key: value}, COMMIT)

    def test_relocation_and_normalized_archive(self):
        restored = gate.verify(self.dist, self.expected, self.context, self.root / "extract")
        self.assertTrue((restored / "bin/aps").stat().st_mode & 0o111)
        self.assertTrue((restored / "share/apsides/symlink").is_symlink())
        os.utime(restored / "bin/aps", (111, 111))
        self.assertEqual(gate.stage(restored, self.root / "second", self.context), self.expected)
        sbom = json.loads((self.dist / gate.BOM).read_bytes())
        self.assertEqual(sbom["metadata"]["component"]["hashes"][0]["content"], gate.sha(restored / "bin/aps"))
        self.assertEqual([c["group"] for c in sbom["components"]], ["cargo", "npm"])

    def test_context_replay(self):
        with self.assertRaisesRegex(ValueError, "context"):
            gate.verify(self.dist, self.expected, {**self.context, "attempt": "3"}, self.root / "extract")

    def test_tampered_or_extra_files(self):
        for filename in (gate.ARCHIVE, gate.BOM, gate.MANIFEST):
            path = self.dist / filename
            original = path.read_bytes()
            path.write_bytes(original + b" ")
            with self.subTest(filename=filename), self.assertRaises(ValueError):
                gate.verify(self.dist, self.expected, self.context, self.root / "extract")
            path.write_bytes(original)
        (self.dist / "extra").touch()
        with self.assertRaises(ValueError):
            gate.verify(self.dist, self.expected, self.context, self.root / "extract")

    def test_rehashed_but_unrelated_sbom(self):
        (self.dist / gate.BOM).write_text("{}")
        stage = self.dist / gate.MANIFEST
        stage.write_bytes(gate.encoded(gate.manifest(self.dist, self.context)))
        with self.assertRaisesRegex(ValueError, "unrelated SBOM"):
            gate.verify(self.dist, gate.sha(stage), self.context, self.root / "extract")

    def test_changed_assets_before_staging(self):
        (self.prefix / "share/apsides/Cargo.lock").write_bytes(b"new")
        with self.assertRaisesRegex(ValueError, "asset tree changed"):
            gate.stage(self.prefix, self.root / "wrong", self.context)

    def test_reject_archive_traversal(self):
        path = self.root / "escape.tar.gz"
        with tarfile.open(path, "w:gz") as archive:
            archive.addfile(tarfile.TarInfo("aps/../../write"), io.BytesIO())
        with self.assertRaises(ValueError):
            gate.unpack(path, self.root / "unsafe")
        self.assertFalse((self.root / "write").exists())

    def reports(self):
        results = self.root / "results"
        (self.root / "inputs.json").write_bytes(gate.encoded({"aps": str(self.prefix / "bin/aps")}))
        for name in gate.SCENARIOS:
            scenario = results / name
            scenario.mkdir(parents=True)
            samples = shop_example() if name == "reactive-shop" else {}
            checks = [{"check": key, "passed": True, "evidence": samples.get(key, {"result": "fixture"})}
                      for key in sorted(gate.SCENARIOS[name] | {"cnpg-operator-installed"})]
            report = {"schemaVersion": "apsides.dev/acceptance-report/v1", "checks": checks,
                      "outcome": {"scenario": name, "passed": True, "error": None,
                                  "clusterDisposition": "deleted", "clusterAbsent": True}}
            (scenario / "report.json").write_bytes(gate.encoded(report))
        return results

    def test_shop_is_mandatory_and_the_five_observations_are_bound_to_the_receipt(self):
        results = self.reports()
        expected = {
            "twelve-decisions-and-two-serving-pods", "equivalent-edit-keeps-both-pods",
            "effective-edit-replaces-both-pods-once", "restart-preserves-checkpoints-and-replicas",
            "replacement-processes-fresh-input-without-rollout",
        }
        self.assertEqual(gate.SCENARIOS["reactive-shop"], expected)
        self.assertEqual(len(gate.SCENARIOS), 10)
        report = results / "reactive-shop/report.json"
        value = json.loads(report.read_bytes())
        for name in expected:
            partial = [row for row in value["checks"] if row["check"] != name]
            report.write_bytes(gate.encoded({**value, "checks": partial}))
            with self.subTest(missing=name), self.assertRaises(ValueError):
                gate.report_hashes(results)

    def test_shop_receipt_rechecks_responses_membership_and_writer_identity(self):
        results = self.reports()
        report = results / "reactive-shop/report.json"
        original = report.read_bytes()
        for path, value in (
            ((shop.INITIAL,), {"result": "fixture"}),
            ((shop.INITIAL, "pods", "pod1a", "digest"), "sha256:" + "c" * 64),
            ((shop.EQUIVALENT, "outputs", "slo-result", "uid"), "foreign"),
            ((shop.EQUIVALENT, "outputs", "config-result", "resourceVersion"), "1"),
            ((shop.CHANGED, "generation"), 3),
            ((shop.CHANGED, "pods"), {}),
            ((shop.RESTARTED, "writer", "current", "uid"), "before"),
            ((shop.RESTARTED, "writer", "current", "container"), "old"),
            ((shop.RESTARTED, "shop", "outputs", "config-result", "resourceVersion"), "4"),
            ((shop.RESUMED, "writer", "deploymentUid"), "replacement"),
            ((shop.RESUMED, "shop"), shop_example()[shop.CHANGED]),
        ):
            changed = json.loads(original)
            row = next(c for c in changed["checks"] if c["check"] == path[0])
            *parents, key = ("evidence", *path[1:])
            target = row
            for part in parents:
                target = target[part]
            target[key] = value
            report.write_bytes(gate.encoded(changed))
            with self.subTest(path=path), self.assertRaisesRegex(ValueError, "reactive-shop"):
                gate.report_hashes(results)

    def test_shop_rejects_replay_and_cross_observation_identity_reuse(self):
        for source in (shop.INITIAL, shop.EQUIVALENT):
            for key in ("inputs", "outputs"):
                data = shop_example()
                data[shop.RESUMED]["shop"][key] = data[source][key]
                with self.subTest(source=source, key=key), self.assertRaises(ValueError):
                    shop.verify(data)

        for process in ("previous", "current"):
            for overlap in ("shop", "set1", "set2", "config-result", "pod1b", "pod2a"):
                data = shop_example()
                for row in (shop.RESTARTED, shop.RESUMED):
                    data[row]["writer"][process]["uid"] = overlap
                with self.subTest(writer=process, uid=overlap), self.assertRaises(ValueError):
                    shop.verify(data)
            for overlap in ("container-pod1a", "container-pod2b"):
                data = shop_example()
                for row in (shop.RESTARTED, shop.RESUMED):
                    data[row]["writer"][process]["container"] = overlap
                with self.subTest(writer=process, container=overlap), self.assertRaises(ValueError):
                    shop.verify(data)

        data = shop_example()
        for sample in (data[shop.CHANGED], data[shop.RESTARTED]["shop"], data[shop.RESUMED]["shop"]):
            sample["sets"]["pod1a"] = sample["sets"].pop("set2")
            sample["currentSet"] = "pod1a"
        with self.assertRaises(ValueError):
            shop.verify(data)

    def test_scenario_requires_all_named_checks_and_evidence(self):
        results = self.reports()
        for name in gate.SCENARIOS:
            path = results / name / "report.json"
            report = json.loads(path.read_bytes())
            checks = report["checks"]
            for bad in (None, [], checks[:-1], checks[1:] + checks[1:2],
                        [{**checks[0], "check": "different"}, *checks[1:]],
                        [{**checks[0], "passed": False}, *checks[1:]],
                        [{**checks[0], "evidence": {}}, *checks[1:]]):
                path.write_bytes(gate.encoded({**report, "checks": bad}))
                with self.subTest(scenario=name, bad=bad), self.assertRaisesRegex(ValueError, "incomplete"):
                    gate.receipt(results, self.prefix, self.expected, self.context)
            path.write_bytes(gate.encoded(report))

    def test_failed_or_skipped_acceptance_and_wrong_cli(self):
        results = self.reports()
        with self.assertRaisesRegex(ValueError, "different CLI"):
            gate.receipt(results, self.root, self.expected, self.context)
        path = results / "handler-output/report.json"
        report = json.loads(path.read_bytes())
        report["outcome"]["clusterAbsent"] = False
        path.write_bytes(gate.encoded(report))
        with self.assertRaisesRegex(ValueError, "incomplete acceptance"):
            gate.receipt(results, self.prefix, self.expected, self.context)
        path.rename(self.root / "unused.json")
        with self.assertRaises(FileNotFoundError):
            gate.receipt(results, self.prefix, self.expected, self.context)

    def keys(self, name):
        private = self.root / (name + ".pem")
        public = self.root / (name + ".der")
        subprocess.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", private], check=True)
        subprocess.run(["openssl", "pkey", "-in", private, "-pubout", "-outform", "DER",
                        "-out", public], check=True)
        return private, public

    def test_review_requires_the_exact_candidate_and_ten_reports(self):
        reports = self.reports()
        evidence = gate.receipt(reports, self.prefix, self.expected, self.context)
        receipt = self.dist / gate.RECEIPT
        receipt.write_bytes(gate.encoded(evidence))
        for run, attempt in (("1", "2"), ("37", "0"), ("37", "3")):
            with self.subTest(run=run, attempt=attempt), self.assertRaises(ValueError):
                approval.candidate(self.dist, COMMIT, run, attempt, reports)
        report = reports / "handler-output/report.json"
        report.write_bytes(report.read_bytes() + b" ")
        with self.assertRaisesRegex(ValueError, "report mismatch"):
            approval.candidate(self.dist, COMMIT, "37", "2", reports)
        (self.dist / gate.ARCHIVE).write_bytes(b"other")
        with self.assertRaisesRegex(ValueError, "candidate mismatch"):
            approval.candidate(self.dist, COMMIT, "37", "2", reports)

    def test_actual_signing_gate_refuses_mismatched_inputs(self):
        # Exercise the isolated signer's actual pre-credential handoff guard.
        script = textwrap.dedent(WORKFLOW.split("python3 -I - <<'PY'\n", 1)[1].split("\n          PY", 1)[0])
        results = self.reports()
        evidence = gate.receipt(results, self.prefix, self.expected, self.context)
        receipt = self.dist / gate.RECEIPT
        receipt.write_bytes(gate.encoded(evidence))

        subject = approval.candidate(self.dist, COMMIT, "37", "2", results)
        private, public = self.keys("trusted")
        wrong_private, wrong_public = self.keys("other")
        token = approval.approve(subject, private)
        # Simulate reviewed key enrollment in memory. Environment variables
        # alone must never change the signing job's trust root.
        def provision(der):
            enrolled, replaced = re.subn(r'^trusted_approver_der = "[A-Za-z0-9+/=]*"$',
                                         f'trusted_approver_der = "{der}"', script, flags=re.MULTILINE)
            self.assertEqual(replaced, 1)
            return enrolled

        enrolled = provision(base64.b64encode(public.read_bytes()).decode())
        proof = self.dist / "approval.json"

        def check(program=enrolled, **changes):
            env = {**ENV, "STAGE": self.expected, "RECEIPT": gate.sha(receipt),
                   "APPROVAL": token, **changes}
            status = subprocess.run([sys.executable, "-I", "-c", program], capture_output=True,
                                    cwd=self.dist, env=env, timeout=10).returncode
            self.assertEqual(proof.exists(), status == 0)
            return status

        self.assertEqual(check(), 0)
        approval.verify(self.dist, subject, public)
        with self.assertRaises(subprocess.CalledProcessError):
            approval.verify(self.dist, subject, wrong_public)
        with self.assertRaisesRegex(ValueError, "does not cover"):
            approval.verify(self.dist, {**subject, "attempt": "1"}, public)
        content = json.loads(proof.read_bytes())
        content["acceptedAt"] = content["payload"]["expiresAt"]
        proof.write_bytes(gate.encoded(content))
        with self.assertRaisesRegex(ValueError, "not current"):
            approval.verify(self.dist, subject, public)
        proof.unlink()
        for invalid in ("", "invalid", "x" * 300):
            self.assertNotEqual(check(APPROVAL=invalid), 0)
            self.assertNotEqual(check(provision(invalid)), 0)
        alternate = approval.approve(subject, wrong_private)
        substituted = base64.b64encode(wrong_public.read_bytes()).decode()
        self.assertNotEqual(check(APPROVAL=alternate), 0)
        self.assertNotEqual(check(APPROVAL=alternate, APPROVER=substituted,
                                  APSIDES_CLI_APPROVER=substituted), 0)
        self.assertNotEqual(check(provision(""), APPROVAL=alternate, APPROVER=substituted), 0)
        now = int(time.time())
        for issued in (now - 900, now + 60):
            with patch.object(approval.time, "time", return_value=issued):
                signed = approval.approve(subject, private)
            self.assertNotEqual(check(APPROVAL=signed), 0)
        for field, value in (("commit", "b" * 40), ("run", "38"), ("attempt", "3"),
                             ("workflow", "fork"), ("stage", "c" * 64), ("receipt", "d" * 64)):
            renewed = approval.approve({**subject, field: value}, private)
            with self.subTest(field=field):
                self.assertNotEqual(check(APPROVAL=renewed), 0)
        self.assertNotEqual(check(GITHUB_SHA="a" * 40), 0)
        self.assertNotEqual(check(RECEIPT="a" * 64), 0)
        reports = evidence["reports"]
        for bad in ({"stage": "0" * 64}, {"binary": "0" * 64},
                    {"reports": {"handler-output": "0" * 64}},
                    {"reports": {k: v for k, v in reports.items() if k != "reactive-shop"}},
                    {"reports": {**reports, "other": "0" * 64}},
                    {"reports": {**reports, "handler-output": "z" * 64}}):
            receipt.write_bytes(gate.encoded({**evidence, **bad}))
            with self.subTest(bad=bad):
                self.assertNotEqual(check(), 0)
        receipt.write_bytes(gate.encoded(evidence))
        (self.dist / gate.ARCHIVE).write_bytes(b"other")
        self.assertNotEqual(check(), 0)

    def test_relocation_rejects_an_unlisted_file_or_a_link(self):
        artifact = self.root / "compiled"
        directory = artifact / "controller/src/handlers"
        directory.mkdir(parents=True)
        handlers = []
        for index in range(12):
            path = directory / f"{index}.js"
            path.write_text(f"// handler {index}")
            handlers.append({"id": str(index), "bundleSha256": gate.sha(path)})
        (artifact / "ir.json").write_bytes(gate.encoded({"handlers": handlers}))
        manifest = artifact / "manifest.json"
        entries = {k: "sha256:" + v for k, v in relocate.files(artifact).items()}
        manifest.write_bytes(gate.encoded({"files": entries}))
        self.assertEqual(len(relocate.inspect(artifact)), 14)
        extra = directory / "13.js"
        extra.write_text("extra handler")
        with self.assertRaisesRegex(ValueError, "incomplete compiled inventory"):
            relocate.inspect(artifact)
        entries["controller/src/handlers/13.js"] = "sha256:" + gate.sha(extra)
        manifest.write_bytes(gate.encoded({"files": entries}))
        with self.assertRaisesRegex(ValueError, "wrong reactive bundles"):
            relocate.inspect(artifact)
        extra.unlink()
        extra.symlink_to("1.js")
        with self.assertRaisesRegex(ValueError, "link in compiler output"):
            relocate.inspect(artifact)

    def test_relocation_requires_local_runtime_and_contained_dependencies(self):
        root = self.root.resolve() / "compiled"
        paths = [root / "controller/Cargo.toml", root / "controller/workspace/crates/runtime/Cargo.toml",
                 root / "workspace/crates/runtime/Cargo.toml", self.root / "external/Cargo.toml"]
        for path in paths:
            path.parent.mkdir(parents=True)
            path.touch()
        packages = [{"source": None, "manifest_path": str(p)} for p in paths]
        relocate.check_paths({"packages": packages[:2]}, root)
        for invalid in (packages[:1], packages[:3], packages[:2] + packages[3:]):
            with self.assertRaisesRegex(ValueError, "external path dependency"):
                relocate.check_paths({"packages": invalid}, root)

    def test_both_release_builds_check_relocation_before_staging(self):
        self.assertEqual(WORKFLOW.count("run: bash scripts/release/build.sh"), 2)
        first, rebuild = WORKFLOW.split("\n  reproduce:\n")
        rebuild = rebuild.split("\n  acceptance:\n")[0]
        self.assertNotIn("path: rebuild", first)
        self.assertIn("path: rebuild\n", rebuild)
        self.assertIn("working-directory: rebuild\n        run: bash scripts/release/build.sh", rebuild)
        script = (ROOT / "scripts/release/build.sh").read_text()
        check = script.index("python3 scripts/release/relocate.py")
        self.assertLess(script.index("cargo fetch --locked"), check)
        self.assertLess(script.index("python3 scripts/package_cli.py"), check)
        self.assertLess(check, script.index("python3 scripts/release/gate.py stage"))

    def test_real_workflow_comparison_rejects_changed_or_missing_outputs(self):
        script = (ROOT / "scripts/release/build.sh").read_text()
        self.assertIn('sha256sum "$RUNNER_TEMP/controller-target/release/controller"', script)
        self.assertIn('echo "controller=$controller" >> "$GITHUB_OUTPUT"', script)
        self.assertEqual(WORKFLOW.count("controller: ${{ steps.build.outputs.controller }}"), 2)
        self.assertIn("needs.stage.outputs.controller == needs.reproduce.outputs.controller", WORKFLOW)
        rebuild = WORKFLOW.split("\n  reproduce:\n")[1].split("\n  acceptance:\n")[0]
        self.assertIn("EXPECTED_CONTROLLER: ${{ needs.stage.outputs.controller }}", rebuild)
        self.assertIn("REBUILT_CONTROLLER: ${{ steps.build.outputs.controller }}", rebuild)
        comparison = textwrap.dedent(rebuild.split("        run: |\n")[1])
        valid = {"EXPECTED_STAGE": "1" * 64, "REBUILT": "1" * 64,
                 "EXPECTED_CONTROLLER": "a" * 64, "REBUILT_CONTROLLER": "a" * 64}

        def matches(values):
            return subprocess.run(["bash", "-c", comparison], env=values, capture_output=True).returncode == 0

        self.assertTrue(matches(valid))
        for key in valid:
            for bad in ("", "f" * 64):
                self.assertFalse(matches({**valid, key: bad}), key)
        for bad in ("", "c" * 63, "x" * 64):
            self.assertFalse(matches(dict.fromkeys(valid, bad)))

    def test_manual_isolated_signer_and_pinned_actions(self):
        build, sign = WORKFLOW.split("\n  sign:\n")
        self.assertIn("on:\n  workflow_dispatch:", build)
        self.assertNotIn("id-token: write", build)
        self.assertNotIn("contents: write", WORKFLOW)
        self.assertNotIn("actions/checkout", sign)
        self.assertNotIn("scripts/", sign)
        for check in ("environment: cli-release", "needs: [stage, reproduce, acceptance]",
                      "github.event.repository.fork == false", "github.ref_protected == true",
                      "github.ref == 'refs/heads/main'", "github.workflow_sha == github.sha",
                      "--deny-self-hosted-runners", "--source-digest", "--signer-digest"):
            self.assertIn(check, sign)
        self.assertNotIn("vars.APSIDES_CLI_APPROVER", sign)
        for item in ("vars.APSIDES_CLI_APPROVAL", "dist/approval.json",
                     "acceptance.json approval.json; do"):
            self.assertIn(item, sign)
        self.assertLess(sign.index('open("xb")'), sign.index("uses: actions/attest@"))
        for action in re.findall(r"uses: (\S+)", WORKFLOW):
            self.assertRegex(action, r"^[A-Za-z0-9_./-]+@[0-9a-f]{40}$")


if __name__ == "__main__":
    unittest.main()
