"""Exercise protected activation up to bootstrap with a disposable loopback API."""
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time

sys.dont_write_bytecode = True
from fixture import Fixture
from journal import digest, load, now, require, write
from demo import ROOT

sys.path.insert(0, str(ROOT / "examples" / "fleet" / "exchange"))
from test_live import control_plane, executable
from access_probe import overgrant

PROFILE = "apsides-environment"
CLUSTER = "qa-01"
CONTROL = "apsides-system"
TARGET = "shop-qa"
ACCOUNT = "qa-bootstrap"
SUBJECT = {"kind": "ServiceAccount", "name": ACCOUNT, "namespace": TARGET}
NAMESPACES = "/api/v1/namespaces"
SOURCE = f"{NAMESPACES}/{CONTROL}/configmaps/{PROFILE}"
PROJECTED = f"{NAMESPACES}/{TARGET}/configmaps/{PROFILE}"


def probe(binary, name, envelope):
    case = "commands::fleet::activation::tests::" + name
    result = subprocess.run([binary, "--ignored", "--exact", case], cwd=ROOT, text=True,
                            input=json.dumps(envelope), capture_output=True, timeout=40)
    # Never print the test input, an API response or captured subprocess output.
    if result.returncode or "1 passed" not in result.stdout:
        raise RuntimeError(f"isolated activation check failed at {name}")


def install_authorization(api):
    ns = f"{NAMESPACES}/{TARGET}"
    api.request(ns + "/serviceaccounts", "POST", {
        "apiVersion": "v1", "kind": "ServiceAccount", "metadata": {"name": ACCOUNT},
        "automountServiceAccountToken": False,
    })
    group = "rbac.authorization.k8s.io"
    root = f"/apis/{group}/v1"
    for prefix, kind, resource, names in (
        (root, "ClusterRole", "namespaces", ["kube-system", TARGET]),
        (root + "/namespaces/" + CONTROL, "Role", "configmaps", [PROFILE]),
        (root + "/namespaces/" + TARGET, "Role", "configmaps", [PROFILE]),
    ):
        role = {"apiVersion": group + "/v1", "kind": kind, "metadata": {"name": ACCOUNT},
                "rules": [{"apiGroups": [""], "resources": [resource],
                           "resourceNames": names, "verbs": ["get"]}]}
        binding = {"apiVersion": group + "/v1", "kind": kind + "Binding",
                   "metadata": role["metadata"], "subjects": [SUBJECT],
                   "roleRef": {"kind": kind, "name": ACCOUNT, "apiGroup": group}}
        api.request(f"{prefix}/{kind.lower()}s", "POST", role)
        api.request(f"{prefix}/{kind.lower()}bindings", "POST", binding)


def token(api):
    data = api.request(f"{NAMESPACES}/{TARGET}/serviceaccounts/{ACCOUNT}/token", "POST", {
        "apiVersion": "authentication.k8s.io/v1", "kind": "TokenRequest",
        "spec": {"expirationSeconds": 600},
    })
    return data["status"]["token"]


def enroll(api, registry, folder):
    def namespace(name):
        reply = api.request(NAMESPACES, "POST", {
            "apiVersion": "v1", "kind": "Namespace", "metadata": {"name": name}})
        return reply["metadata"]["uid"]

    def config(namespace, data):
        reply = api.request(f"{NAMESPACES}/{namespace}/configmaps", "POST", {
            "apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": PROFILE}, "data": data})
        return reply["metadata"]

    namespace(CONTROL)
    uid = namespace(TARGET)
    sample = load(folder / "snapshots" / (CLUSTER + ".json"))["payload"]
    source = config(CONTROL, {"profile.json": json.dumps(sample["profile"]),
                              "observations.json": json.dumps(sample["observation"])})
    projection = config(TARGET, {})
    system = api.request(NAMESPACES + "/kube-system")["metadata"]
    registry["clusters"][CLUSTER].update({
        "endpoint": api.endpoint, "caSha256": "sha256:" + sha256(api.ca.read_bytes()).hexdigest(),
        "kubeSystemUid": system["uid"], "sourceUid": source["uid"]})
    registry["targets"]["qa"].update({"namespaceUid": uid, "projectionUid": projection["uid"]})
    install_authorization(api)
    return {CLUSTER: source["resourceVersion"]}


class ProtectedFixture(Fixture):
    def start_command(self, target):
        return {**super().start_command(target), "executor": "github-812-1"}

    def approve_signed(self, predecessor, pins):
        # Replace the synthetic release used by the local baseline with the
        # actual test-signed manifest and trusted-root digest for revision two.
        review = load(self.waves.folder / "0001.json")["proposal"]["review"]["payload"]
        old = predecessor["subject"]["release"]
        entry = review["releases"]["qa"]
        require(entry == old, "unexpected previous allocation")
        from fixture import allocation
        suffix = allocation(old["registryUid"], old["sequence"] + 1)
        entry.update({**pins, "expectedGeneration": old["generation"],
                      "generation": "g" + suffix, "transition": "t" + suffix,
                      "sequence": old["sequence"] + 1})
        self.revision += 1
        at = now()
        review.update({"revision": self.revision, "issuedAt": at, "expiresAt": at + 600,
                       "retainUntil": at + 4200})
        signed = self.waves.sign("review", "delivery-review", review)
        self.waves.submit({"command": "review", "review": signed})
        self.review_digest = digest(review)
        return self.reserve("qa")


def prepare_descriptor(api, drill, pending):
    folder = drill.output
    write(folder / "ticket.json", pending["ticket"])
    files = {k: str(pending[k]) for k in ("platform", "wavePolicy", "waveDatabase",
                                           "fencePolicy", "fenceDatabase")}
    write(folder / "invocation.json", {
        **files, "release": str(folder / "original/qa/release"),
        "catalog": str(folder / "original/catalog.json"), "snapshots": str(folder / "snapshots"),
        "ticket": str(folder / "ticket.json"), "activationPermit": pending["permitId"],
        "identityPolicy": str(folder / "identity.json"), "clusterCa": str(api.ca),
        # The test replaces these with paths to the per-attempt TLS issuer.
        "idTokenFile": str(folder / "absent-token"), "providerCa": str(folder / "absent-ca"),
    })
    current = api.request(PROJECTED)
    require(current["metadata"]["uid"] == pending["binding"]["projectionUid"],
            "projection replaced before publication")
    current["data"] = {"projection.json": json.dumps(pending["projection"])}
    api.request(PROJECTED, "PUT", current)
    api.identities["probe"] = token(api)
    for _ in range(80):
        observed = api.request(PROJECTED, user="probe", expect=(200, 403))
        if observed.get("kind") == "ConfigMap":
            break
        time.sleep(.05)
    else:
        raise RuntimeError("bootstrap read role did not propagate")
    api.request(PROJECTED + "?dryRun=All", "PUT", observed, user="probe", expect=(403,))
    return str(folder / "invocation.json")


def exercise(binary, aps, api, output):
    def prepare(registry, folder):
        return enroll(api, registry, folder)

    with ProtectedFixture(aps, output, prepare=prepare) as drill:
        compiled = output / "original/qa"
        probe(binary, "seal", str(compiled))
        predecessor = drill.activate("qa")["ticket"]
        pending = drill.approve_signed(predecessor, load(compiled / "pins.json"))
        invocation = prepare_descriptor(api, drill, pending)
        data = {"descriptor": invocation, "predecessor": predecessor}
        api.identities["probe"] = token(api)
        with overgrant(api, "probe", "kube-system", "list", "secrets", subject=SUBJECT):
            probe(binary, "overgrant", {**data, "credential": token(api)})
        probe(binary, "authorized", {**data, "credential": token(api)})
        # Keep the still-valid projection but change the canonical observation.
        source = api.request(SOURCE)
        sample = json.loads(source["data"]["observations.json"])
        sample["nodesReadySchedulable"] -= 1
        source["data"]["observations.json"] = json.dumps(sample)
        api.request(SOURCE, "PUT", source)
        probe(binary, "changed_source", {**data, "credential": token(api)})
        drill.freeze("qa")
        probe(binary, "frozen", {**data, "credential": ""})
        return {"kubernetes": api.request("/version")["gitVersion"],
                "target": "qa", "bootstrap": "verified", "overgrant": "denied", "projectionWrite": 403,
                "release": "test-signed", "issuer": "synthetic", "provider": "loopback TLS",
                "registry": "simulated predecessor", "sourceDrift": "denied", "freeze": "denied",
                "workloadDeployed": False, "deliveryAudit": drill.waves.audit()["replayed"]}


if __name__ == "__main__":
    test_binary = executable()
    with tempfile.TemporaryDirectory() as work, control_plane() as server:
        print(json.dumps(exercise(test_binary, ROOT / "target/debug/aps", server, Path(work))))
