"""Race two native recovery claims against a disposable Kubernetes registry."""
import json
import ssl
import subprocess
import time
from urllib.parse import urlsplit

from activation import NAMESPACES, ROOT, control_plane, token
from journal import digest, require

REGISTRY = "apsides-registry-workload"
AUTHORITY = "apsides-registry-authority.control.workload"
SUBJECT = {"kind": "ServiceAccount", "namespace": "control", "name": "recovery-lab"}


def executable():
    out = subprocess.run(["cargo", "test", "--offline", "--locked", "-p", "platform",
                          "--features", "deployer", "--lib", "--no-run",
                          "--message-format=json-render-diagnostics"], cwd=ROOT, text=True,
                         check=True, stdout=subprocess.PIPE)
    for line in out.stdout.splitlines():
        item = json.loads(line)
        if (item.get("reason") == "compiler-artifact" and item.get("executable")
                and item["target"]["name"] == "platform" and item["profile"]["test"]):
            return item["executable"]
    raise RuntimeError("missing platform test binary")


def run(binary, case, prefix, data):
    process = subprocess.run([binary, "--exact", "--ignored", "--nocapture",
                              "tests::recovery::api::" + case], timeout=60, input=json.dumps(data),
                             capture_output=True, text=True, cwd=ROOT)
    require(not data or data["credential"] not in process.stdout + process.stderr,
            "credential leaked by platform fixture")
    require(process.returncode == 0, "registry fixture failed. " + process.stderr[-550:])
    lines = [line[len(prefix):] for line in process.stdout.splitlines() if line.startswith(prefix)]
    require(len(lines) == 1, "expected one registry result")
    return json.loads(lines[0])


def grant(api, namespace, rules):
    group = "rbac.authorization.k8s.io"
    root = f"/apis/{group}/v1/namespaces/{namespace}"
    scoped = {"apiVersion": f"{group}/v1", "metadata": {"name": "recovery-lab"}}
    api.request(root + "/roles", "POST", {**scoped, "kind": "Role", "rules": [
        {"apiGroups": [""], "resources": ["configmaps"], "resourceNames": names, "verbs": verbs}
        for names, verbs in rules]})
    api.request(root + "/rolebindings", "POST", {
        **scoped, "kind": "RoleBinding", "subjects": [SUBJECT],
        "roleRef": {"apiGroup": group, "name": "recovery-lab", "kind": "Role"}})


def configure(api, controls):
    for name in ("apsides-platform", "control"):
        api.request(NAMESPACES, "POST", {"apiVersion": "v1", "kind": "Namespace",
                                         "metadata": {"name": name}})
    api.request(NAMESPACES + "/control/serviceaccounts", "POST", {
        "apiVersion": "v1", "kind": "ServiceAccount", "metadata": {"name": SUBJECT["name"]},
        "automountServiceAccountToken": False})

    def create(namespace, name, state=None):
        obj = {"apiVersion": "v1", "kind": "ConfigMap", "metadata": {
            "name": name, "annotations": {"apsides.dev/lab": "recovery-race"}}}
        if state is not None:
            obj["data"] = {"state.json": json.dumps(state)}
        return api.request(f"{NAMESPACES}/{namespace}/configmaps", "POST", obj)

    uid = create("control", REGISTRY)["metadata"]["uid"]
    create("apsides-platform", AUTHORITY, {
        "schemaVersion": "apsides.dev/registry-authority/v1", "clusterBinding": "cluster-a",
        "controlNamespace": "control", "workloadNamespace": "workload", "registryUid": uid})
    for name, state in controls.items():
        create("control", name, state)
    grant(api, "apsides-platform", [([AUTHORITY], ["get"])])
    grant(api, "control", [(list(controls), ["get"]), ([REGISTRY], ["get", "update"])])
    credential = token(api, "control", SUBJECT["name"])
    api.identities["runner"] = credential
    for path in (f"{NAMESPACES}/control/configmaps/{REGISTRY}",
                 f"{NAMESPACES}/apsides-platform/configmaps/{AUTHORITY}"):
        for _ in range(100):
            obj = api.request(path, user="runner", expect=(200, 403))
            if obj.get("kind") == "ConfigMap":
                break
            time.sleep(.05)
        else:
            raise RuntimeError("runner permissions unavailable")
    api.request(path + "?dryRun=All", "PUT", obj, user="runner", expect=(403,))
    api.request(NAMESPACES + "/control/configmaps", user="runner", expect=(403,))
    return {"port": urlsplit(api.endpoint).port, "ca": list(ssl.PEM_cert_to_DER_cert(api.ca.read_text())),
            "credential": credential, "registry": uid}


def exercise(binary, controls, api):
    envelope = configure(api, controls)
    result = run(binary, "competing_claims", "RESULT ", envelope)
    observed = api.request(f"{NAMESPACES}/control/configmaps/{REGISTRY}")
    metadata = observed["metadata"]
    require(metadata["annotations"]["apsides.dev/lab"] == "recovery-race"
            and metadata["resourceVersion"] == result["after"]["resourceVersion"]
            and metadata["uid"] == envelope["registry"], "lost registry or platform metadata")
    state = json.loads(observed["data"]["state.json"])
    stored = state["transitions"][result["before"]["transition"]]
    summary = {**result, "observedDigest": digest(stored), "registryUid": metadata["uid"], "kubernetes": api.request("/version")["gitVersion"],
               "observedTicket": metadata["annotations"]["apsides.dev/recovery-ticket"],
               "authorityWrite": 403, "registryList": 403, "workloadDeployed": False, "blobs": "memory"}
    require(summary["observedDigest"] == result["before"]["storedDigest"], "registry state changed")
    return summary


if __name__ == "__main__":
    native = executable()
    fixture = run(native, "controls", "CONTROLS ", {})
    with control_plane() as server:
        print(json.dumps(exercise(native, fixture, server)))
