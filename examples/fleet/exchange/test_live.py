"""Local TLS provider exercise with disposable Kubernetes RBAC and no ambient kubeconfig."""
import json
from pathlib import Path
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[3]
sys.dont_write_bytecode = True
sys.path.insert(0, str(ROOT / "examples" / "fleet" / "lab"))
from control_plane import control_plane  # noqa: E402

TEST = "commands::fleet::exchange::tests::live::read_only_profile"
NAMESPACE = "shop-staging"
PROFILE = "apsides-environment"
SUBJECT = {"kind": "ServiceAccount", "name": "profile-reader", "namespace": NAMESPACE}


def executable():
    """Compile offline before provisioning. Only the Rust test process receives a credential."""
    build = subprocess.run(
        ["cargo", "test", "--locked", "--offline", "-p", "cli", "--bin", "aps",
         "--no-run", "--message-format=json-render-diagnostics"],
        cwd=ROOT, check=True, text=True, stdout=subprocess.PIPE,
    )
    for line in build.stdout.splitlines():
        item = json.loads(line)
        if (item.get("reason") == "compiler-artifact" and item.get("executable")
                and item["target"]["name"] == "aps" and item["profile"]["test"]):
            return item["executable"]
    raise RuntimeError("missing CLI unit-test binary")


def authorize(api):
    """Read only the enrolled namespace UID and the one named profile."""
    group = "rbac.authorization.k8s.io"
    cluster = f"/apis/{group}/v1"
    local = f"{cluster}/namespaces/{NAMESPACE}"
    for prefix, kind, resource, name in (
        (cluster, "ClusterRole", "namespaces", "kube-system"),
        (local, "Role", "configmaps", PROFILE),
    ):
        role = {"apiVersion": f"{group}/v1", "kind": kind, "metadata": {"name": "exchange-lab"},
                "rules": [{"apiGroups": [""], "resources": [resource],
                           "resourceNames": [name], "verbs": ["get"]}]}
        binding = {"apiVersion": f"{group}/v1", "kind": kind + "Binding",
                   "metadata": role["metadata"], "subjects": [SUBJECT],
                   "roleRef": {"kind": kind, "name": "exchange-lab", "apiGroup": group}}
        api.request(f"{prefix}/{kind.lower()}s", "POST", role)
        api.request(f"{prefix}/{kind.lower()}bindings", "POST", binding)


def setup(api):
    system = api.request("/api/v1/namespaces/kube-system")
    api.request("/api/v1/namespaces", "POST", {
        "apiVersion": "v1", "kind": "Namespace", "metadata": {"name": NAMESPACE},
    })
    ns = "/api/v1/namespaces/" + NAMESPACE
    api.request(ns + "/serviceaccounts", "POST", {
        "apiVersion": "v1", "kind": "ServiceAccount",
        "metadata": {"name": SUBJECT["name"]}, "automountServiceAccountToken": False,
    })
    profile = {
        "schemaVersion": 1, "profileRevision": 1, "clusterBinding": "stg-eu", "region": "eu",
        "routing": {"dnsZone": "shop.lab.invalid", "ingressClasses": ["internal"],
                    "defaultClass": "internal", "tlsProfile": "local"},
        "scaling": {"mode": "fixed", "min": 1, "default": 2, "max": 6},
    }
    source = api.request(ns + "/configmaps", "POST", {
        "apiVersion": "v1", "kind": "ConfigMap",
        "metadata": {"name": PROFILE}, "data": {"profile.json": json.dumps(profile)},
    })
    api.request(ns + "/configmaps", "POST", {
        "apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "private"},
    })
    authorize(api)
    issued = api.request(ns + "/serviceaccounts/profile-reader/token", "POST", {
        "apiVersion": "authentication.k8s.io/v1", "kind": "TokenRequest",
        "spec": {"expirationSeconds": 600},
    })
    # Wait for RBAC propagation independently of the single-shot provider exchange.
    token = issued["status"]["token"]
    api.identities["reader"] = token
    for _ in range(100):
        checks = [api.request(path, user="reader", expect=(200, 403)) for path in (
            "/api/v1/namespaces/kube-system", ns + "/configmaps/" + PROFILE)]
        if all(row.get("kind") != "Status" for row in checks):
            break
        time.sleep(0.05)
    else:
        raise RuntimeError("RBAC bindings did not converge")
    return {
        "endpoint": api.endpoint, "ca": api.ca.read_text(), "credential": token,
        "system_uid": system["metadata"]["uid"], "source_uid": source["metadata"]["uid"],
        "profile": profile,
    }


def main():
    binary = executable()
    with control_plane() as api:
        fixture = setup(api)
        result = subprocess.run([binary, "--ignored", "--exact", TEST], cwd=ROOT,
                                input=json.dumps(fixture), text=True,
                                capture_output=True, timeout=45)
        # Never forward a server response, token, command input or captured diagnostics.
        if result.returncode or "1 passed" not in result.stdout:
            raise RuntimeError("isolated provider or Kubernetes access assertions failed")
        print(json.dumps({"kubernetes": api.request("/version")["gitVersion"],
                          "issuer": "synthetic", "verifiedProfile": PROFILE,
                          "peerRead": 403, "profileDryRunUpdate": 403}))


if __name__ == "__main__":
    main()
