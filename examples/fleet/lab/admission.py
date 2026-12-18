"""Real AdmissionReview calls from an isolated, mutually authenticated Kubernetes API."""
import argparse
from copy import deepcopy
from hashlib import sha256
import json
from pathlib import Path
import socket
import ssl
import subprocess
import time
from urllib.request import HTTPSHandler, ProxyHandler, Request, build_opener
from urllib.error import URLError

from control_plane import control_plane, ports, stop
from exercise import (CONTROL, HERE, NS, PROFILE, USERS, cm_url, create, identity, resources,
                      role_label, wait_admission)
from demo import ROOT, digest, write
from drill.fixture import Fixture
from webhook import registration

APP = "shop-qa"
PATCH = "application/merge-patch+json"
API = "/apis/admissionregistration.k8s.io/v1/validatingwebhookconfigurations"
ROLE = "rbac.authorization.k8s.io"
DENIED = "Apsides profile admission held this operation"


def prepare(server, registry, output):
    sample = json.loads((output / "snapshots/qa-01.json").read_bytes())["payload"]
    server.apply(HERE / "platform" / "profiles.yaml")
    _, source = create(server, CONTROL, {"profile.json": json.dumps(sample["profile"]),
                                        "observations.json": json.dumps(sample["observation"])})
    namespace, projection = create(server, APP, None)
    role_label(server, CONTROL, "source")
    role_label(server, APP, "projection")
    wait_admission(server)
    access = server.folder / "reader.json"
    write(access, resources([APP]))
    server.apply(access)
    registry["clusters"]["qa-01"].update(endpoint=server.endpoint, sourceUid=source,
        caSha256="sha256:" + sha256(server.ca.read_bytes()).hexdigest(),
        kubeSystemUid=server.request(NS + "kube-system")["metadata"]["uid"])
    registry["targets"]["qa"].update(namespaceUid=namespace, projectionUid=projection)
    return {"qa-01": server.request(cm_url(CONTROL))["metadata"]["resourceVersion"]}


def account(server, name, namespace, rules, home=CONTROL):
    """Real TokenRequest identities with specific fixture permissions."""
    path = NS + home + "/serviceaccounts"
    account = server.request(path, "POST", {"kind": "ServiceAccount", "apiVersion": "v1",
                             "metadata": {"name": name}, "automountServiceAccountToken": False})
    user = "system:serviceaccount:" + home + ":" + name
    token = server.request(path + "/" + name + "/token", "POST", {
        "kind": "TokenRequest", "apiVersion": "authentication.k8s.io/v1",
        "spec": {"audiences": ["https://kubernetes.default.svc"], "expirationSeconds": 600}})
    server.identities[user] = token["status"]["token"]
    rbac = "/apis/" + ROLE + "/v1/namespaces/" + namespace
    meta = {"name": "lab-" + name}
    server.request(rbac + "/roles", "POST", {"apiVersion": ROLE + "/v1", "kind": "Role",
                                              "metadata": meta, "rules": rules})
    server.request(rbac + "/rolebindings", "POST", {"apiVersion": ROLE + "/v1", "kind": "RoleBinding",
        "metadata": meta, "roleRef": {"apiGroup": ROLE, "kind": "Role", "name": meta["name"]},
        "subjects": [{"kind": "ServiceAccount", "name": name, "namespace": home}]})
    return user, account["metadata"]["uid"]


def bootstrap(server, port, active, output):
    source = server.request(cm_url(APP))
    source["data"] = {"projection.json": json.dumps(active["projection"], separators=(",", ":"))}
    server.request(cm_url(APP), "PUT", source, identity("publisher"))
    verbs = ["create", "update", "patch", "delete"]
    user, uid = account(server, active["serviceAccount"], APP, [
        {"apiGroups": [""], "resources": ["services", "configmaps"], "verbs": verbs},
        {"apiGroups": ["apps"], "resources": ["deployments", "deployments/scale"], "verbs": verbs}])
    server.request(NS + CONTROL + "/configmaps", "POST", {"kind": "ConfigMap", "apiVersion": "v1",
                                                          "metadata": {"name": "apsides-cutover-probe"}})
    cutover, cutover_uid = account(server, "profile-cutover", CONTROL, [
        {"apiGroups": [""], "resources": ["configmaps"], "resourceNames": [PROFILE, "apsides-cutover-probe"],
         "verbs": ["update"]}])
    original = output / "original"
    writer = {"subject": active["ticket"]["subject"], "serviceAccountUid": uid,
              "ir": str(original / "qa/artifact/ir.json"), "resolution": str(original / "resolution.json")}
    folder = server.folder
    write(folder / "writer.json", writer)
    (folder / "token").write_text(server.identities[identity("verifier")])
    config = {"listen": f"127.0.0.1:{port}", "clusterCa": str(server.ca),
              "tokenFile": str(folder / "token"), "certificate": str(folder / "server.crt"),
              "privateKey": str(folder / "server.key"), "clientCa": str(folder / "client-ca.crt"),
              "fencePolicy": str(active["fencePolicy"]), "fenceDatabase": str(active["fenceDatabase"]),
              "writers": {APP: str(folder / "writer.json")}, "cutoverAccountUid": cutover_uid}
    write(folder / "config.json", config)
    return user, cutover, writer


def held(status):
    if status.get("code") != 403 or DENIED not in status["message"]:
        raise AssertionError(status.get("message", "expected webhook denial"))


def register(api, port, proc):
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            raise RuntimeError("webhook process failed")
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=1):
                break
        except OSError:
            time.sleep(.05)
    url = f"https://127.0.0.1:{port}/validate"
    client = build_opener(ProxyHandler({}), HTTPSHandler(context=ssl.create_default_context(cafile=str(api.ca))))
    try:
        client.open(Request(url, data=b'{}'), timeout=3)
    except (URLError, OSError) as exc:
        if hasattr(exc, "code"):
            raise AssertionError("unauthenticated client reached HTTP") from exc
    else:
        raise AssertionError("missing client certificate accepted")
    api.request(API, "POST", registration(url, api.ca.read_bytes(), [APP]))
    # Do not grant a cutover exception before the fail-closed guard is serving.
    probe = NS + CONTROL + "/configmaps/apsides-cutover-probe"
    while time.monotonic() < deadline:
        status = api.request(probe + "?dryRun=All", "PUT", api.request(probe),
                             identity("cutover"), expect=(200, 403, 422, 500))
        if DENIED in status.get("message", ""):
            break
        time.sleep(.2)
    else:
        raise AssertionError("publication webhook not enforcing: " + status.get("message", "accepted"))
    api.request(NS + CONTROL, "PATCH", {"metadata": {"labels": {"apsides.dev/epoch-enforced": "true"}}},
                content_type=PATCH)


def unreviewed(body):
    """Changes a legitimate writer could submit alongside reviewed fields."""
    obj = deepcopy(body)
    obj["metadata"].setdefault("annotations", {})["example.com/inject"] = "yes"
    yield obj
    if body["kind"] == "Deployment":
        obj = deepcopy(body)
        obj["spec"]["paused"] = True
        yield obj
        obj = deepcopy(body)
        container = obj["spec"]["template"]["spec"]["containers"][0]
        container["readinessProbe"] = {"exec": {"command": ["/bin/true"]}}
        yield obj
    elif body["kind"] == "ConfigMap":
        yield {**body, "immutable": True}
    elif body["kind"] == "Service":
        obj = deepcopy(body)
        obj["spec"]["publishNotReadyAddresses"] = True
        yield obj


def apply(api, path, body, user):
    # Same conditional server-side apply parameters as platform::conditional_apply_request.
    url = path + "/" + body["metadata"]["name"]
    params = "?fieldManager=apsides-probe&fieldValidation=Strict"
    submitted = deepcopy(body)
    submitted["metadata"]["resourceVersion"] = api.request(path)["metadata"]["resourceVersion"]

    def send(payload, *, dry=True, deny=False):
        return api.request(url + params + ("&dryRun=All" if dry else ""), "PATCH", payload, user,
                           expect=(403,) if deny else (200, 201), content_type="application/apply-patch+yaml")

    send(submitted)
    for extra in unreviewed(submitted):
        held(send(extra, deny=True))
    created = send(submitted, dry=False)
    current = created["metadata"]
    submitted["metadata"].update(uid=current["uid"], resourceVersion=current["resourceVersion"])
    send(submitted)
    for extra in unreviewed(submitted):
        held(send(extra, deny=True))
    if send(submitted, dry=False) != created or api.request(url) != created:
        raise AssertionError("unchanged apply was not quiescent")
    return url


def check_writes(api, paths, resources, user):
    controller, _ = account(api, "deployment-controller", APP, [
        {"apiGroups": ["apps"], "resources": ["deployments"], "verbs": ["update"]}], "kube-system")
    for resource in resources:
        path, body = paths[resource["kind"]], resource["desired"]
        api.request(path + "?dryRun=All", "POST", body, user)
        for extra in unreviewed(body):
            held(api.request(path + "?dryRun=All", "POST", extra, user, (403,)))
        if resource["kind"] == "Service":
            fixed = deepcopy(body)
            fixed["spec"]["clusterIP"] = "10.96.0.75"
            held(api.request(path + "?dryRun=All", "POST", fixed, user, (403,)))
        url = apply(api, path, body, user)
        stored = api.request(url)
        api.request(url + "?dryRun=All", "PUT", stored, user)
        for extra in unreviewed(stored):
            held(api.request(url + "?dryRun=All", "PUT", extra, user, (403,)))
        if api.request(url) != stored:
            raise AssertionError("a rejected write reached storage")
        if resource["kind"] == "Deployment":
            obj = deepcopy(stored)
            obj["metadata"].setdefault("annotations", {})["deployment.kubernetes.io/revision"] = "1"
            held(api.request(url + "?dryRun=All", "PUT", obj, user, (403,)))
            held(api.request(url + "?dryRun=All", "PUT", next(unreviewed(obj)), controller, (403,)))
            updated = api.request(url, "PUT", obj, controller)
            api.request(url + "?dryRun=All", "PUT", updated, user)


def check_ca(api, path, user):
    publisher, _ = account(api, "root-ca-cert-publisher", APP, [
        {"apiGroups": [""], "resources": ["configmaps"], "verbs": ["create", "update"]}], "kube-system")
    ca = {"kind": "ConfigMap", "apiVersion": "v1", "metadata": {"name": "kube-root-ca.crt"}}
    held(api.request(path + "?dryRun=All", "POST", ca, user, (403,)))
    obj = api.request(path, "POST", ca, publisher)
    held(api.request(path + "/kube-root-ca.crt?dryRun=All", "PUT", obj, user, (403,)))
    api.request(path + "/kube-root-ca.crt?dryRun=All", "PUT", obj, publisher)


def exercise(api, user, cutover, writer, active, drill):
    folder = api.folder
    resources = json.loads(Path(writer["ir"]).read_bytes())["resources"]
    paths = {"Deployment": "/apis/apps/v1/namespaces/" + APP + "/deployments",
             "Service": NS + APP + "/services", "ConfigMap": NS + APP + "/configmaps"}
    svc = paths["Service"] + "/shop"
    desired = next(r["desired"] for r in resources if r["kind"] == "Service")
    # A pending activation has no authority to act as the active generation.
    held(api.request(paths["Service"] + "?dryRun=All", "POST", desired, user, expect=(403,)))
    drill.apply_effect(active)
    drill.complete(active)
    held(api.request(paths["Service"] + "?dryRun=All", "POST", desired, expect=(403,)))
    for field in ("serviceAccountUid", "ir"):
        write(folder / "writer.json", {**writer, field: "wrong"})
        held(api.request(paths["Service"] + "?dryRun=All", "POST", desired, user, expect=(403,)))
    write(folder / "writer.json", writer)
    check_writes(api, paths, resources, user)
    obj = api.request(svc)
    api.request(svc, "PUT", obj, user)
    held(api.request(svc, "PATCH", {"spec": {"selector": {"app": "peer"}}}, user, (403,), PATCH))
    held(api.request(svc, "DELETE", user=user, expect=(403,)))
    broken = api.request(cm_url(APP))
    good = deepcopy(broken["data"])
    broken["data"]["projection.json"] = "{}"
    broken = api.request(cm_url(APP), "PUT", broken, identity("publisher"))
    held(api.request(svc, "PUT", api.request(svc), user, expect=(403,)))
    broken["data"] = good
    api.request(cm_url(APP), "PUT", broken, identity("publisher"))
    source = cm_url(CONTROL)
    next_source = api.request(source)
    profile = json.loads(next_source["data"]["profile.json"])
    profile["profileRevision"] += 1
    next_source["data"]["profile.json"] = json.dumps(profile)
    held(api.request(source, "PUT", next_source, cutover, expect=(403,)))
    drill.freeze("qa")
    check_ca(api, paths["ConfigMap"], user)
    held(api.request(svc, "PUT", api.request(svc), user, expect=(403,)))
    held(api.request(source, "PUT", next_source, cutover, expect=(403,)))
    lane = drill.fence("qa")
    lane.apply("drain", "drain", target="qa", publicationId="drill-cutover",
               proof=drill.proof("qa", ["qa", "drill-cutover"]))
    # A signed stable change still requires an observation for that revision.
    held(api.request(source, "PUT", next_source, cutover, expect=(403,)))
    observation = json.loads(next_source["data"]["observations.json"])
    observation["profileRevision"] = profile["profileRevision"]
    next_source["data"]["observations.json"] = json.dumps(observation)
    other = deepcopy(next_source)
    other["data"]["profile.json"] = json.dumps({**profile, "region": "wrong"})
    held(api.request(source, "PUT", other, cutover, expect=(403,)))
    applied = api.request(source, "PUT", next_source, cutover)
    if digest(json.loads(applied["data"]["profile.json"])) != digest(profile):
        raise AssertionError("wrong source publication")
    held(api.request(svc, "PUT", api.request(svc), user, expect=(403,)))
    if api.request(svc)["spec"]["selector"] != {"app": "shop"}:
        raise AssertionError("unauthorized mutation reached storage")


def main(aps):
    port, = ports(1)
    with control_plane(USERS, webhook_port=port) as api:
        output = api.folder / "drill"
        with Fixture(aps, output, prepare=lambda p, d: prepare(api, p, d)) as drill:
            active = drill.reserve("qa")
            user, cutover, writer = bootstrap(api, port, active, output)
            proc = subprocess.Popen([aps, "fleet", "admission", "--config", api.folder / "config.json"])
            try:
                register(api, port, proc)
                exercise(api, user, cutover, writer, active, drill)
            finally:
                stop(proc)
            status = api.request(NS + APP + "/services/shop", "PUT",
                                 api.request(NS + APP + "/services/shop"), user, expect=(500,))
            if "failed calling webhook" not in status["message"]:
                raise AssertionError("absent guard did not hold")
    print("PASS  Kubernetes mTLS admission, generation, scoped writes, projection, drain and source cutover")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--aps", type=Path, default=ROOT / "target/debug/aps")
    main(parser.parse_args().aps.resolve())
