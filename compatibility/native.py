"""All-or-nothing build-time import of a conservative set of reviewed, public manifests."""
import hashlib
from copy import deepcopy
import json
import os
import re
from pathlib import Path
from tempfile import TemporaryDirectory

from lab import Hold, canonical, digest, require, run

SUPPORTED = {"ConfigMap": "v1", "Deployment": "apps/v1", "Service": "v1"}
NAME = re.compile(r"[a-z0-9](?:[-a-z0-9]*[a-z0-9])?")


def check_ownership(docs):
    """Keep credentials and lifecycle actions with their release owner."""
    for index, doc in enumerate(docs, start=1):
        path = f"document {index}"
        require(doc.get("kind") != "Secret", f"{path}/kind: managed Secret")
        md = doc.get("metadata")
        require(isinstance(md, dict), f"{path}/metadata")
        require(not {"finalizers", "ownerReferences"}.intersection(md), f"{path}/metadata: deletion lifecycle")
        annotations = md.get("annotations")
        if annotations is not None:
            require(isinstance(annotations, dict), f"{path}/metadata/annotations")
            require(not {"helm.sh/hook", "argocd.argoproj.io/hook"}.intersection(annotations),
                    f"{path}/metadata/annotations: hook needs its release owner")


def normalize(docs, namespace):
    """The only normalization is the explicit Helm destination namespace."""
    require(docs and NAME.fullmatch(namespace), "empty release or invalid namespace")
    check_ownership(docs)
    result = []
    seen = set()
    for index, doc in enumerate(docs, start=1):
        path = f"document {index}"
        md = doc.get("metadata")
        kind = doc.get("kind")
        annotations = md.get("annotations", {})
        require(isinstance(annotations, dict), f"{path}/metadata/annotations")
        for key in annotations:
            require(not key.startswith(("helm.sh/", "argocd.argoproj.io/", "apsides.dev/",
                                        "kustomize.toolkit.fluxcd.io/")),
                    f"{path}/metadata/annotations: ownership or hook")
        require(kind in SUPPORTED and doc["apiVersion"] == SUPPORTED[kind], f"{path}/kind: unsupported GVK")
        field = "data" if kind == "ConfigMap" else "spec"
        require(set(doc) <= {"apiVersion", "kind", "metadata", field}, f"{path}: unsupported field")
        name = md.get("name")
        require(isinstance(name, str) and NAME.fullmatch(name) and len(name) <= 63, f"{path}/metadata/name")
        require(md.get("namespace", namespace) == namespace, f"{path}/metadata/namespace")
        require((kind, name) not in seen, f"{path}: duplicate identity")
        seen.add((kind, name))
        if kind == "Deployment":
            spec = doc["spec"]
            for c in spec["template"]["spec"]["containers"]:
                require(re.fullmatch(r"[^\s@]+@sha256:[0-9a-f]{64}", c["image"]),
                        f"{path}/spec/template/spec/containers/image: mutable reference")
        result.append({**doc, "metadata": {**md, "namespace": namespace}})
    return result


def compile_native(aps, docs, namespace, output):
    """Apply the standalone public-input policy before starting a compiler."""
    return compile_reviewed(aps, docs, normalize(docs, namespace), namespace, output)


def review_chart(docs, *, podinfo=False, omitted=()):
    """Predict only the reviewed changes to these particular pinned charts."""
    expected = deepcopy(docs)
    if podinfo:
        missing = [(o["kind"], o["metadata"]["name"]) for o in docs if "namespace" not in o["metadata"]]
        require(missing == [(kind, "podinfo-redis") for kind in ("ConfigMap", "Service", "Deployment")],
                "unexpected Podinfo destination")
        for obj in expected:
            obj["metadata"].setdefault("namespace", "podinfo")
    changes = []
    for number, path in omitted:
        obj = expected[number - 1]
        *parents, key = path.removeprefix("/").split("/")
        for field in parents:
            obj = obj[int(field)] if isinstance(obj, list) else obj[field]
        require(key in obj and obj[key] is None, "only a reviewed optional null may be omitted")
        del obj[key]
        changes.append({"object": number, "path": path, "action": "omit-optional-null"})
    return expected, changes


def compiler_environment(root):
    """Keep the prepared offline toolchain when giving the lab a private home."""
    # rustup and cargo default to directories under HOME. Resolve these
    # before replacing HOME, including on an ordinary GitHub-hosted runner.
    home = Path.home()
    return {
        "PATH": os.environ.get("PATH", os.defpath),
        "CARGO_HOME": os.environ.get("CARGO_HOME") or str(home / ".cargo"),
        "RUSTUP_HOME": os.environ.get("RUSTUP_HOME") or str(home / ".rustup"),
        "HOME": str(root.resolve()), "CARGO_NET_OFFLINE": "true", "KUBECONFIG": os.devnull,
    }


def compile_reviewed(aps, docs, expected, namespace, output, *, schemas=None, changes=()):
    """Run the public CLI and check every complete object against an independent expectation."""
    require(docs and expected and len(docs) == len(expected), "incomplete import expectation")
    check_ownership(docs)
    output.parent.mkdir(parents=True, exist_ok=True)
    require(not output.exists() and not output.is_symlink(), "expected fresh native output")
    with TemporaryDirectory(dir=output.parent) as private:
        root = Path(private)
        project, artifact = root / "project", root / "compiled"
        env = compiler_environment(root)

        def cli(*args, data=b""):
            return run([aps, *args], data=data, env=env, timeout=300)

        stream = canonical({"apiVersion": "v1", "kind": "List", "items": docs}).encode()
        options = ["--api-resources", schemas] if schemas else []
        if changes:
            options.append("--normalize")
        receipt = json.loads(cli("import", "--id", "compat-import", "--namespace", namespace,
                                 "--cluster-binding", "compatibility-lab", "--policy-ref", "platform/compatibility",
                                 "--directory", project, *options, data=stream))
        require(sorted(map(canonical, receipt["normalizations"])) == sorted(map(canonical, changes)),
                "unreviewed import normalization")
        cli("compile", "--source", project / "program.tsx", "--output", artifact)
        ir = json.loads((artifact / "ir.json").read_text())
        require(not ir["testOnly"] and not any(ir[key] for key in ("inputs", "outputs", "handlers", "reactions")),
                "unexpected native effects")
        requested = sorted(map(canonical, expected))
        observed = sorted(canonical(resource["desired"]) for resource in ir["resources"])
        require(observed == requested, "native import lost or added semantics")
        rendered = json.loads(cli("render", "--artifact", artifact, "--format", "json"))
        require(rendered["kind"] == "List" and sorted(map(canonical, rendered["items"])) == requested,
                "static render lost or added semantics")
        artifact.rename(output)
        return digest(ir)


def main():
    import argparse
    import yaml
    from lab import documents

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--input", type=Path, required=True)
    parser.add_argument("--sha256", required=True, help="Approved SHA-256 of the complete manifest bytes")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--namespace", required=True)
    parser.add_argument("--aps", type=Path, default=Path("target/debug/aps"))
    args = parser.parse_args()
    try:
        with args.input.open("rb") as f:
            raw = f.read(2**20 + 1)
        require(len(raw) <= 2**20 and hashlib.sha256(raw).hexdigest() == args.sha256,
                "oversized input or digest mismatch")
        # Reject graph expansion and custom tags before constructing untrusted input.
        for token in yaml.scan(raw, Loader=yaml.CSafeLoader):
            require(not isinstance(token, (yaml.AliasToken, yaml.AnchorToken, yaml.TagToken)),
                    "YAML references and tags unsupported")
        result = compile_native(args.aps, documents(raw), args.namespace, args.output)
    except Hold as error:
        raise SystemExit(f"import rejected: {error}") from None
    except Exception:
        raise SystemExit("import rejected: malformed input or unavailable tool") from None
    print(f"native IR sha256 {result}")


if __name__ == "__main__":
    main()
