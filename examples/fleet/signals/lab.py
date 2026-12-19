"""Send a fleet-compiled handler through an enforced, disposable API server."""
from copy import deepcopy
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "lab"))
from admission import (APP, CONTROL, NS, ROLE, USERS, Fixture, account, bootstrap, control_plane,
                       held, identity, ports, prepare, register, stop, write)
from demo import CATALOG

MAPS = NS + APP + "/configmaps"
INPUT = MAPS + "/catalogue"
OUTPUT = MAPS + "/catalogue-revision"
DEPLOYMENTS = "/apis/apps/v1/namespaces/" + APP + "/deployments"
SHOP = DEPLOYMENTS + "/shop"
A, B = sha256(b"A").hexdigest(), sha256(b"B").hexdigest()
CHECKPOINT = "apsides.dev/handler-input-revision"
REVISION = "apsides.dev/revision"


def runtime(op, **kwargs):
    print(json.dumps(dict(op=op, **kwargs)), flush=True)
    return json.loads(input())


def grant(api, name, reader):
    path = "/apis/" + ROLE + "/v1/namespaces/" + APP
    role = "get-signals-" + name
    api.request(path + "/roles", "POST", {
        "apiVersion": ROLE + "/v1", "kind": "Role", "metadata": {"name": role},
        "rules": [{"apiGroups": [""], "resources": ["configmaps"], "verbs": ["get"],
                   "resourceNames": ["catalogue", "catalogue-revision"]}]})
    api.request(path + "/rolebindings", "POST", {
        "apiVersion": ROLE + "/v1", "kind": "RoleBinding", "metadata": {"name": role},
        "roleRef": {"apiGroup": ROLE, "kind": "Role", "name": role},
        "subjects": [{"kind": "ServiceAccount", "name": reader, "namespace": CONTROL}]})


def enroll(api, writer, active, *, grant_reader=True):
    grant(api, "verifier", "profile-verifier")
    if grant_reader:
        grant(api, "writer", active["serviceAccount"])
    obj = api.request(MAPS, "POST", {
        "apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "catalogue"},
        "data": {"schema": "1", "digest": A}})
    user, uid = account(api, "signal-catalogue", APP, [{
        "apiGroups": [""], "resources": ["configmaps"],
        "resourceNames": ["catalogue"], "verbs": ["get", "update"]}])
    writer["signals"] = {"publishers": {"refresh-input": {
        "account": "signal-catalogue", "accountUid": uid, "uid": obj["metadata"]["uid"]}},
        "outputUids": {}}
    write(api.folder / "writer.json", writer)
    return user


def apply(api, url, desired, user, manager):
    current = api.request(url, expect=(200, 404))
    body = deepcopy(desired)
    meta = body["metadata"]
    if current.get("code") == 404:
        meta["resourceVersion"] = api.request(url.rsplit("/", 1)[0])["metadata"]["resourceVersion"]
    else:
        meta.update({key: current["metadata"][key] for key in ("uid", "resourceVersion")})
    params = "?fieldManager=" + manager + "&fieldValidation=Strict"

    def send(suffix):
        return api.request(url + params + suffix, "PATCH", body, user, expect=(200, 201),
                           content_type="application/apply-patch+yaml")

    send("&dryRun=All")
    stored = send("")
    if stored != api.request(url):
        raise AssertionError("lost admitted write")
    return stored


def exercise(api, drill, active, writer, user, publisher):
    ir = json.loads(Path(writer["ir"]).read_bytes())
    desired = {r["id"]: r["desired"] for r in ir["resources"]}
    output = desired["refresh-result"]
    deployment = desired["deployment-shop"]
    denied = []

    def reject(reason, path, body, actor=user, method="PUT"):
        held(api.request(path + "?dryRun=All", method, body, actor, expect=(403,)))
        denied.append(reason)

    signal = api.request(INPUT, user=publisher)
    reject("inactive generation", INPUT, signal, publisher)
    drill.apply_effect(active)
    # Finishing the simulated fence handoff admits this generation, but no
    # deployment health or activation receipt has been measured for waves.
    drill.finish(active, True)
    reject("wrong publisher", INPUT, signal)
    changed = deepcopy(signal)
    changed["metadata"]["labels"] = {"extra": "label"}
    reject("publisher metadata", INPUT, changed, publisher)
    reject("unreviewed bootstrap", MAPS, {**output, "data": {"digest": A}}, method="POST")
    created = apply(api, OUTPUT, output, user, "apsides-metadata")
    reject("missing output enrollment", OUTPUT, created)
    writer["signals"]["outputUids"]["refresh-result"] = created["metadata"]["uid"]
    write(api.folder / "writer.json", writer)
    reject("missing checkpoint", DEPLOYMENTS, deployment, method="POST")
    reject("incorrect checkpoint", OUTPUT, {**created, "data": {"digest": A}})
    # Verify the additional grant remains get by name only.
    api.request(MAPS, user=identity("verifier"), expect=(403,))
    api.request(NS + APP + "/secrets", user=identity("verifier"), expect=(403,))
    versions, checkpoints, revisions, generations = [], [], [], []
    for i, raw in enumerate([A, A, A.upper(), B, B]):
        if i in (2, 3):
            signal = api.request(INPUT, user=publisher)
            signal["data"]["digest"] = raw
            api.request(INPUT, "PUT", signal, publisher)
            reject("stale output " + str(i), SHOP, api.request(SHOP))
        data = api.request(INPUT, user=user)["data"]
        normalized = runtime("invoke", id="refresh", data=data)
        checkpoint = runtime("checkpoint", id="refresh", data=data)
        if normalized != {"digest": raw.lower()}:
            raise AssertionError("unexpected V8 result")
        body = {"kind": "ConfigMap", "apiVersion": "v1", "data": normalized,
                "metadata": {"namespace": APP, "name": "catalogue-revision", "annotations": checkpoint}}
        if i == 3:
            wrong = api.request(OUTPUT)
            wrong["data"] = normalized
            reject("stale checkpoint", OUTPUT, wrong)
        written = apply(api, OUTPUT, body, user, "apsides-handler-shop")
        if written != apply(api, OUTPUT, output, user, "apsides-metadata"):
            raise AssertionError("metadata reconciliation changed the output")
        stored = api.request(OUTPUT, user=user)
        checkpoints.append(stored["metadata"]["annotations"][CHECKPOINT])
        annotation = runtime("revision", data=stored["data"])
        template = deepcopy(deployment)
        template["spec"]["template"]["metadata"]["annotations"] = annotation
        if i == 0:
            wrong = deepcopy(template)
            wrong["spec"]["template"]["metadata"]["annotations"][REVISION] = "sha256:" + "0" * 64
            reject("forged template", DEPLOYMENTS, wrong, method="POST")
        if i == 3:
            reject("previous template", SHOP, api.request(SHOP))
        current = apply(api, SHOP, template, user, "apsides-workload")
        versions.append(current["metadata"]["resourceVersion"])
        revisions.append(current["spec"]["template"]["metadata"]["annotations"][REVISION])
        generations.append(current["metadata"]["generation"])
    if any(len(set(values)) != 2 or len(set(values[:3])) != 1 or values[3] != values[4]
           for values in (versions, revisions)) or len(set(checkpoints)) != 3:
        raise AssertionError("replay or equivalent values caused churn")
    current = api.request(SHOP)
    signal = api.request(INPUT, user=publisher)
    pin = writer["signals"]["publishers"]["refresh-input"]
    for key, reason in [("accountUid", "replaced publisher"), ("uid", "replaced source")]:
        saved, pin[key] = pin[key], "other-uid"
        write(api.folder / "writer.json", writer)
        reject(reason, INPUT, signal, publisher)
        if key == "uid":
            reject("source replaced before rollout", SHOP, current)
        pin[key] = saved
    writer["signals"]["outputUids"]["refresh-result"] = "other-uid"
    write(api.folder / "writer.json", writer)
    reject("output replaced before rollout", SHOP, current)
    reject("replaced handler output", OUTPUT, stored)
    writer["signals"]["outputUids"]["refresh-result"] = created["metadata"]["uid"]
    write(api.folder / "writer.json", writer)
    api.request(SHOP + "?dryRun=All", "PUT", current, user)
    drill.freeze("qa")
    reject("publisher frozen", INPUT, signal, publisher)
    reject("handler frozen", OUTPUT, stored)
    reject("rollout frozen", SHOP, current)
    if api.request(SHOP) != current or api.request(INPUT) != signal or api.request(OUTPUT) != stored:
        raise AssertionError("hold reached storage")
    state = drill.waves.read()
    if (not state["anchored"] or state["verified"] or "health" in state["progress"]["qa"]
            or set(state["eligible"]).intersection({"stg-eu", "stg-us"})):
        raise AssertionError("unmeasured workload health allowed staging")
    return {"generations": generations, "invocations": len(versions), "checkpoints": 3,
            "staging": "held",
            "rejected": len(denied), "holds": denied, "podReadiness": "not measured"}


def signal_catalog(path):
    catalog = json.loads(CATALOG.read_bytes())
    source = catalog["sources"]["application"]
    source["lockDigest"] = "sha256:" + sha256((HERE / "apsides.lock.json").read_bytes()).hexdigest()
    write(path, catalog)
    return path


def main(aps):
    port, = ports(1)
    path = signal_catalog(Path.cwd() / "signals.json")
    output = Path.cwd() / "drill"
    with control_plane(USERS, webhook_port=port) as api:
        with Fixture(aps, output, prepare=lambda p, d: prepare(api, p, d),
                     source=HERE / "program.tsx", catalog=path) as drill:
            active = drill.reserve("qa")
            user, _, writer = bootstrap(api, port, active, output)
            publisher = enroll(api, writer, active)
            proc = subprocess.Popen([aps, "fleet", "admission", "--config", api.folder / "config.json"],
                                    stdout=subprocess.DEVNULL)
            try:
                register(api, port, proc)
                print("prepared", flush=True)
                report = exercise(api, drill, active, writer, user, publisher)
            finally:
                stop(proc)
    print(json.dumps({"op": "done", "report": report}), flush=True)


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve())
