"""All-or-nothing build-time import of a conservative set of reviewed, public manifests."""
import hashlib
import json
import os
import re
from pathlib import Path
from tempfile import TemporaryDirectory

from lab import Hold, canonical, digest, require, run

SUPPORTED = {"ConfigMap": "v1", "Deployment": "apps/v1", "Service": "v1"}
NAME = re.compile(r"[a-z0-9](?:[-a-z0-9]*[a-z0-9])?")


def normalize(docs, namespace):
    """The only normalization is the explicit Helm destination namespace."""
    require(docs and NAME.fullmatch(namespace), "empty release or invalid namespace")
    result = []
    seen = set()
    for index, doc in enumerate(docs, start=1):
        path = f"document {index}"
        md = doc.get("metadata")
        require(isinstance(md, dict), f"{path}/metadata")
        kind = doc.get("kind")
        annotations = md.get("annotations", {})
        require(isinstance(annotations, dict), f"{path}/metadata/annotations")
        for key in annotations:
            require(not key.startswith(("helm.sh/", "argocd.argoproj.io/", "apsides.dev/",
                                        "kustomize.toolkit.fluxcd.io/")),
                    f"{path}/metadata/annotations: ownership or hook")
        require(kind != "Secret", f"{path}/kind: managed Secret")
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
            require("revisionHistoryLimit" not in spec, f"{path}/spec/revisionHistoryLimit")
            for c in spec["template"]["spec"]["containers"]:
                require(re.fullmatch(r"[^\s@]+@sha256:[0-9a-f]{64}", c["image"]),
                        f"{path}/spec/template/spec/containers/image: mutable reference")
        result.append({**doc, "metadata": {**md, "namespace": namespace}})
    return result


def source(docs, namespace):
    # Only the kind from SUPPORTED and fixed property names are TSX syntax.
    # Input values are always JSON literals. Never splice template strings or YAML into code.
    normalized = normalize(docs, namespace)
    lines = ['import { Controller, Deployment, ConfigMap, Service } from "@apsides/kubernetes";',
             'export default (<Controller id="compat-import" namespace="' + namespace + '"',
             ' controlNamespace="apsides-system" clusterBinding="compatibility-lab"',
             ' policyRef="platform/compatibility" enforcement="api-bound"',
             ' budgets={{maxResources:64,maxInputs:16,maxReactions:16,maxObjectBytes:262144,',
             ' maxQueueDepth:128,maxConcurrentRequests:1}}>']
    for doc in normalized:
        kind = doc["kind"]
        uid = digest([kind, namespace, doc["metadata"]["name"]])[:24]
        props = " ".join(key + "={" + canonical(doc[key]) + "}" for key in ("metadata", "data", "spec")
                         if key in doc)
        lines.append(f'<{kind} id="obj-{uid}" deletionPolicy="orphan" {props} />')
    lines.append("</Controller>);")
    return "\n".join(lines) + "\n"


def compile_native(aps, docs, namespace, output):
    """No partial artifact is published. A compiler failure is a failed experiment."""
    program = source(docs, namespace).encode()
    output.parent.mkdir(parents=True, exist_ok=True)
    require(not output.exists(), "expected fresh native output")
    with TemporaryDirectory(dir=output.parent) as private:
        root = Path(private)
        entry = root / "program.tsx"
        entry.write_bytes(program)
        lock = {"schemaVersion": "apsides.dev/source-lock/v1", "entry": entry.name,
                "inputs": [{"path": entry.name, "sha256": hashlib.sha256(program).hexdigest()}]}
        (root / "apsides.lock.json").write_text(json.dumps(lock, sort_keys=True, indent=2) + "\n")
        artifact = root / "compiled"
        env = {key: os.environ[key] for key in
               ("PATH", "HOME", "CARGO_HOME", "RUSTUP_HOME", "DENO_DIR") if key in os.environ}
        env.update(CARGO_NET_OFFLINE="true", DENO_NO_UPDATE_CHECK="1", KUBECONFIG=os.devnull)
        run([aps, "compile", "--source", entry, "--output", artifact], env=env, timeout=300)
        ir = json.loads((artifact / "ir.json").read_text())
        require(not ir["testOnly"] and not any(ir[key] for key in ("inputs", "outputs", "handlers", "reactions")),
                "unexpected native effects")
        requested = sorted(map(canonical, normalize(docs, namespace)))
        observed = sorted(canonical(resource["desired"]) for resource in ir["resources"])
        require(observed == requested, "native import lost or added semantics")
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
