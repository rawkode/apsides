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
from exercise import (CONTROL, HERE, NS, PROFILE, USERS, cli, cm_url, create, identity, resources,
                      role_label, wait_admission)
from demo import ROOT, digest, write
from drill.fixture import Fixture, lab_observer
from webhook import registration

APP = "shop-qa"
PATCH = "application/merge-patch+json"
API = "/apis/admissionregistration.k8s.io/v1/validatingwebhookconfigurations"
ROLE = "rbac.authorization.k8s.io"
DENIED = "Apsides profile admission held this operation"


def prepare(server, registry, output, *, cluster="qa-01", targets=("qa",)):
    sample = json.loads((output / "snapshots" / (cluster + ".json")).read_bytes())["payload"]
    server.apply(HERE / "platform" / "profiles.yaml")
    _, source = create(server, CONTROL, {"profile.json": json.dumps(sample["profile"]),
                                        "observations.json": json.dumps(sample["observation"])})
    role_label(server, CONTROL, "source")
    names = []
    for name in targets:
        entry = registry["targets"][name]
        if entry["clusterBinding"] != cluster:
            raise AssertionError("unrelated cluster")
        names.append(entry["namespace"])
        namespace, projection = create(server, entry["namespace"], None)
        role_label(server, entry["namespace"], "projection")
        entry.update(namespaceUid=namespace, projectionUid=projection)
    wait_admission(server)
    access = server.folder / "reader.json"
    write(access, resources(names))
    server.apply(access)
    registry["clusters"][cluster].update(endpoint=server.endpoint, sourceUid=source,
        caSha256="sha256:" + sha256(server.ca.read_bytes()).hexdigest(),
        kubeSystemUid=server.request(NS + "kube-system")["metadata"]["uid"])
    return {cluster: lab_observer(server, cm_url(CONTROL), source, user=identity("telemetry"))}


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


def put_projection(server, namespace, projection):
    source = server.request(cm_url(namespace))
    source["data"] = {"projection.json": json.dumps(projection, separators=(",", ":"))}
    result = server.request(cm_url(namespace), "PUT", source, identity("publisher"))
    if result["metadata"]["uid"] != projection["payload"]["binding"]["projectionUid"]:
        raise AssertionError("replaced projection")


def generation(server, active, original, *, probes=False):
    """Make a real, generation-specific TokenRequest identity for this API."""
    target = active["ticket"]["subject"]["target"]
    namespace = active["binding"]["namespace"]
    # Negative-control permissions for the static policy tests only.
    verbs = ["create", "update", "patch", "delete"] if probes else ["get", "patch"]
    workloads = ["deployments", "deployments/scale"] if probes else ["deployments"]
    user, uid = account(server, active["serviceAccount"], namespace, [
        {"apiGroups": [""], "resources": ["services", "configmaps"], "verbs": verbs},
        {"apiGroups": ["apps"], "resources": workloads, "verbs": verbs}])
    writer = {"subject": active["ticket"]["subject"], "serviceAccountUid": uid,
              "ir": str(original / target / "artifact/ir.json"),
              "resolution": str(original / "resolution.json")}
    return user, writer


def replace_writer(path, writer):
    temporary = path.with_suffix(".next")
    write(temporary, writer)
    temporary.replace(path)


def configure(server, port, active, writers):
    server.request(NS + CONTROL + "/configmaps", "POST", {"kind": "ConfigMap", "apiVersion": "v1",
                                                          "metadata": {"name": "apsides-cutover-probe"}})
    cutover, cutover_uid = account(server, "profile-cutover", CONTROL, [
        {"apiGroups": [""], "resources": ["configmaps"], "resourceNames": [PROFILE, "apsides-cutover-probe"],
         "verbs": ["update"]}])
    folder = server.folder
    (folder / "token").write_text(server.identities[identity("verifier")])
    config = {"listen": f"127.0.0.1:{port}", "clusterCa": str(server.ca),
              "tokenFile": str(folder / "token"), "certificate": str(folder / "server.crt"),
              "privateKey": str(folder / "server.key"), "clientCa": str(folder / "client-ca.crt"),
              "fencePolicy": str(active["fencePolicy"]), "fenceDatabase": str(active["fenceDatabase"]),
              "writers": {ns: str(path) for ns, path in writers.items()}, "cutoverAccountUid": cutover_uid}
    write(folder / "config.json", config)
    return cutover


def bootstrap(server, port, active, output):
    namespace = active["binding"]["namespace"]
    put_projection(server, namespace, active["projection"])
    user, writer = generation(server, active, output / "original", probes=True)
    path = server.folder / "writer.json"
    replace_writer(path, writer)
    cutover = configure(server, port, active, {namespace: path})
    return user, cutover, writer


def publish_epoch(api, drill, target, applied):
    """Witness only the source version actually admitted and read back."""
    cluster = drill.registry["targets"][target]["clusterBinding"]
    prior = drill.registry["clusters"][cluster]
    profile = json.loads(applied["data"]["profile.json"])
    drill.registry["clusters"][cluster] = {
        **prior, "epoch": prior["epoch"] + 1, "profileRevision": profile["profileRevision"],
        "profileDigest": digest(profile)}
    write(drill.platform, drill.registry)
    token = api.folder / "reader"
    token.write_text(api.identities[identity("reader")])
    captured = cli(drill.aps, api, drill.output, cluster, "capture", "reader",
                   signing_key=drill.secrets / (cluster + ".der"))
    if (captured["payload"]["resourceVersion"] != applied["metadata"]["resourceVersion"]
            or captured["payload"]["profile"] != profile):
        raise AssertionError("source moved during publication")
    lane = drill.fence(target)
    state = lane.apply("publisher", "publish", publicationId="drill-cutover", snapshot=captured)
    if state["epoch"] != captured["payload"]["epoch"] or state.get("frozen") is not None:
        raise AssertionError("publication did not advance the epoch")
    drill.snapshots[cluster] = captured
    write(drill.output / "snapshots" / (cluster + ".json"), captured)


def refresh_projection(api, drill, target):
    cluster = drill.registry["targets"][target]["clusterBinding"]
    projected = drill.projection(target)
    namespace = drill.registry["targets"][target]["namespace"]
    put_projection(api, namespace, projected)
    verified = cli(drill.aps, api, drill.output, target, "verify", "verifier",
                   cluster=cluster, token=api.folder / "token")
    if verified["profileDigest"] != projected["payload"]["binding"]["profileDigest"]:
        raise AssertionError("live projection not verified against source")
    drill.project(target, projected)


def held(status):
    if status.get("code") != 403 or DENIED not in status["message"]:
        raise AssertionError(status.get("message", "expected webhook denial"))


def register(api, port, proc, namespaces=(APP,)):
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
    api.request(API, "POST", registration(url, api.ca.read_bytes(), list(namespaces)))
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


def probe_changes(body):
    """Change reviewed probes and try adding valid probes where none were approved."""
    original = body["spec"]["template"]["spec"]["containers"][0]
    for field in ("readinessProbe", "livenessProbe", "startupProbe"):
        if field not in original:
            obj = deepcopy(body)
            app = obj["spec"]["template"]["spec"]["containers"][0]
            app[field] = {"httpGet": {"path": "/", "port": original["ports"][0]["containerPort"]}}
            yield obj

    for field, changed in (
            ("readinessProbe", None),
            ("livenessProbe", None),
            ("readinessProbe", {"exec": {"command": ["/bin/true"]}}),
            ("readinessProbe", {"httpGet": {"host": "other.invalid"}}),
            ("readinessProbe", {"httpGet": {"path": "/elsewhere"}}),
            ("livenessProbe", {"httpGet": {"port": 8080}}),
            ("livenessProbe", {"httpGet": {"scheme": "HTTPS"}}),
            ("livenessProbe", {"httpGet": {"httpHeaders": [{"name": "X-Test", "value": "yes"}]}}),
            ("readinessProbe", {"periodSeconds": 30}),
            ("livenessProbe", {"periodSeconds": 10}),
            ("livenessProbe", {"failureThreshold": 1})):
        if field not in original:
            continue
        obj = deepcopy(body)
        app = obj["spec"]["template"]["spec"]["containers"][0]
        if changed is None:
            del app[field]
        elif "httpGet" in changed:
            app[field]["httpGet"].update(changed["httpGet"])
        elif "exec" in changed:
            app[field] = changed
        else:
            app[field].update(changed)
        yield obj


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
        # An omitted history limit defaults to 10. Change the effective value.
        obj["spec"]["revisionHistoryLimit"] = 9 if body["spec"].get("revisionHistoryLimit", 10) == 10 else 10
        yield obj
        yield from probe_changes(body)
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

    def check_dry_run():
        admitted = send(submitted)
        if body["kind"] == "Deployment" and "revisionHistoryLimit" not in body["spec"]:
            explicit = deepcopy(submitted)
            explicit["spec"]["revisionHistoryLimit"] = 10
            if any(obj["spec"]["revisionHistoryLimit"] != 10 for obj in (admitted, send(explicit))):
                raise AssertionError("omitted and explicit history limits must agree on the server default")
        for extra in unreviewed(submitted):
            held(send(extra, deny=True))

    check_dry_run()
    created = send(submitted, dry=False)
    current = created["metadata"]
    submitted["metadata"].update(uid=current["uid"], resourceVersion=current["resourceVersion"])
    check_dry_run()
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
            spec = stored["spec"]
            app = spec["template"]["spec"]["containers"][0]
            if (spec["revisionHistoryLimit"] != 3 or app["readinessProbe"]["periodSeconds"] != 10
                    or app["livenessProbe"]["periodSeconds"] != 30
                    or app["livenessProbe"]["httpGet"] != {"port": "http", "path": "/", "scheme": "HTTP"}):
                raise AssertionError("reviewed probe settings or Kubernetes defaults changed")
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


def confirm_service(api, drill, active):
    # This lab can establish the Service UID and activation. It cannot
    # observe Pod readiness or authorize the next promotion wave.
    svc = NS + active["binding"]["namespace"] + "/services/shop"
    uid = api.request(svc)["metadata"]["uid"]
    receipt = drill.readback(active, service_uid=uid)
    drill.record_activation(active, receipt)
    if drill.waves.read()["verified"]:
        raise AssertionError("activation replaced health")


def deny_stale_projection(drill, target):
    entry = drill.waves.read(command="preview", target=target)["requestedSubject"]
    binding = drill.plan["targets"][target]["input"]["profile"]
    plan = {"generation": entry["revision"], "planDigest": digest(entry), "bindingDigest": digest(binding)}
    drill.fence(target).apply("review", "approve", target=target, plan=plan,
                              reject="profile or projection stale")


def patch_current(api, path, obj, user, *, deny=False):
    url = path + "/" + obj["metadata"]["name"]
    current = api.request(url)
    meta = current["metadata"]
    body = deepcopy(obj)
    body["metadata"].update(uid=meta["uid"], resourceVersion=meta["resourceVersion"])
    query = url + "?fieldManager=apsides-probe&fieldValidation=Strict"
    options = {"content_type": "application/apply-patch+yaml"}
    if deny:
        held(api.request(query + "&dryRun=All", "PATCH", body, user, (403,), **options))
        return
    api.request(query + "&dryRun=All", "PATCH", body, user, **options)
    updated = api.request(query, "PATCH", body, user, **options)
    if updated != api.request(url) or updated["metadata"]["uid"] != meta["uid"]:
        raise AssertionError("failed workload read-back")


def restore_qa(api, drill, previous, applied, paths):
    publish_epoch(api, drill, "qa", applied)
    drill.review(drill.admitted_rotation())
    deny_stale_projection(drill, "qa")
    refresh_projection(api, drill, "qa")
    svc = paths["Service"] + "/shop"
    held(api.request(svc, "PUT", api.request(svc), previous, expect=(403,)))
    active = drill.reserve("qa")
    user, writer = generation(api, active, drill.output / "rotated")
    replace_writer(api.folder / "writer.json", writer)
    resources = json.loads(Path(writer["ir"]).read_bytes())["resources"]
    desired = next(r["desired"] for r in resources if r["kind"] == "Service")
    patch_current(api, paths["Service"], desired, user, deny=True)
    drill.apply_effect(active)
    drill.finish(active, True)
    for resource in resources:
        patch_current(api, paths[resource["kind"]], resource["desired"], user)
    held(api.request(svc, "PUT", api.request(svc), previous, expect=(403,)))
    confirm_service(api, drill, active)
    pod = api.request(paths["Deployment"] + "/shop")["spec"]["template"]["spec"]
    if pod["containers"][0]["env"][0]["value"] != "https://shop.next.qa.example.com":
        raise AssertionError("new QA profile did not reach the template")
    drill.waves.audit()
    return user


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
    drill.finish(active, True)
    held(api.request(paths["Service"] + "?dryRun=All", "POST", desired, expect=(403,)))
    for field in ("serviceAccountUid", "ir"):
        write(folder / "writer.json", {**writer, field: "wrong"})
        held(api.request(paths["Service"] + "?dryRun=All", "POST", desired, user, expect=(403,)))
    write(folder / "writer.json", writer)
    check_writes(api, paths, resources, user)
    confirm_service(api, drill, active)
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
    profile["routing"]["dnsZone"] = "next.qa.example.com"
    next_source["data"]["profile.json"] = json.dumps(profile)
    held(api.request(source, "PUT", next_source, cutover, expect=(403,)))
    drill.freeze("qa", profile)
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
    return restore_qa(api, drill, user, applied, paths)


def main(aps):
    port, = ports(1)
    with control_plane(USERS, webhook_port=port) as api:
        output = api.folder / "drill"
        with Fixture(aps, output, prepare=lambda p, d: prepare(api, p, d),
                     rotation=("qa-01", "next.qa.example.com")) as drill:
            active = drill.reserve("qa")
            user, cutover, writer = bootstrap(api, port, active, output)
            proc = subprocess.Popen([aps, "fleet", "admission", "--config", api.folder / "config.json"])
            try:
                register(api, port, proc)
                user = exercise(api, user, cutover, writer, active, drill)
            finally:
                stop(proc)
            status = api.request(NS + APP + "/services/shop", "PATCH",
                                 {"spec": {"selector": {"app": "shop"}}}, user, (500,), PATCH)
            if "failed calling webhook" not in status["message"]:
                raise AssertionError("absent guard did not hold")
    print("PASS  Kubernetes mTLS admission, generation, scoped writes, projection, drain, witnessed cutover and reactivation")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--aps", type=Path, default=ROOT / "target/debug/aps")
    main(parser.parse_args().aps.resolve())
