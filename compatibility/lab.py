"""Shared, pinned renderers for offline and disposable-cluster experiments."""
import hashlib
import io
import json
import os
import re
import shutil
import subprocess
import tarfile
from contextlib import contextmanager
from pathlib import Path
from tempfile import TemporaryDirectory

import yaml

from fetch import verify
from pins import ARGO, FLUX, KUBE, LIVE, OFFLINE, PODINFO, TENANTS, pinned


class Hold(Exception):
    """Use only constant diagnostic codes and trusted paths, never tool payloads."""


def require(condition, message):
    if not condition:
        raise Hold(message)


def verified(tool, sha):
    path = shutil.which(tool)
    require(path and hashlib.sha256(Path(path).read_bytes()).hexdigest() == sha, "missing or unpinned " + tool)
    return path


def canonical(value):
    return json.dumps(value, ensure_ascii=True, allow_nan=False, separators=(",", ":"), sort_keys=True)


def digest(value):
    return hashlib.sha256(canonical(value).encode()).hexdigest()


class Loader(yaml.CSafeLoader):
    def construct_scalar(self, node):
        # PyYAML and Kubernetes disagree on some YAML 1.1 scalar forms.
        # Accept the shared unambiguous subset. Quoted strings retain their bytes.
        if not node.style:
            value = node.value
            tag = node.tag.removeprefix("tag:yaml.org,2002:")
            if tag in {"int", "float"}:
                require(re.fullmatch(r"-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?", value),
                        "ambiguous numeric scalar")
            elif tag == "str":
                require(value.lower() not in {"y", "n"} and
                        not re.fullmatch(r"[+-]?(?:[0-9][0-9_]*\.?[0-9_]*[eE][+-]?[0-9]+|0[oO]?[0-9_]+)", value),
                        "ambiguous plain scalar")
            elif tag == "timestamp":
                raise Hold("ambiguous date scalar")
        return super().construct_scalar(node)

    def construct_mapping(self, node, deep=False):
        result = super().construct_mapping(node, deep=deep)
        require(len(result) == len(node.value), "duplicate YAML key")
        require(all(isinstance(key, str) for key in result), "non-string YAML key")
        return result


def documents(raw):
    try:
        docs = [doc for doc in yaml.load_all(raw, Loader=Loader) if doc is not None]
        require(docs and all(isinstance(doc, dict) for doc in docs), "empty or invalid manifest")
        return docs
    except yaml.YAMLError:
        raise Hold("invalid YAML") from None


def select(docs, kind, name=None):
    hits = [doc for doc in docs if doc["kind"] == kind and
            (name is None or doc["metadata"]["name"] == name)]
    require(len(hits) == 1, f"expected one {kind}")
    return hits[0]


def run(cmd, data=b"", env=None, timeout=90):
    name = Path(cmd[0]).name
    if len(cmd) > 1 and cmd[1] in ("import", "compile", "render"):
        name += " " + cmd[1]
    try:
        return subprocess.run(cmd, env=env, input=data, capture_output=True, timeout=timeout, check=True).stdout
    # Tool diagnostics and argument values can echo Secret material.
    except subprocess.TimeoutExpired:
        raise Hold(f"{name} timed out after {timeout}s") from None
    except subprocess.CalledProcessError as error:
        raise Hold(f"{name} failed with exit status {error.returncode}") from None
    except (OSError, subprocess.SubprocessError):
        raise Hold(f"{name} failed") from None


@contextmanager
def lab(cache, live=False):
    """Use private verified copies, including executables. Never trust a cached extraction."""
    with TemporaryDirectory(prefix="aps-compat-") as directory:
        root = Path(directory)
        for name in OFFLINE | (LIVE if live else {}):
            blob = verify((cache / name).read_bytes(), name)
            if name.endswith(".tar.gz"):
                with tarfile.open(fileobj=io.BytesIO(blob)) as archive:
                    archive.extractall(root, filter="data")
            else:
                (root / name).write_bytes(blob)
        (root / "kubectl").chmod(0o700)
        yield Lab(root)


class Lab:
    def __init__(self, root):
        self.root = root
        self.argo = root / f"argocd-example-apps-{ARGO}"
        self.flux = root / f"flux2-kustomize-helm-example-{FLUX}"
        self.tenants = root / f"flux2-multi-tenancy-{TENANTS}"
        self.helm = root / "linux-amd64/helm"
        self.kubectl = root / "kubectl"
        self.env = {"HOME": str(root), "KUBECONFIG": os.devnull, "PATH": str(root)}

    def render(self, chart, release, values=None, namespace=None, *, skip_tests=False, kube=KUBE):
        command = [self.helm, "template", release, chart, "--namespace", namespace or release,
                   "--include-crds", "--kube-version", kube, "--values", "-"]
        if skip_tests:
            command.append("--skip-tests")
        return documents(run(command, canonical(values or {}).encode(), self.env))

    def kustomize(self, path):
        return documents(run([self.kubectl, "kustomize", path], env=self.env))

    def argo_application(self):
        chart = self.argo / "apps"
        values, = documents((chart / "values.yaml").read_bytes())
        entry, = [a for a in values["applications"] if a["name"] == "helm-guestbook"]
        entry["destination"] = {"namespace": entry["name"]}
        overlay = {"applications": [entry], "config": {"spec": {"source": {"targetRevision": ARGO}}}}
        app, = self.render(chart, "apps", overlay)
        require(app["spec"]["source"]["path"] == "helm-guestbook", "unexpected Argo app")
        require(app["spec"]["syncPolicy"]["automated"] == {"prune": True, "selfHeal": True},
                "Argo self-heal and prune required")
        return app

    def flux_release(self, environment):
        docs = self.kustomize(self.flux / "apps" / environment)
        release = select(docs, "HelmRelease", "podinfo")
        spec = release["spec"]
        require(spec["values"]["httpRoute"]["hostnames"] == [f"podinfo.{environment}"],
                "wrong host in upstream overlay")
        require(spec["chart"]["spec"]["version"] == {
            "staging": ">=1.0.0-alpha", "production": ">=1.0.0"
        }[environment], "unreviewed version range")
        spec["chart"]["spec"]["version"] = PODINFO
        return release


def guestbook_values(replicas):
    tag = pinned("gcr.io/google-samples/gb-frontend:v5").split(":", 1)[1]
    return {"replicaCount": replicas, "image": {"tag": tag}}


def podinfo_values(release, profile, replicas):
    values = release["spec"]["values"]
    return {
        **values, "replicaCount": replicas,
        "ui": {"message": f"{profile}-{replicas}"},
        "image": {"tag": pinned(f"ghcr.io/stefanprodan/podinfo:{PODINFO}").split(":", 1)[1]},
        "redis": {**values["redis"], "tag": pinned("public.ecr.aws/docker/library/redis:8.6.2").split(":", 1)[1]},
        "httpRoute": {**values["httpRoute"], "hostnames": [f"podinfo.{profile}.example.test"]},
    }
