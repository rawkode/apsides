"""Offline contract tests. Only the unprivileged caller filter runs in Bash."""
import hashlib
from http.client import HTTPMessage
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch
from urllib.parse import parse_qs, urlsplit

import yaml

import launch


ROOT = Path(__file__).resolve().parents[3]
WORKFLOW = ROOT / ".github/workflows/fleet-deploy.yml"
JOBS = yaml.load(WORKFLOW.read_text(), Loader=yaml.BaseLoader)["jobs"]
CALLER = JOBS["caller"]["steps"][0]
LAUNCH = JOBS["deploy"]["steps"][0]
SHA = "a" * 40
PIN = "b" * 40


def environment():
    return {
        "GITHUB_REPOSITORY": "example/shop", "GITHUB_REPOSITORY_ID": "1201",
        "GITHUB_REPOSITORY_OWNER_ID": "44", "GITHUB_ACTOR": "operator", "GITHUB_ACTOR_ID": "12",
        "GITHUB_WORKFLOW_REF": "example/shop/.github/workflows/rollout.yml@refs/heads/main",
        "GITHUB_WORKFLOW_SHA": SHA, "GITHUB_SHA": SHA, "GITHUB_REF": "refs/heads/main",
        "GITHUB_REF_PROTECTED": "true", "GITHUB_EVENT_NAME": "push",
        "RUNNER_ENVIRONMENT": "self-hosted", "GITHUB_RUN_ID": "92", "GITHUB_RUN_ATTEMPT": "1",
        "APS_FLEET_TARGET": "shop-prod", "APS_FLEET_STAGE": "production",
        "APS_FLEET_ENABLED": "enabled-production",
        "ACTIONS_ID_TOKEN_REQUEST_URL": "https://token.actions.githubusercontent.com/job/idtoken?api-version=2.0",
        "ACTIONS_ID_TOKEN_REQUEST_TOKEN": "job-private-marker",
        "KUBECONFIG": "/never/forward", "HTTPS_PROXY": "https://never.invalid",
    }


class Workflow(unittest.TestCase):
    def test_reusable_only_and_minimal_permissions(self):
        spec = yaml.load(WORKFLOW.read_text(), Loader=yaml.BaseLoader)
        self.assertEqual(set(spec["on"]), {"workflow_call"})
        self.assertEqual(set(spec["on"]["workflow_call"]["inputs"]), {"stage", "target"})
        self.assertEqual(spec["permissions"], {})
        self.assertEqual(set(JOBS), {"caller", "deploy"})
        self.assertEqual(JOBS["caller"]["runs-on"], "ubuntu-24.04")
        self.assertEqual(JOBS["deploy"]["needs"], "caller")
        self.assertEqual(JOBS["deploy"]["permissions"], {"id-token": "write"})
        self.assertEqual(JOBS["deploy"]["runs-on"]["group"], "apsides-protected-fleet")
        self.assertEqual(JOBS["deploy"]["environment"]["name"], "${{ inputs.stage }}")
        self.assertEqual(LAUNCH["shell"], "/usr/bin/python3 -I -B {0}")
        for job in JOBS.values():
            self.assertEqual(len(job["steps"]), 1)
            self.assertNotIn("uses", job["steps"][0])
            self.assertNotIn("${{", job["steps"][0]["run"])
        self.assertNotIn("secrets.", WORKFLOW.read_text())
        pin = hashlib.sha256(Path(launch.__file__).read_bytes()).hexdigest()
        self.assertIn(f'pin = "{pin}"', LAUNCH["run"])
        compile(LAUNCH["run"], "<launcher check>", "exec")

    def test_cli_context_fields_match_the_rust_invocation(self):
        source = (ROOT / "crates/cli/src/commands/fleet/activation.rs").read_text()
        body = source.split("struct Invocation {", 1)[1].split("}", 1)[0]
        fields = {re.sub(r"_([a-z])", lambda m: m[1].upper(), field)
                  for field in re.findall(r"\s+([a-z_]+):", body)}
        self.assertEqual(fields, launch.PATHS | {"activationPermit", "idTokenFile"})

    def test_actual_unprivileged_filter(self):
        env = dict(environment(), CALLER_ID="1201", TARGET="shop-prod", STAGE="production", IS_FORK="false")

        def status(**changes):
            return subprocess.run(["/bin/bash", "--noprofile", "--norc", "-c", CALLER["run"]],
                                  env={**env, **changes}, timeout=2).returncode

        self.assertEqual(status(), 0)
        for key, invalid in (
            ("CALLER_ID", ""), ("CALLER_ID", "1202"), ("IS_FORK", "true"),
            ("GITHUB_EVENT_NAME", "pull_request_target"), ("GITHUB_EVENT_NAME", "workflow_dispatch"),
            ("GITHUB_REF_PROTECTED", "false"), ("GITHUB_REF", "refs/heads/other"),
            ("GITHUB_WORKFLOW_REF", "example/shop/.github/workflows/release.yml@refs/heads/main"),
            ("GITHUB_WORKFLOW_SHA", "c" * 40), ("TARGET", "a.b"), ("TARGET", "../escape"),
            ("STAGE", "Production"), ("STAGE", "staging; exit 0"),
        ):
            with self.subTest(key=key):
                self.assertNotEqual(status(**{key: invalid}), 0)

    @patch.object(launch.http.client, "HTTPSConnection")
    def test_oidc_scope_and_no_redirect_or_second_attempt(self, connect):
        env = environment()
        channel = connect.return_value
        reply = channel.getresponse.return_value
        reply.headers = HTTPMessage()
        reply.headers["Content-Type"] = "application/json"
        reply.status = 200
        reply.read.return_value = b'{"value":"a.b.c"}'
        audience = "urn:apsides:p1:shop-prod:shop:prod:deploy"
        self.assertEqual(launch.oidc(env, audience, (0, 10**12, 10**12)), b"a.b.c")
        connect.assert_called_once_with("token.actions.githubusercontent.com", timeout=10)
        method, target = channel.request.call_args.args
        self.assertEqual(method, "GET")
        self.assertEqual(parse_qs(urlsplit(target).query), {"api-version": ["2.0"], "audience": [audience]})
        self.assertNotIn("job-private-marker", target)
        self.assertEqual(channel.request.call_args.kwargs["headers"]["Authorization"], "Bearer job-private-marker")
        reply.status = 307
        with self.assertRaises(ValueError):
            launch.oidc(env, audience, (0, 10**12, 10**12))
        self.assertEqual(channel.request.call_count, 2)
        reply.status = 200
        for body in (b'{"value":"a.b.c","value":"x.y.z"}', b"*" * 65537, b'{"value":"a.b.c\\n"}'):
            reply.read.return_value = body
            with self.assertRaises(ValueError):
                launch.oidc(env, audience, (0, 10**12, 10**12))

    @patch.object(launch.http.client, "HTTPSConnection")
    def test_tls_delay_precedes_job_credential_exposure(self, connect):
        with patch.object(launch.time, "time", return_value=41), self.assertRaises(ValueError):
            launch.oidc(environment(), "audience", (40, 41, 10**12))
        connect.return_value.connect.assert_called_once_with()
        connect.return_value.request.assert_not_called()
        connect.return_value.close.assert_called_once_with()

    @patch.object(launch.http.client, "HTTPSConnection")
    def test_bad_endpoints_do_not_receive_job_credentials(self, connect):
        for url in ("http://token.actions.githubusercontent.com/path", "https://other.invalid/path",
                    "https://token.actions.githubusercontent.com/path?%61udience=changed",
                    "https://user@token.actions.githubusercontent.com/path"):
            env = dict(environment(), ACTIONS_ID_TOKEN_REQUEST_URL=url)
            with self.assertRaises(ValueError):
                launch.oidc(env, "audience", (0, 10**12, 10**12))
        connect.assert_not_called()
