"""A synthetic reservation and mocked CLI. No activation or OIDC endpoint is contacted."""
import json
import hashlib
import os
from pathlib import Path
import subprocess
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import launch
from test_ci import environment, PIN, SHA


class Activation(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.store = Path(temp.name).resolve() / "fleet"
        self.install = self.store.parent / "install"
        self.cli = self.install / "bin" / "aps"
        self.cli.parent.mkdir(parents=True)
        self.cli.write_bytes(b"synthetic released executable")
        digest = hashlib.sha256(self.cli.read_bytes()).hexdigest()
        (self.install / "aps.sha256").write_text(digest)
        self.env = dict(environment(), APS_FLEET_CLI_SHA256=digest)
        self.work = self.store / "runs/1201/92/1/shop-prod"
        self.private = self.work / "private"
        self.private.mkdir(mode=0o700, parents=True)
        self.runtime = self.store.parent / "runtime"
        self.token = self.runtime / "1201/92/1/shop-prod/subject.jwt"
        self.token.parent.mkdir(mode=0o700, parents=True)
        self.context = self.work / "context.json"
        (self.store / "inventory.db").touch()
        self.paths = {"activationPermit": "permit-1", "idTokenFile": str(self.token)}
        for key in launch.PATHS:
            path = self.work / {"identityPolicy": "identity.json", "ticket": "ticket.json"}.get(key, key)
            if key in {"release", "snapshots"}:
                path.mkdir()
            else:
                path.touch()
            self.paths[key] = str(path)
        self.context.write_text(json.dumps(self.paths))
        self.audience = "urn:apsides:p1:shop-prod:shop:prod:deploy"
        self.policy = {
            "issuer": "https://token.actions.githubusercontent.com",
            "target": "shop-prod", "purpose": "deploy", "environment": "production",
            "repository": "example/shop", "repositoryId": "1201", "repositoryOwnerId": "44",
            "gitRef": "refs/heads/main", "eventName": "push", "sha": SHA,
            "workflowRef": self.env["GITHUB_WORKFLOW_REF"], "workflowSha": SHA,
            "actor": "operator", "actorId": "12", "runnerEnvironment": "self-hosted",
            "jobWorkflowRef": f"example/platform/.github/workflows/fleet-deploy.yml@{PIN}",
            "jobWorkflowSha": PIN, "audience": self.audience, "namespace": "prod",
            "clusterBinding": "p1", "domain": "shop",
        }
        Path(self.paths["identityPolicy"]).write_text(json.dumps(self.policy))
        self.subject = {
            "target": "shop-prod", "revision": 7, "candidateDigest": "candidate",
            "inputDigest": "inputs", "release": {"generation": "g2", "releaseDigest": "release"},
        }
        self.ticket = {"subject": self.subject, "executor": "github-92-1"}
        Path(self.paths["ticket"]).write_text(json.dumps(self.ticket))
        self.pending = {
            "pending": self.ticket, "approval": {"subject": self.subject, "issuedAt": 900, "expiresAt": 1020},
        }
        self.result = {
            "ticket": self.ticket, "requiresIndependentReceipt": True, "schemaVersion": "apsides.dev/fleet-attempt/v1",
            "actor": {"runId": "92", "runAttempt": "1"},
            "outcome": {"releaseDigest": "release", "status": "committed"},
        }
        self.committed = {
            "committed": {"ticket": self.ticket, "generation": "g2", "artifactDigest": "release",
                          "observedAt": 994},
            "health": {"subject": self.subject, "healthy": True, "observedGeneration": "g2",
                       "observedInput": "inputs", "observedCandidate": "candidate",
                       "observedAt": 999, "expiresAt": 1010, "tlsValidUntil": 1050},
        }
        self.audit = {"anchored": True, "replayed": True, "head": "witness-2"}
        self.assessment = {"evidenceDigest": "sha256:" + "c" * 64, "holds": [], "validUntil": 1020,
                           "ticketDigest": launch.ticket_digest(self.ticket)}
        self.retention = "sha256:" + "a" * 64
        self.result["retentionDigest"] = self.retention
        self.authorization_end = 1020
        self.result["placement"] = self.assessment.copy()
        self.commands = []
        self.failure = False
        self.enterContext(patch.multiple(launch, STORE=self.store, RUNTIME=self.runtime,
                                         INSTALL=self.install, ADMIN_UID=os.geteuid()))
        self.clock = self.enterContext(patch.object(launch.time, "time", return_value=1000))
        self.sleep = self.enterContext(patch.object(launch.time, "sleep"))
        self.oidc = self.enterContext(patch.object(launch, "oidc", return_value=b"synthetic.id.token"))
        self.enterContext(patch.object(launch.subprocess, "run", side_effect=self.command))

    def command(self, args, **opts):
        self.assertEqual(args[:2], [str(self.cli), "fleet"])
        command = args[2]
        self.commands.append(command)
        self.assertEqual(set(opts["env"]), {"PATH", "HOME", "TMPDIR", "APSIDES_INVENTORY_DATABASE"})
        self.assertEqual(opts["env"]["APSIDES_INVENTORY_DATABASE"], str(self.store / "inventory.db"))
        self.assertEqual(opts["stderr"], subprocess.DEVNULL)
        self.assertEqual(opts["stdin"], subprocess.DEVNULL)
        if command == "preflight":
            self.assertFalse(self.token.exists())
            self.assertEqual(args[3:], ["--context", str(self.context)])
            result = {"assessment": self.assessment, "validUntil": self.authorization_end,
                      "retentionDigest": self.retention}
        elif command == "deploy":
            self.assertEqual(args[3:], ["--context", str(self.context), "--placement-digest",
                                        self.assessment["evidenceDigest"], "--retention-digest", self.retention])
            self.assertEqual(self.token.read_bytes(), b"synthetic.id.token")
            self.assertEqual(self.token.stat().st_mode & 0o777, 0o600)
            if self.failure:
                raise subprocess.TimeoutExpired(args, 300)
            result = self.result
        else:
            self.assertFalse(self.token.exists())
            self.assertEqual(args[3:], ["--policy", self.paths["wavePolicy"],
                                        "--database", self.paths["waveDatabase"]])
            if command == "waves":
                initial = "deploy" not in self.commands
                result = {"anchored": True, "revision": 7, "head": "witness-1" if initial else "witness-2",
                          "verified": [] if initial else ["shop-prod"],
                          "progress": {"shop-prod": self.pending if initial else self.committed}}
            else:
                self.assertEqual(command, "audit-waves")
                result = self.audit
        return SimpleNamespace(stdout=json.dumps(result).encode())

    def test_success_and_duplicate_attempt(self):
        launch.deploy(self.env)
        self.oidc.assert_called_once()
        self.assertEqual(self.oidc.call_args.args[:2], (self.env, self.audience))
        self.assertEqual(self.commands, ["waves", "preflight", "deploy", "waves", "audit-waves", "waves"])
        self.assertEqual(json.loads((self.private / "attempt.json").read_text()), self.result)
        with self.assertRaises(ValueError):
            launch.deploy(self.env)
        self.assertEqual(self.commands.count("deploy"), 1)

    def test_held_or_expired_placement_cannot_request_oidc(self):
        for field, invalid in (("holds", ["insufficient-zones"]), ("validUntil", 1000),
                               ("ticketDigest", "unrelated"), ("evidenceDigest", "unbound")):
            with self.subTest(field=field), patch.dict(self.assessment, {field: invalid}):
                with self.assertRaises(ValueError):
                    launch.deploy(self.env)
                self.oidc.assert_not_called()
                self.assertFalse((self.private / "started").exists())

    def expire_during_marker_write(self):
        original = launch.private_write

        def delayed(path, data):
            original(path, data)
            self.clock.return_value = 1001

        with patch.object(launch, "private_write", delayed), self.assertRaises(ValueError):
            launch.deploy(self.env)
        self.oidc.assert_not_called()
        self.assertEqual(self.commands, ["waves", "preflight"])
        self.assertTrue((self.private / "started").is_file())
        self.assertFalse(self.token.exists())

    def test_marker_write_outlasts_placement(self):
        self.assessment["validUntil"] = 1001
        self.expire_during_marker_write()

    def test_marker_write_outlasts_permit(self):
        self.authorization_end = 1001
        self.expire_during_marker_write()

    def test_marker_write_outlasts_production_approval(self):
        self.pending["approval"]["expiresAt"] = 1001
        self.expire_during_marker_write()

    def test_incomplete_retention_cannot_request_oidc(self):
        self.retention = "unknown"
        with self.assertRaises(ValueError):
            launch.deploy(self.env)
        self.oidc.assert_not_called()
        self.assertNotIn("deploy", self.commands)

    def test_mismatched_retention_receipt_cannot_advance(self):
        self.result["retentionDigest"] = "sha256:" + "b" * 64
        with self.assertRaises(ValueError):
            launch.deploy(self.env)
        self.assertFalse(self.token.exists())
        self.assertNotIn("audit-waves", self.commands)

    def test_mismatched_placement_receipt_cannot_advance(self):
        self.result["placement"]["validUntil"] += 1
        with self.assertRaises(ValueError):
            launch.deploy(self.env)
        self.assertFalse(self.token.exists())
        self.assertNotIn("audit-waves", self.commands)

    def test_opt_in_binding_and_untrusted_paths(self):
        for key, bad in (
            ("APS_FLEET_ENABLED", ""), ("APS_FLEET_ENABLED", "enabled-staging"),
            ("APS_FLEET_TARGET", "../../other"), ("GITHUB_RUN_ATTEMPT", "../2"),
            ("GITHUB_ACTOR", "changed"), ("GITHUB_REPOSITORY_OWNER_ID", "45"),
            ("GITHUB_SHA", "f" * 40), ("RUNNER_ENVIRONMENT", "github-hosted"),
            ("APS_FLEET_CLI_SHA256", "d" * 64),
        ):
            with self.subTest(key=key), self.assertRaises(ValueError):
                launch.deploy({**self.env, key: bad})
        for key, bad in (("clusterCa", self.work / "release" / "ca"), ("idTokenFile", self.work / "wrong")):
            bad.touch()
            self.context.write_text(json.dumps({**self.paths, key: str(bad)}))
            with self.assertRaises(ValueError):
                launch.deploy(self.env)
        self.assertEqual(self.commands, [])
        self.oidc.assert_not_called()

    def test_tampered_release_cli_or_writable_installation(self):
        self.cli.chmod(0o777)
        with self.assertRaises(ValueError):
            launch.deploy(self.env)
        self.cli.chmod(0o755)
        self.cli.write_bytes(b"different executable")
        with self.assertRaises(ValueError):
            launch.deploy(self.env)
        self.oidc.assert_not_called()

    def test_stale_token_and_exposed_scratch_fail_closed(self):
        self.token.write_bytes(b"stale")
        with self.assertRaises(ValueError):
            launch.deploy(self.env)
        self.assertEqual(self.token.read_bytes(), b"stale")
        self.token.unlink()
        self.token.parent.chmod(0o755)
        with self.assertRaises(ValueError):
            launch.deploy(self.env)
        self.oidc.assert_not_called()

    def test_identity_or_approval_mismatch_precedes_token_request(self):
        for key, bad in (("purpose", "retire"), ("workflowSha", PIN), ("jobWorkflowSha", "main"),
                         ("audience", "urn:other"), ("environment", "staging")):
            Path(self.paths["identityPolicy"]).write_text(json.dumps({**self.policy, key: bad}))
            with self.assertRaises(ValueError):
                launch.deploy(self.env)
        Path(self.paths["identityPolicy"]).write_text(json.dumps(self.policy))
        self.pending["approval"]["expiresAt"] = 1000
        with self.assertRaises(ValueError):
            launch.deploy(self.env)
        self.pending["pending"] = {"executor": "other"}
        with self.assertRaises(ValueError):
            launch.deploy(self.env)
        self.oidc.assert_not_called()

    def test_interruption_keeps_marker_removes_token_and_prevents_retry(self):
        self.failure = True
        with self.assertRaises(subprocess.TimeoutExpired):
            launch.deploy(self.env)
        self.assertFalse(self.token.exists())
        self.assertTrue((self.private / "started").is_file())
        with self.assertRaises(ValueError):
            launch.deploy(self.env)
        self.assertEqual(self.commands.count("deploy"), 1)

    def test_success_without_a_receipt_cannot_progress(self):
        self.committed = {}
        with self.assertRaises(TimeoutError):
            launch.deploy(self.env)
        self.assertEqual(self.commands.count("deploy"), 1)
        self.assertNotIn("audit-waves", self.commands)
        self.assertTrue((self.private / "attempt.json").is_file())

    def test_wrong_release_or_stale_observation_is_rejected(self):
        for field, changes in (
            ("committed", {"ticket": {}}), ("committed", {"generation": "old"}),
            ("committed", {"artifactDigest": "wrong"}), ("health", {"observedCandidate": "peer"}),
            ("health", {"observedInput": "stale"}), ("health", {"healthy": False}),
            ("health", {"observedAt": 993}), ("health", {"expiresAt": 1000}),
            ("health", {"tlsValidUntil": 999}),
        ):
            data = {**self.committed, field: {**self.committed[field], **changes}}
            status = {"anchored": True, "revision": 7, "verified": ["shop-prod"], "progress": {"shop-prod": data}}
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                launch.observed(status, self.ticket, 1000)
            status["anchored"] = False
            self.assertFalse(launch.observed(status, self.ticket, 1000))

    def test_negative_or_misdirected_probe_never_finishes_the_job(self):
        for patch in ({"hostname": "peer.invalid"}, {"observedProfile": "wrong"}, {}):
            data = {**self.committed, "health": {**self.committed["health"], **patch}}
            status = {"anchored": True, "revision": 7, "verified": [], "progress": {"shop-prod": data}}
            with self.subTest(patch=patch), self.assertRaises(ValueError):
                launch.observed(status, self.ticket, 1000)

    def test_audit_head_must_match_the_observed_receipt(self):
        self.audit["head"] = "witness-1"
        with self.assertRaises(ValueError):
            launch.deploy(self.env)
        self.assertEqual(self.commands.count("deploy"), 1)
