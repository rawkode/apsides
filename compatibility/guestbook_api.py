"""Check compiled Guestbook objects with a disposable API server. No controller or Pods."""
import argparse
import json
from pathlib import Path
import sys

from lab import canonical, digest, lab, require
from pins import ARGO, KUBE
from qualify import GUESTBOOK, PROFILES, guestbook_profiles

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "examples/fleet/lab"))
from control_plane import control_plane

COLLECTIONS = {"Service": f"/api/v1/namespaces/{GUESTBOOK}/services",
               "Deployment": f"/apis/apps/v1/namespaces/{GUESTBOOK}/deployments"}


def retained(authored, admitted):
    """Kubernetes can add defaults. Every authored field and ordered list must survive."""
    if isinstance(authored, dict):
        return isinstance(admitted, dict) and all(
            key in admitted and retained(value, admitted[key]) for key, value in authored.items())
    if isinstance(authored, list):
        return (isinstance(admitted, list) and len(authored) == len(admitted)
                and all(retained(x, y) for x, y in zip(authored, admitted)))
    return canonical(authored) == canonical(admitted)


def dry_run(api, desired):
    kind = desired["kind"]
    require(kind in COLLECTIONS and desired["metadata"]["namespace"] == GUESTBOOK
            and desired["metadata"]["name"] == GUESTBOOK, "unexpected Guestbook object")
    path = COLLECTIONS[kind]
    admitted = api.request(path + "?dryRun=All&fieldValidation=Strict", "POST", desired, expect=(201,))
    require(retained(desired, admitted), "API changed an authored Guestbook field")
    absent = api.request(path + "/" + GUESTBOOK, expect=(404,))
    require(absent.get("reason") == "NotFound", "dry-run did not leave the name absent")
    if kind == "Deployment":
        app = admitted["spec"]["template"]["spec"]["containers"][0]
        expected = {"httpGet": {"path": "/", "port": "http", "scheme": "HTTP"},
                    "timeoutSeconds": 1, "periodSeconds": 10,
                    "successThreshold": 1, "failureThreshold": 3}
        for name in ("readinessProbe", "livenessProbe"):
            require(canonical(app[name]) == canonical(expected), "unexpected Kubernetes probe defaults")
    return kind


def check(cache, aps):
    results = {}
    with lab(cache) as sandbox:
        # Finish all authoring before creating the disposable, local administrator.
        imports = guestbook_profiles(sandbox, [], aps, sandbox.root / "imports")
        with control_plane() as api:
            version = api.request("/version")["gitVersion"]
            require(version == "v" + KUBE, "unexpected Kubernetes server version")
            api.request("/api/v1/namespaces", "POST", {"apiVersion": "v1", "kind": "Namespace",
                        "metadata": {"name": GUESTBOOK}})
            for profile, (artifact, expected) in imports.items():
                ir = json.loads((artifact / "ir.json").read_bytes())
                require(digest(ir) == expected, "compiled Guestbook plan changed")
                kinds = sorted(dry_run(api, item["desired"]) for item in ir["resources"])
                require(kinds == sorted(COLLECTIONS), "incomplete dry-run")
                results[profile] = {"irDigest": expected, "replicas": PROFILES[profile][1],
                                    "dryRunAndAbsent": kinds}
    return {"kubernetes": version, "chartRevision": ARGO, "profiles": results}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cache", type=Path, required=True)
    parser.add_argument("--aps", type=Path, default=Path("target/debug/aps"))
    args = parser.parse_args()
    print(json.dumps(check(args.cache, args.aps), sort_keys=True))
