"""Exercise protected activation up to bootstrap with a disposable loopback API."""
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time

sys.dont_write_bytecode = True
from fixture import Fixture, lab_observer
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
ISSUED = "qa-issued"
EXECUTOR = {"kind": "ServiceAccount", "name": ISSUED, "namespace": CONTROL}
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


def executor(api):
    # A real second identity and an empty UID anchor. The bootstrap credential
    # can request a token only for this account, which has no writer roles.
    scope = f"{NAMESPACES}/{CONTROL}"
    sa = api.request(scope + "/serviceaccounts", "POST", {
        "apiVersion": "v1", "kind": "ServiceAccount", "metadata": {"name": ISSUED},
        "automountServiceAccountToken": False,
    })
    anchor = api.request(scope + "/secrets", "POST", {
        "apiVersion": "v1", "kind": "Secret", "metadata": {"name": ISSUED}, "type": "Opaque"})
    policy = {"schemaVersion": "apsides.dev/deployment-identity/v2",
              "serviceAccountName": ISSUED, "serviceAccountUid": sa["metadata"]["uid"],
              "bindingSecretName": ISSUED, "bindingSecretUid": anchor["metadata"]["uid"],
              "domainId": TARGET, "clusterBinding": CLUSTER, "lifetimeSeconds": 600,
              "audience": "https://kubernetes.default.svc"}
    name = "apsides-deploy-identity-" + TARGET
    api.request(scope + "/configmaps", "POST", {
        "apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": name},
        "data": {"state.json": json.dumps(policy)}})
    group = "rbac.authorization.k8s.io"
    root = f"/apis/{group}/v1/namespaces/{CONTROL}"
    meta = {"apiVersion": group + "/v1", "metadata": {"name": ISSUED}}
    api.request(root + "/roles", "POST", {
        **meta, "kind": "Role", "rules": [
            {"apiGroups": [""], "resources": [resource], "resourceNames": [item], "verbs": [verb]}
            for verb, resource, item in (("get", "configmaps", name), ("get", "secrets", ISSUED),
                                          ("get", "serviceaccounts", ISSUED),
                                          ("create", "serviceaccounts/token", ISSUED))]})
    api.request(root + "/rolebindings", "POST", {
        **meta, "kind": "RoleBinding", "subjects": [SUBJECT],
        "roleRef": {"kind": "Role", "name": ISSUED, "apiGroup": group}})
    api.identities["issued-probe"] = token(api, CONTROL, ISSUED)


def config_versions(api):
    return {(ns, obj["metadata"]["name"]): (obj["metadata"]["uid"], obj["metadata"]["resourceVersion"])
            for ns in (CONTROL, TARGET)
            for obj in api.request(f"{NAMESPACES}/{ns}/configmaps")["items"]}


def token(api, namespace=TARGET, account=ACCOUNT):
    data = api.request(f"{NAMESPACES}/{namespace}/serviceaccounts/{account}/token", "POST", {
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
    executor(api)
    return {CLUSTER: lab_observer(api, SOURCE, source["uid"])}


class ProtectedFixture(Fixture):
    def start_command(self, target):
        return {**super().start_command(target), "executor": "github-812-1"}

    def _approve_signed(self, review):
        self.revision += 1
        at = now()
        review.update({"revision": self.revision, "issuedAt": at, "expiresAt": at + 600,
                       "retainUntil": at + 4200})
        signed = self.waves.sign("review", "delivery-review", review)
        self.waves.submit({"command": "review", "review": signed})
        self.review_digest = digest(review)
        self.approved = review

    def stage_signed(self, binary):
        """Seal two actual manifests from the same IR. Keep separate custody pins."""
        from copy import deepcopy
        from custody import preserve
        from fixture import allocation
        folder = self.output / "original/qa"
        probe(binary, "seal", str(folder))
        self.trust = folder / "trust.json"
        self.custody = {key: preserve(self, "qa", key, release=folder / name, trust=self.trust)
                        for key, name in (("previous", "alternate"), ("current", "release"))}
        review = load(self.waves.folder / "0001.json")["proposal"]["review"]["payload"]
        prior = load(self.custody["previous"]["receipt"])["payload"]["archive"]["artifact"]
        entry = review["releases"]["qa"]
        entry.update({k: prior[k] for k in ("releaseDigest", "trustPolicyDigest")})
        self._approve_signed(review)
        predecessor = self.activate("qa")["ticket"]
        require(predecessor["subject"]["release"] == entry, "unexpected previous allocation")

        review = deepcopy(self.approved)
        entry = review["releases"]["qa"]
        pins = load(folder / "pins.json")
        require(pins["releaseDigest"] != prior["releaseDigest"], "predecessor must differ")
        suffix = allocation(entry["registryUid"], entry["sequence"] + 1)
        entry.update({**pins, "expectedGeneration": entry["generation"],
                      "generation": "g" + suffix, "transition": "t" + suffix,
                      "sequence": entry["sequence"] + 1})
        self._approve_signed(review)
        return predecessor, self.reserve("qa")


def prepare_descriptor(api, drill, pending):
    from custody import probe_archives
    folder = drill.output
    write(folder / "ticket.json", pending["ticket"])
    probe_archives(drill, pending["ticket"])
    files = {k: str(pending[k]) for k in ("platform", "wavePolicy", "waveDatabase",
                                           "fencePolicy", "fenceDatabase")}
    write(folder / "invocation.json", {
        **files, "release": str(folder / "original/qa/release"),
        "catalog": str(folder / "original/catalog.json"), "snapshots": str(folder / "snapshots"),
        "ticket": str(folder / "ticket.json"), "activationPermit": pending["permitId"],
        "identityPolicy": str(folder / "identity.json"), "clusterCa": str(api.ca),
        "placement": str(folder / "placement.json"), "retention": str(folder / "retention.json"),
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
        predecessor, pending = drill.stage_signed(binary)
        invocation = prepare_descriptor(api, drill, pending)
        data = {"descriptor": invocation, "predecessor": predecessor}
        from placement import checks as placement_checks
        placement = placement_checks(api, drill, pending, invocation, lambda: probe(
            binary, "insufficient_capacity", {**data, "credential": ""}))
        from custody_checks import checks as custody_checks
        custody = custody_checks(drill, invocation)
        api.identities["probe"] = token(api)
        with overgrant(api, "probe", "kube-system", "list", "secrets", subject=SUBJECT):
            probe(binary, "overgrant", {**data, "credential": token(api)})
        prior = config_versions(api)
        with overgrant(api, "issued-probe", "kube-system", "list", "secrets", subject=EXECUTOR):
            probe(binary, "issued_overgrant", {**data, "credential": token(api)})
        require(prior == config_versions(api), "issued grant failure changed protected state")
        probe(binary, "authorized", {**data, "credential": token(api)})
        require(prior == config_versions(api), "access probes changed protected state")
        from recovery import resume
        recovery = resume(drill, pending, invocation)
        probe(binary, "recovery", {**data, "credential": token(api)})
        require(prior == config_versions(api), "recovery with no native transition changed protected state")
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
                "issuedOvergrant": "denied", "executor": "bound", "protectedWrites": 0,
                "placement": placement, "recovery": recovery, "custody": custody,
                "release": "test-signed", "issuer": "synthetic", "provider": "loopback TLS",
                "registry": "simulated predecessor", "sourceDrift": "denied", "freeze": "denied",
                "workloadDeployed": False, "deliveryAudit": drill.waves.audit()["replayed"]}


if __name__ == "__main__":
    test_binary = executable()
    with tempfile.TemporaryDirectory() as work, control_plane() as server:
        print(json.dumps(exercise(test_binary, ROOT / "target/debug/aps", server, Path(work))))
