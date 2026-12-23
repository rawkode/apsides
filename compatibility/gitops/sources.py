"""Pinned, read-only inputs for the Academy and Waddle GitOps rehearsal."""

import hashlib
import json
import re
import shutil
import subprocess
import tarfile
import tempfile
from pathlib import Path

import yaml

# Only these directories are ever materialised for review. No chart,
# component, build script, workflow or controller from a checkout is executed.
PROJECTS = {
    "academy": ("rawkode-academy/rawkode-academy", "7c1a68bea467dacc9905ae83bd2863ea7b5a6f7a",
                ("projects/rawkode.cloud/gitops", "projects/tartan/gitops", "projects/rawkode.cloud/manifests")),
    "waddle": ("waddle-social/waddle", "09208bb21aaba76767b4c5cb7b3f27a190c4060e",
               ("infrastructure/waddle.cloud/gitops",)),
}

SCHEMAS = {
    "cert-manager.yaml": (
        "https://github.com/cert-manager/cert-manager/releases/download/v1.19.2/cert-manager.crds.yaml",
        "07dc695689f1c60c518cfd907bd5c47ffbf325c2aa7179664363ebbe65b39a6f"),
    "cilium.yaml": (
        "https://raw.githubusercontent.com/cilium/cilium/v1.19.1/pkg/k8s/apis/cilium.io/client/crds/v2/ciliumnetworkpolicies.yaml",
        "1b1738a904de1152c43078e6a873440aea100f30f10ce5ed4e8622524c13fa43"),
    "external-secrets.yaml": (
        "https://raw.githubusercontent.com/external-secrets/external-secrets/helm-chart-2.15.0/deploy/crds/bundle.yaml",
        "cbde8a1443d958c8a8c3fa76db1a72182440311ba0a3c40d2e07dcb5e78ce1f7"),
    "gateway-api.yaml": (
        "https://github.com/kubernetes-sigs/gateway-api/releases/download/v1.4.1/experimental-install.yaml",
        "553327e0ff32a1a2be446bf93823c8413cf9253ac6a6d5407eebd1e8d269f69e"),
    "teleport.tgz": (
        "https://charts.releases.teleport.dev/teleport-cluster-18.7.3.tgz",
        "690b91a6d6a0cea09c2c698681997b6d8d6869c4c33427243f3301e6f06faeb3"),
    "dns-chart.tgz": (
        "https://github.com/kubernetes-sigs/external-dns/releases/download/external-dns-helm-chart-1.24.0/external-dns-1.24.0.tgz",
        "ebd3e13e32fca4aabf9d07090cca8c4bf4f73bcc89e5254e5650388bdac2e34a"),
}

# Released by the Mayastor operator at runtime. A deliberately narrow test
# contract covering just the fields in Waddle's manifest. See openebs/
# mayastor-control-plane v2.10.0 k8s/operators/src/pool/diskpool/crd/v1beta3.rs.
def disk_pool_contract():
    fields = {"node": {"type": "string"}, "disks": {"type": "array", "items": {"type": "string"}}}
    spec = {"type": "object", "properties": fields, "required": list(fields)}
    schema = {"type": "object", "required": ["spec"], "properties": {"spec": spec}}
    return {
        "apiVersion": "apiextensions.k8s.io/v1", "kind": "CustomResourceDefinition",
        "metadata": {"name": "diskpools.openebs.io"},
        "spec": {"group": "openebs.io", "scope": "Namespaced",
                 "names": {"kind": "DiskPool", "plural": "diskpools", "singular": "diskpool"},
                 "versions": [{"name": "v1beta3", "storage": True, "served": True,
                               "schema": {"openAPIV3Schema": schema}}]},
    }


def verify_file(path, digest):
    if path.is_symlink() or not path.is_file() or hashlib.sha256(path.read_bytes()).hexdigest() != digest:
        raise ValueError(f"missing or changed GitOps input {path.name}")
    return path


def documents(blob):
    return [v for v in yaml.load_all(blob, Loader=yaml.CSafeLoader) if v is not None]


def definitions(cache, resources):
    from pins import LIVE

    names = {(d["apiVersion"], d["kind"]) for d in resources}
    definitions = [disk_pool_contract()]
    inputs = {**SCHEMAS, "flux.yaml": LIVE["flux.yaml"]}
    for filename, (_, digest) in inputs.items():
        path = verify_file(cache / filename, digest)
        if filename.endswith(".tgz"):
            with tarfile.open(path, "r:gz") as tar:
                files = ["external-dns/crds/dnsendpoints.externaldns.k8s.io.yaml"]
                if filename == "teleport.tgz":
                    prefix = "teleport-cluster/charts/teleport-operator/operator-crds/resources.teleport.dev_"
                    files = [prefix + kind + ".yaml" for kind in ("rolesv7", "githubconnectors")]
                candidates = [doc for name in files for doc in documents(tar.extractfile(name).read())]
        else:
            candidates = documents(path.read_bytes())
        for obj in candidates:
            if obj["kind"] != "CustomResourceDefinition":
                continue
            spec = obj["spec"]
            if any((spec["group"] + "/" + v["name"], spec["names"]["kind"]) in names
                   for v in spec["versions"] if v["served"]):
                definitions.append(obj)
    return definitions


def git(repo, *args):
    return subprocess.run(["git", "--no-replace-objects", "-C", repo, *args],
                          stdout=subprocess.PIPE, check=True, timeout=300).stdout


def fetch_projects(cache):
    for name, (slug, commit, paths) in PROJECTS.items():
        path = cache / name
        if not path.exists():
            with tempfile.TemporaryDirectory(dir=cache) as temp:
                root = Path(temp) / "checkout"
                root.mkdir()
                git(root, "init", "-q")
                git(root, "remote", "add", "origin", f"https://github.com/{slug}.git")
                git(root, "sparse-checkout", "set", "--no-cone", *("/" + d + "/" for d in paths))
                git(root, "fetch", "--depth=1", "--filter=blob:none", "origin", commit)
                git(root, "checkout", "--quiet", "--detach", commit)
                root.rename(path)
        # Resolve newly selected blobs even when reusing an older partial clone.
        # The check itself must work offline.
        for entry in git(path, "ls-tree", "-rz", commit, "--", *paths).rstrip(b"\0").split(b"\0"):
            git(path, "cat-file", "blob", entry.split(b"\t", 1)[0].split()[2])


def roots(cache, project, directory):
    _, commit, paths = PROJECTS[project]
    repo = cache / project
    # Only the pinned Git tree, never uncommitted files or ignored credentials.
    listing = git(repo, "ls-tree", "-rz", commit, "--", *paths)
    for entry in listing.rstrip(b"\0").split(b"\0"):
        meta, name = entry.decode().split("\t", 1)
        mode, kind, sha = meta.split()
        dest = directory / name
        if mode not in {"100644", "100755"} or kind != "blob" or ".." in dest.parts or not dest.is_relative_to(directory):
            raise ValueError("expected regular files within the pinned project")
        blob = git(repo, "--no-lazy-fetch", "cat-file", "blob", sha)
        if hashlib.sha1(b"blob %d\0" % len(blob) + blob).hexdigest() != sha:
            raise ValueError("invalid Git blob")
        dest.parent.mkdir(exist_ok=True, parents=True)
        dest.write_bytes(blob)
    return sorted(p.parent for p in directory.rglob("kustomization.yaml"))


def render_root(kubectl, root, staging):
    # Waddle's two OpenEBS stages refer to regular files one level up. Keep
    # Kustomize's root restriction by giving each a closed staging directory.
    if root.name in {"core", "postinstall"}:
        spec = yaml.safe_load((root / "kustomization.yaml").read_text())
        dest = staging / root.name
        dest.mkdir()
        for path in spec["resources"]:
            if not re.fullmatch(r"\.\./[\w-]+\.yaml", path):
                raise ValueError("unexpected OpenEBS input")
            shutil.copyfile(root / path, dest / Path(path).name)
        spec["resources"] = [Path(p).name for p in spec["resources"]]
        (dest / "kustomization.yaml").write_text(json.dumps(spec))
        root = dest
    return subprocess.run([kubectl, "kustomize", root], check=True, timeout=30,
                          stdout=subprocess.PIPE, text=True).stdout


def substitute(bundles):
    # Keep production credentials, node identities and devices out of the lab.
    params = {
        "WADDLE_STORAGE_CLASS_NAME": "mayastor",
        "WADDLE_STORAGE_NODE_NAME": "test-node",
        "WADDLE_STORAGE_DISKPOOL_DISK_BY_ID": "/dev/disk/by-id/fixture",
        "WADDLE_CLUSTER_ENVIRONMENT": "staging",
        "WADDLE_TELEPORT_GITHUB_CLIENT_ID": "test-only",
    }
    # Model the release job supplying its ConfigMap. The all-zero templates
    # in Git deliberately fail the operator's admission rules. Each digest
    # is distinct so a substitution into the wrong field will be observable.
    release = documents(bundles["waddle-next-server-image"])[0]
    data = release["data"]
    for key, value in data.items():
        digest = hashlib.sha256(("test-only:" + key).encode()).hexdigest()
        if key.endswith("_DIGEST") and value == "sha256:" + "0" * 64:
            data[key] = "sha256:" + digest
        elif key.endswith("_GIT_SHA") and value == "0" * 40:
            data[key] = digest[:40]
        else:
            raise ValueError(f"unexpected release input {key}")
    bundles["waddle-next-server-image"] = json.dumps(release)
    params.update(data)
    for name, bundle in bundles.items():
        yield name, re.sub(r"\$\{([A-Z0-9_]+)\}", lambda m: params[m[1]], bundle)


def projects(cache, kubectl, directory):
    from pins import OFFLINE

    verify_file(kubectl, OFFLINE["kubectl"][1])
    for project, count in (("academy", 2), ("waddle", 16)):
        paths = roots(cache, project, directory / project)
        bundles = {(p.parent.name if p.name == "gitops" else p.name):
                   render_root(kubectl, p, directory) for p in paths}
        if len(bundles) != count:
            raise ValueError(f"expected {count} Kustomize roots in {project}")
        yield project, (dict(substitute(bundles)) if project == "waddle" else bundles)
        if project == "academy":
            # Keep the rendered network stack and the OCI bootstrap separate
            # from the two application roots. cilium-values.yaml is Helm input.
            base = directory / project / "projects/rawkode.cloud/manifests"
            yield "bootstrap", {name: (base / name).read_text() for name in ("cilium.yaml", "flux-sync.yaml")}
