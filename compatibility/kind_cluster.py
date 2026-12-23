"""A unique, pinned kind cluster, created and removed by the same test."""
from contextlib import contextmanager
import os
from pathlib import Path
import re
import secrets
import shutil

from cluster import Cluster
from lab import documents, require, run, verified
from pins import KUBE

KIND = "eb244cbafcc157dff60cf68693c14c9a75c4e6e6fedaf9cd71c58117cb93e3fa"
NODE = f"kindest/node:v{KUBE}@sha256:08497ee19eace7b4b5348db5c6a1591d7752b164530a36f855cb0f2bdcbadd48"


def check_config(config, name):
    doc, = documents(config.read_bytes())
    context = "kind-" + name
    cluster, = doc["clusters"]
    user, = doc["users"]
    info = cluster["cluster"]
    require(doc["current-context"] == context and doc["contexts"] == [
            {"name": context, "context": {"cluster": context, "user": context}}]
            and cluster["name"] == user["name"] == context
            and set(user["user"]) == {"client-certificate-data", "client-key-data"}
            and set(info) == {"server", "certificate-authority-data"}
            and re.fullmatch(r"https://127\.0\.0\.1:\d+", info["server"]), "unexpected kind kubeconfig")


@contextmanager
def disposable_cluster(lab, report, suite):
    report["kind"] = "failed"
    kind = verified("kind", KIND)
    docker = shutil.which("docker")
    require(docker and shutil.which("openssl") and Path("/var/run/docker.sock").is_socket(),
            "missing local Docker or openssl")
    env = {**lab.env, "DOCKER_HOST": "unix:///var/run/docker.sock", "KIND_EXPERIMENTAL_PROVIDER": "docker",
           "PATH": os.pathsep.join([str(Path(docker).parent), os.defpath])}
    run([docker, "image", "inspect", NODE], env=env)
    name = f"aps-acc-{suite}-" + secrets.token_hex(8)
    config = lab.root / "kind.yaml"
    env["KUBECONFIG"] = str(config)

    def absent():
        return name not in run([kind, "get", "clusters"], env=env).decode().splitlines()

    require(absent() and not config.exists(), "refusing an existing cluster")
    report.update(kindCleanup="failed", node=NODE, kindDigest=KIND)
    try:
        run([kind, "create", "cluster", "--name", name, "--kubeconfig", config, "--image", NODE,
             "--wait", "180s"], env=env, timeout=360)
        check_config(config, name)
        yield Cluster(lab, config, name)
    finally:
        run([kind, "delete", "cluster", "--name", name, "--kubeconfig", config], env=env, timeout=180)
        require(absent(), "kind cluster still present")
        report["kindCleanup"] = "passed"
    report["kind"] = "passed"
