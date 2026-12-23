"""Call the runtime's test-only loopback client with a scoped inline identity."""

import base64
import json
import os
from pathlib import Path
import socket
import subprocess
from typing import NamedTuple


class Plan(NamedTuple):
    ir: dict
    digest: str


def build():
    """Build before starting either API, without guessing Cargo's output path."""
    result = subprocess.run(
        ["cargo", "test", "--locked", "-p", "runtime", "--lib", "--no-run",
         "--message-format=json-render-diagnostics"],
        cwd=Path(__file__).resolve().parents[2], check=True, text=True, stdout=subprocess.PIPE)
    artifacts = (json.loads(line) for line in result.stdout.splitlines())
    [binary] = [item["executable"] for item in artifacts if item["reason"] == "compiler-artifact"
                and item["target"]["name"] == "runtime" and item["profile"]["test"] and item["executable"]]
    return Path(binary)


def identity(obj):
    return obj["apiVersion"], obj["kind"], obj["metadata"].get("namespace"), obj["metadata"]["name"]


def apply(binary, api, user, plan, objects):
    """The test consumes only verified IR. The resource list chooses order."""
    if not objects:
        return
    by_key = {identity(r["desired"]): r for r in plan.ir["resources"]}
    selected = [by_key[identity(o)] for o in objects]
    if [r["desired"] for r in selected] != objects:
        raise ValueError("objects differ from the reviewed IR")
    lines = invoke(binary, api, user, plan, [r["id"] for r in selected])
    if f"applied {len(selected)} resources at {plan.digest}" not in lines:
        raise RuntimeError("runtime did not confirm the complete application")


def reconcile(binary, api, user, plan, *, unavailable=False):
    prefix = f"reconciled {plan.digest} "
    lines = invoke(binary, api, user, plan, None, unavailable=unavailable)
    [report] = [line.removeprefix(prefix) for line in lines if line.startswith(prefix)]
    return json.loads(report)


def invoke(binary, api, user, plan, ids, *, unavailable=False):
    if user != plan.ir["domain"]["id"]:
        raise ValueError("wrong controller identity")
    config = json.loads(api.kubeconfig(user).read_text())
    cluster = config["clusters"][0]["cluster"]
    if Path(cluster.pop("certificate-authority")) != api.ca or cluster["server"] != api.endpoint:
        raise ValueError("expected the private test API and its inline CA")
    cluster["certificate-authority-data"] = base64.b64encode(api.ca.read_bytes()).decode("ascii")
    message = {"kubeconfig": config, "ir": plan.ir, "irDigest": plan.digest, "resources": ids}
    if unavailable:
        # A port held open but never listening gives the controller an
        # actual connection refusal. No outside server receives the identity.
        with socket.socket() as closed:
            closed.bind(("127.0.0.1", 0))
            cluster["server"] = f"https://127.0.0.1:{closed.getsockname()[1]}"
            return execute(binary, message)
    return execute(binary, message)


def execute(binary, message):
    # The short-lived token travels only over stdin. The runtime separately
    # rejects proxy settings, non-loopback addresses and external auth.
    result = subprocess.run([binary, "--ignored", "--exact", "gitops::apply", "--nocapture"],
                            check=True, input=json.dumps(message), text=True, timeout=600,
                            stdout=subprocess.PIPE, env={"KUBECONFIG": os.devnull})
    return result.stdout.splitlines()
