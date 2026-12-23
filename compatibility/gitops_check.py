"""Rehearse the pinned Academy and Waddle releases without production access."""
import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

from gitops import api, sources

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "examples/fleet/lab"))
from control_plane import control_plane


def canonical(objects):
    # Sort complete objects, including their metadata. Arrays inside objects
    # keep their order. Distinguish booleans, strings and numeric fields.
    return sorted(json.dumps(obj, separators=(",", ":"), sort_keys=True) for obj in objects)


def check(aps, root, name, bundle, discovery):
    def run(*args, data=None):
        return subprocess.run([aps, *args], input=data, check=True, timeout=300, text=True,
                              stdout=subprocess.PIPE, env={**os.environ, "KUBECONFIG": os.devnull}).stdout

    project = root / (name + "-project")
    artifact = root / (name + "-artifact")
    stream = "\n---\n".join(bundle.values())
    requested = sources.documents(stream)
    imported = json.loads(run("import", "--id", name, "--directory", project,
                              "--api-resources", discovery, data=stream))
    # Recreate the project from its tracked files, as it would arrive in CI.
    checkout = root / (name + "-checkout")
    checkout.mkdir()
    for source in ("apsides.lock.json", "program.tsx", "tsconfig.json", ".gitignore"):
        shutil.copyfile(project / source, checkout / source)
    definitions = json.loads(discovery.read_text())
    definitions["items"].extend(obj for obj in requested if obj["kind"] == "CustomResourceDefinition")
    inputs = root / (name + "-schemas.json")
    inputs.write_text(json.dumps(definitions))
    run("prepare", "--directory", checkout, "--api-resources", inputs)
    compiled = json.loads(run("compile", "--source", checkout / "program.tsx", "--output", artifact))
    verified = json.loads(run("verify", "--artifact", artifact))
    if verified["status"] != "integrity-verified" or any(
            receipt["irDigest"] != imported["irDigest"] for receipt in (compiled, verified)):
        raise ValueError(f"{name} did not reproduce the imported IR")

    ir = json.loads((artifact / "ir.json").read_text())
    rendered = sources.documents(run("render", "--artifact", artifact))
    as_list = json.loads(run("render", "--artifact", artifact, "--format", "json"))
    if as_list["kind"] != "List" or as_list["apiVersion"] != "v1" or rendered != as_list["items"]:
        raise ValueError("expected equivalent Kubernetes List and YAML streams")
    if len(requested) != {"academy": 12, "waddle": 94}[name]:
        raise ValueError(f"unexpected number of objects for {name}")
    expected = canonical(requested)
    if canonical(rendered) != expected or canonical(r["desired"] for r in ir["resources"]) != expected:
        raise ValueError(f"{name} lost or changed desired fields")
    print(json.dumps({"project": name, "commit": sources.PROJECTS[name][1], "roots": len(bundle),
                      "objects": len(rendered), "irDigest": verified["irDigest"]}), flush=True)
    return rendered, ir


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cache", type=Path, default=ROOT / "work/gitops")
    parser.add_argument("--aps", type=Path, default=ROOT / "target/debug/aps")
    parser.add_argument("--api", action="store_true", help="Start private etcd and kube-apiserver")
    args = parser.parse_args()
    kubectl = shutil.which("kubectl")
    if kubectl is None:
        raise RuntimeError("provide kubectl from scripts/fleet_api_tools.sh on PATH")
    with tempfile.TemporaryDirectory(prefix="apsides-gitops-") as temp:
        root = Path(temp)
        bundles = list(sources.projects(args.cache, Path(kubectl).resolve(), root))
        objects = [doc for _, bundle in bundles for text in bundle.values() for doc in sources.documents(text)]
        definitions = sources.definitions(args.cache, objects)
        discovery = root / "schemas.json"
        discovery.write_text(json.dumps({"apiVersion": "v1", "kind": "List", "items": definitions}))
        projects = [check(args.aps, root, name, bundle, discovery) for name, bundle in bundles]
        if args.api:
            with control_plane() as server:
                print(json.dumps(api.verify(server, projects, definitions)))


if __name__ == "__main__":
    main()
