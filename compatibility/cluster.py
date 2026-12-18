"""Restricted test driver for the acceptance suite's private kind cluster."""
import json
import re
import selectors
import subprocess
import time
from contextlib import contextmanager
from http.client import HTTPConnection
from pathlib import Path

from git_fixture import REPO
from lab import Hold, canonical, documents, require, run
from pins import IMAGES, KUBE, pinned

GIT_URL = "http://review.compat.svc.cluster.local:8080/review.git"


def until(check, reason, seconds=300):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        value = check()
        if value:
            return value
        time.sleep(3)
    raise Hold(reason)


class Cluster:
    def __init__(self, lab, kubeconfig, cluster):
        require(cluster.startswith("aps-acc-") and kubeconfig.is_file(), "not an acceptance cluster")
        self.lab = lab
        self.prefix = [lab.kubectl, "--kubeconfig", kubeconfig, "--context", f"kind-{cluster}"]
        nodes = json.loads(self.k("get", "nodes", "-ojson"))["items"]
        require(len(nodes) == 1 and nodes[0]["metadata"]["name"] == cluster + "-control-plane"
                and nodes[0]["status"]["nodeInfo"]["kubeletVersion"] == "v" + KUBE,
                "wrong node or Kubernetes version")

    def k(self, *args, data=b"", timeout=90):
        return run([*self.prefix, "--request-timeout=60s", *args], data, self.lab.env, timeout)

    def apply(self, *docs, ns=None):
        options = ["-n", ns] if ns else []
        self.k("apply", "--server-side", "--field-manager=compat-lab", *options,
               "-f", "-", data=b"\n---\n".join(canonical(x).encode() for x in docs), timeout=240)

    def get(self, namespace, resource):
        raw = self.k("-n", namespace, "get", resource, "--show-managed-fields", "-ojson", "--ignore-not-found")
        return json.loads(raw) if raw else {}

    def patch(self, namespace, resource, patch):
        self.k("-n", namespace, "patch", resource, "--type=merge", "-p", canonical(patch))

    def rollout(self, ns, resource):
        self.k("-n", ns, "rollout", "status", resource, "--timeout=300s", "--request-timeout=310s", timeout=330)

    def install(self, name):
        if name == "argocd":
            self.k("create", "namespace", name)
        self.apply(*install_documents(self.lab, name), ns=name if name == "argocd" else None)
        for ns, resource in {
            "argocd": [("argocd", "deploy/argocd-repo-server"),
                       ("argocd", "statefulset/argocd-application-controller")],
            "flux": [("flux-system", f"deploy/{part}-controller") for part in ("source", "kustomize", "helm")],
            "envoy": [("envoy-gateway-system", "deploy/envoy-gateway")],
        }[name]:
            self.rollout(ns, resource)

    @contextmanager
    def forward(self, ns, resource, port):
        process = subprocess.Popen([*self.prefix, "-n", ns, "port-forward", "--address=127.0.0.1",
                                    resource, f":{port}"], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                   env=self.lab.env)
        try:
            with selectors.DefaultSelector() as selector:
                selector.register(process.stdout, selectors.EVENT_READ)
                require(selector.select(30), "port-forward deadline")
                match = re.match(rb"Forwarding from 127.0.0.1:(\d+)", process.stdout.readline())
                require(match, "port-forward failed")
                yield int(match[1])
        finally:
            process.kill()
            process.wait()
            process.stdout.close()


def request(port, host, path, body=None):
    client = HTTPConnection("127.0.0.1", port, timeout=10)
    try:
        client.request("GET" if body is None else "POST", path, body, headers={"Host": host})
        response = client.getresponse()
        require(200 <= response.status < 300, "application returned error")
        return response.read(1024 * 1024)
    finally:
        client.close()


def install_documents(lab, name):
    blob = (lab.root / f"{name}.yaml").read_text()
    # Include images inside Envoy's embedded controller configuration too.
    for tag in ("docker.io/envoyproxy/ratelimit:ff287602", "envoyproxy/gateway:v1.8.1"):
        blob = blob.replace(f"image: {tag}\n", f"image: {pinned(tag)}\n")
    docs = documents(blob)
    for obj in docs:
        if obj["kind"] in ("Deployment", "StatefulSet", "Job"):
            spec = obj["spec"]["template"]["spec"]
            for container in spec["containers"] + spec.get("initContainers", []):
                tag = container["image"].split("@")[0]
                require(tag in IMAGES, "unlocked controller image")
                container["image"] = pinned(tag)
    return docs


def git_pod():
    return {
        "apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": "review", "namespace": "compat", "labels": {"app": "review"}},
        "spec": {
            "automountServiceAccountToken": False,
            "securityContext": {"runAsUser": 1000, "runAsNonRoot": True, "fsGroup": 1000,
                                "seccompProfile": {"type": "RuntimeDefault"}},
            "containers": [{
                "name": "repo", "image": pinned("docker.io/library/python:3.12.13-bookworm"),
                "command": ["python3", "-c", Path(__file__).with_name("git_fixture.py").read_text()],
                "securityContext": {"allowPrivilegeEscalation": False, "capabilities": {"drop": ["ALL"]},
                                    "readOnlyRootFilesystem": True},
                "volumeMounts": [{"name": "repo", "mountPath": "/tmp"}],
                "readinessProbe": {"tcpSocket": {"port": 8080}},
            }],
            "volumes": [{"name": "repo", "emptyDir": {}}],
        },
    }


def fast_import(files, parent):
    """A complete snapshot. No shell, user filenames, external push or force."""
    require(files and (not parent or re.fullmatch("[0-9a-f]{40}", parent)), "invalid parent or tree")
    chunks = [b"commit refs/heads/main\ncommitter Lab <lab@example.test> 1700000000 +0000\ndata 6\nreview\n"]
    if parent:
        chunks.append(f"from {parent}\n".encode())
    chunks.append(b"deleteall\n")
    for path, data in sorted(files.items()):
        require(re.fullmatch(r"[.a-zA-Z0-9_/-]+", path) and ".." not in path and not path.startswith("/"),
                "invalid git fixture path")
        chunks.extend([f"M 100644 inline {path}\ndata {len(data)}\n".encode(), data, b"\n"])
    return b"".join(chunks) + b"\ndone\n"


class ReviewGit:
    def __init__(self, cluster):
        self.cluster = cluster
        cluster.k("create", "namespace", "compat")
        cluster.apply(git_pod(), {
            "apiVersion": "v1", "kind": "Service",
            "metadata": {"name": "review", "namespace": "compat"},
            "spec": {"selector": {"app": "review"}, "ports": [{"port": 8080}]},
        })
        cluster.k("-n", "compat", "wait", "--for=condition=Ready", "pod/review",
                  "--timeout=300s", "--request-timeout=310s", timeout=330)
        self.cmd = ["-n", "compat", "exec", "-i", "review", "--", "git", "--git-dir=" + REPO]
        self.commit = ""

    def head(self):
        return self.cluster.k(*self.cmd, "rev-parse", "refs/heads/main").decode().strip()

    def publish(self, files):
        if self.commit:
            require(self.head() == self.commit, "review base changed")
        self.cluster.k(*self.cmd, "fast-import", "--quiet", data=fast_import(files, self.commit))
        result = self.head()
        require(re.fullmatch("[0-9a-f]{40}", result) and result != self.commit, "missing Git revision")
        if self.commit:
            require(self.cluster.k(*self.cmd, "rev-parse", result + "^").decode().strip() == self.commit,
                    "wrong Git predecessor")
        self.commit = result
        return result


def config_delivery(c):
    """B7 and B8. Observe three consumption modes and retain rollback config by identity."""
    def config(name, value):
        return {"apiVersion": "v1", "kind": "ConfigMap",
                "metadata": {"name": name, "namespace": "compat"}, "data": {"version": value}}

    def reader(name, cm, failing=False):
        read = {
            "name": "reader", "image": pinned("docker.io/library/python:3.12.13-bookworm"),
            "command": ["python3", "-c", "raise SystemExit(1)" if failing else "import time;time.sleep(1200)"],
            "securityContext": {"allowPrivilegeEscalation": False, "capabilities": {"drop": ["ALL"]}},
            "env": [{"name": "VERSION", "valueFrom": {"configMapKeyRef": {"name": cm, "key": "version"}}}],
            "volumeMounts": [{"name": "settings", "mountPath": "/settings"},
                             {"name": "settings", "mountPath": "/tmp/snapshot", "subPath": "version"}],
        }
        c.apply({"apiVersion": "v1", "kind": "Pod", "metadata": {"name": name, "namespace": "compat"},
                 "spec": {"restartPolicy": "Never", "automountServiceAccountToken": False,
                          "securityContext": {"runAsUser": 1000, "runAsNonRoot": True,
                                              "seccompProfile": {"type": "RuntimeDefault"}},
                          "containers": [read], "volumes": [{"name": "settings", "configMap": {"name": cm}}]}})
        if failing:
            until(lambda: c.get("compat", "pod/" + name).get("status", {}).get("phase") == "Failed",
                  "expected candidate failure")
        else:
            c.k("-n", "compat", "wait", "--for=condition=Ready", "pod/" + name,
                "--timeout=120s", "--request-timeout=130s", timeout=150)

    def versions(name):
        program = ("import os,pathlib; print(os.environ['VERSION'],"
                   "pathlib.Path('/settings/version').read_text(),pathlib.Path('/tmp/snapshot').read_text())")
        return c.k("-n", "compat", "exec", name, "--", "python3", "-c", program).decode().split()

    c.apply(config("settings", "old"), config("rollback", "old"))
    original = c.get("compat", "cm/rollback")["metadata"]["uid"]
    reader("reader", "settings")
    reader("stable", "rollback")
    require(versions("reader") == ["old"] * 3 and versions("stable") == ["old"] * 3, "bad initial config")
    c.apply(config("settings", "new"))
    until(lambda: versions("reader") == ["old", "new", "old"], "B7 consumption mismatch")
    reader("replacement", "settings")
    require(versions("replacement") == ["new"] * 3, "B7 replacement config stale")
    reader("candidate", "settings", failing=True)
    c.k("-n", "compat", "delete", "pod/stable", "--wait=true")
    reader("stable", "rollback")
    require(c.get("compat", "cm/rollback")["metadata"]["uid"] == original and
            versions("stable") == ["old"] * 3, "B8 rollback dependency lost")
    return {"B7": "env and subPath stale until replacement, volume updated",
            "B8": "recreated stable pod read retained config after failed candidate"}
