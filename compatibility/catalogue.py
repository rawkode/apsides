"""Check the default Kubernetes API surface on a disposable, node-free server."""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

from catalogue_cases import cases
from gitops import api, native, sources
from gitops.publication import canonical
from pins import KUBE

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "examples/fleet/lab"))
from control_plane import control_plane


def compile_catalogue(aps, directory, objects):
    def run(*args, data=None):
        result = subprocess.run([aps, *args], input=data, text=True, stdout=subprocess.PIPE,
                                env={**os.environ, "KUBECONFIG": os.devnull}, check=True, timeout=300)
        return json.loads(result.stdout)

    project = directory / "project"
    artifact = directory / "plan"
    stage = directory / "release"
    stream = json.dumps({"apiVersion": "v1", "kind": "List", "items": objects})
    # Supply no discovery override. Every built-in must have a generated type.
    imported = run("import", "--id", "catalogue", "--directory", project, data=stream)
    compiled = run("compile", "--source", project / "program.tsx", "--output", artifact)
    verified = run("verify", "--artifact", artifact)
    digest = compiled["irDigest"]
    if (imported["normalizations"] or imported["irDigest"] != digest or
            verified["status"] != "integrity-verified" or verified["irDigest"] != digest):
        raise ValueError("the catalogue did not reproduce the complete imported plan")
    run("render", "--artifact", artifact, "--expect-ir-digest", digest, "--directory", stage)
    rendered = sources.documents(sources.render_root(shutil.which("kubectl"), stage, directory))
    plan = json.loads((artifact / "plan.json").read_bytes())
    expected = canonical(objects)
    if canonical(r["desired"] for r in plan["ir"]["resources"]) != expected or canonical(rendered) != expected:
        raise ValueError("compilation or Kustomize changed a declared Kubernetes field")
    return rendered, plan


def check(aps, server, directory):
    if server.request("/version")["gitVersion"] != "v" + KUBE or server.request("/api/v1/nodes")["items"]:
        raise RuntimeError("expected the pinned node-free Kubernetes API")
    versions = set(server.request("/api")["versions"])
    versions.update(v["groupVersion"] for group in server.request("/apis")["groups"] for v in group["versions"])
    mappings = api.discover_versions(server, versions)
    objects = cases()
    covered = {(obj["apiVersion"], obj["kind"]) for obj in objects}
    if len(covered) != len(objects) or covered != mappings.keys():
        raise ValueError(f"need one fixture per patchable API, differences {sorted(covered ^ mappings.keys())}")
    rendered, plan = compile_catalogue(aps, directory, objects)

    expected = set()
    for obj in rendered:
        version, kind, namespace, name = native.identity(obj)
        mapping = mappings[version, kind]
        if bool(namespace) != mapping["namespaced"]:
            raise ValueError(f"scope mismatch for {version}/{kind}")
        expected.add((version.rpartition("/")[0], mapping["name"], namespace or "", name))
    patches = [cap for cap in plan["capabilities"] if cap["verb"] == "patch"]
    if any(not cap["names"] or cap["subresource"] for cap in patches):
        raise ValueError("expected only named patch grants on top-level resources")
    grants = {(cap["apiGroup"], cap["resource"], cap["namespace"], name)
              for cap in patches for name in cap["names"]}
    if grants != expected:
        raise ValueError(f"compiled patch permissions differ from discovery {sorted(grants ^ expected)}")

    # No service account controller is running. Pod admission requires this
    # identity even on dry runs. No catalogue object may be persisted.
    server.request("/api/v1/namespaces/default/serviceaccounts", "POST",
                   {"apiVersion": "v1", "kind": "ServiceAccount", "metadata": {"name": "default"},
                    "automountServiceAccountToken": False})
    for obj in rendered:
        path = api.path(obj, mappings[obj["apiVersion"], obj["kind"]])
        reply = server.request(path + "?fieldManager=apsides-catalogue&fieldValidation=Strict&dryRun=All",
                               "PATCH", obj, content_type="application/apply-patch+yaml")
        if native.identity(reply) != native.identity(obj):
            raise ValueError(f"API returned a different identity at {path}")
        server.request(path, expect=(404,))
    return {"kubernetes": KUBE, "apiVersions": len(versions), "patchable": len(mappings),
            "roundTrips": len(rendered), "strictDryRuns": len(rendered), "irDigest": plan["irDigest"]}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--aps", type=Path, default=ROOT / "target/debug/aps")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="aps-catalogue-") as temp, control_plane(request_timeout=30) as private:
        print(json.dumps(check(args.aps, private, Path(temp))))
