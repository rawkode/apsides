"""Exercise the continuous runtime and Deployment controller on a disposable API."""
from contextlib import contextmanager
import json
import os
from pathlib import Path
import subprocess
import sys
from urllib.error import URLError
from urllib.parse import parse_qs, urlsplit
from urllib.request import ProxyHandler, build_opener

from lab import (A, B, APP, CONTROL, CHECKPOINT, DEPLOYMENTS, HERE, INPUT, MAPS, NS,
                 OUTPUT, REVISION, ROLE, SHOP, USERS, Fixture, account, apply, enroll,
                 ports, prepare, register, signal_catalog, stop, write)
from admission import configure, put_projection
from demo import ROOT

sys.path.insert(0, str(HERE.parent / "scheduling"))
from components import require, scheduled_api, until

NAME = "production::tests::signal_loop::reconcile_signals"
CONTROLS = NS + CONTROL + "/configmaps"
SETS = DEPLOYMENTS.rsplit("/", 1)[0] + "/replicasets"


def runtime_binary():
    build = subprocess.check_output(["cargo", "test", "--locked", "-p", "runtime", "--lib",
                                     "--no-run", "--message-format=json"], cwd=ROOT, text=True)
    matches = [m["executable"] for m in map(json.loads, build.splitlines())
               if m.get("reason") == "compiler-artifact" and m.get("executable")
               and m["target"]["name"] == "runtime" and m["profile"]["test"]]
    require(len(matches) == 1, "expected one runtime test binary")
    return [matches[0], NAME, "--ignored", "--exact", "--nocapture"]


def rules(capabilities, namespace):
    items = []
    for c in capabilities:
        if c["namespace"] != namespace:
            continue
        require(not c["subresource"] and c["resource"] in ("configmaps", "deployments", "services"),
                "unexpected runtime permission")
        item = {"apiGroups": [c["apiGroup"]], "resources": [c["resource"]], "verbs": [c["verb"]]}
        if c["names"]:
            item["resourceNames"] = c["names"]
        items.append(item)
    return items


def generation(api, drill, active, port):
    put_projection(api, APP, active["projection"])
    folder = drill.output / "original"
    artifact = folder / "qa/artifact"
    capabilities = json.loads((artifact / "capabilities.json").read_bytes())["capabilities"]
    name = active["serviceAccount"]
    user, uid = account(api, name, APP, rules(capabilities, APP))
    role = "/apis/" + ROLE + "/v1/namespaces/" + CONTROL
    api.request(role + "/roles", "POST", {"kind": "Role", "apiVersion": ROLE + "/v1",
                "metadata": {"name": name}, "rules": rules(capabilities, CONTROL)})
    api.request(role + "/rolebindings", "POST", {"kind": "RoleBinding", "apiVersion": ROLE + "/v1",
                "metadata": {"name": name}, "roleRef": {"apiGroup": ROLE, "kind": "Role", "name": name},
                "subjects": [{"kind": "ServiceAccount", "namespace": CONTROL, "name": name}]})
    writer = {"subject": active["ticket"]["subject"], "serviceAccountUid": uid,
              "ir": str(artifact / "ir.json"), "resolution": str(folder / "resolution.json")}
    configure(api, port, active, {APP: api.folder / "writer.json"})
    publisher = enroll(api, writer, active, grant_reader=False)
    api.request(MAPS, user=user, expect=(403,))
    api.request(NS + APP + "/secrets", user=user, expect=(403,))
    return writer, user, publisher, capabilities


def install(api, active, writer, user, command, status_port, capabilities):
    ir = json.loads(Path(writer["ir"]).read_bytes())
    output, = [r["desired"] for r in ir["resources"] if r["id"] == "refresh-result"]
    created = apply(api, OUTPUT, output, user, "apsides-" + APP)
    output_uid = created["metadata"]["uid"]
    writer["signals"]["outputUids"]["refresh-result"] = output_uid
    write(api.folder / "writer.json", writer)
    release = active["ticket"]["subject"]["release"]
    write(api.folder / "lab.json", {"artifact": str(Path(writer["ir"]).parent),
          "serviceAccount": active["serviceAccount"], "outputUid": output_uid,
          "apiPort": urlsplit(api.endpoint).port, "statusPort": status_port,
          **{k: release[k] for k in ("generation", "transition", "releaseDigest", "irDigest")}})
    subprocess.run(command, cwd=api.folder, env=environment(api, "bootstrap"),
                   stdout=subprocess.DEVNULL, check=True, timeout=15)
    docs = json.loads((api.folder / "bootstrap.json").read_bytes())
    require(docs["permissions"] == capabilities, "unexpected permissions in role")
    for key in ("policy", "activation", "inventory"):
        name = "apsides-" + key + "-" + APP
        record = api.request(CONTROLS, "POST", {"apiVersion": "v1", "kind": "ConfigMap",
                             "metadata": {"name": name}, "data": {"state.json": json.dumps(docs[key])}})
        if key == "activation":
            docs["inventory"].update(activationUid=record["metadata"]["uid"],
                                     activationResourceVersion=record["metadata"]["resourceVersion"])
    (api.folder / "api.crt").write_bytes(api.ca.read_bytes())
    with (api.folder / "writer.token").open("x") as f:
        os.fchmod(f.fileno(), 0o600)
        f.write(api.identities[user])


def release_field(api, command):
    """Exercise SSA ownership without granting any extra rights to the signal runtime."""
    api.request("/api/v1/namespaces", "POST",
                {"kind": "Namespace", "apiVersion": "v1", "metadata": {"name": "workload"}})
    user, _ = account(api, "check-release", "workload", [{
        "apiGroups": [""], "resources": ["configmaps"], "resourceNames": ["config"],
        "verbs": ["list", "patch"]}])
    url = NS + "workload/configmaps/config"
    item = {"kind": "ConfigMap", "apiVersion": "v1", "metadata": {"name": "config", "namespace": "workload"}}
    apply(api, url, {**item, "data": {"value": "approved", "shared": "A"}}, "lab-admin", "apsides-example")
    initial = apply(api, url, {**item, "data": {"shared": "A"}}, "lab-admin", "peer")

    def owners(obj):
        return {m["manager"] for m in obj["metadata"]["managedFields"]
                if "f:shared" in m["fieldsV1"].get("f:data", {})}
    require(owners(initial) == {"peer", "apsides-example"}, "expected a co-owned field")
    with (api.folder / "shared.token").open("x") as f:
        os.fchmod(f.fileno(), 0o600)
        f.write(api.identities[user])
    subprocess.run(command, cwd=api.folder, env=environment(api, "release-field"),
                   stdout=subprocess.DEVNULL, check=True, timeout=15)
    released = api.request(url)
    require(owners(released) == {"peer"} and released["data"] == initial["data"],
            "unchanged payload hid a field ownership transfer")
    final = apply(api, url, {**item, "data": {"shared": "B"}}, "lab-admin", "peer")
    require(final["data"] == {"value": "approved", "shared": "B"} and owners(final) == {"peer"},
            "peer could not change released field without force")


def environment(api, mode):
    return {"APSIDES_SIGNAL_LAB": str(api.folder), "APSIDES_SIGNAL_MODE": mode,
            "HOME": str(api.folder), "PATH": os.defpath}


@contextmanager
def controller(api, command, port):
    proc = subprocess.Popen(command, cwd=api.folder, env=environment(api, "run"), stdout=subprocess.DEVNULL)
    client = build_opener(ProxyHandler({}))
    latest = {}

    def status():
        require(proc.poll() is None, "controller exited before shutdown")
        try:
            with client.open(f"http://127.0.0.1:{port}/status", timeout=2) as response:
                latest.update(json.load(response))
                return latest
        except URLError:
            return {}

    try:
        until(lambda: status().get("phase") == "ready", "controller did not reach Ready", 25)
        yield status
    except Exception:
        print("Last controller diagnostics", json.dumps(latest), file=sys.stderr)
        for line in (api.folder / "deployments.log").read_text().splitlines()[-14:]:
            event = json.loads(line)
            print(event["verb"], event["responseStatus"]["code"], event["requestURI"], file=sys.stderr)
        raise
    finally:
        stop(proc)
    require(proc.returncode == 0, "controller did not shut down cleanly")


def writes(api, user):
    events = []
    for line in (api.folder / "deployments.log").read_text().splitlines():
        record = json.loads(line)
        if record["user"]["username"] != user:
            continue
        url = urlsplit(record["requestURI"])
        require(url.path == SHOP and record["stage"] == "ResponseComplete", "unexpected deployment write")
        require(record["responseStatus"]["code"] in (200, 201), "failed Deployment preflight or write")
        if "dryRun" not in parse_qs(url.query):
            events.append(record["responseStatus"]["code"])
    return events


def snapshot(api, user):
    deployment = api.request(SHOP)
    revision = deployment["spec"]["template"]["metadata"]["annotations"][REVISION]
    replicas = api.request(SETS)["items"]
    for rs in replicas:
        owner, = rs["metadata"]["ownerReferences"]
        require(owner["uid"] == deployment["metadata"]["uid"] and owner["controller"], "wrong ReplicaSet owner")
    revisions = [rs["spec"]["template"]["metadata"]["annotations"][REVISION] for rs in replicas]
    return {"generation": deployment["metadata"]["generation"], "revision": revision,
            "replicaRevisions": sorted(revisions),
            "replicaSets": sorted(rs["metadata"]["uid"] for rs in replicas),
            "writes": writes(api, user)}


def settle(api, user, status, expected, generation):
    def converged():
        state = status()
        if state.get("phase") != "ready" or api.request(OUTPUT).get("data", {}).get("digest") != expected:
            return False
        current = snapshot(api, user)
        if (current["generation"] != generation or len(current["replicaSets"]) != generation
                or current["revision"] not in current["replicaRevisions"]):
            return False
        return current
    current = until(converged, "rollout did not settle", 20)
    rounds = status()["reconciliations"]
    until(lambda: status().get("reconciliations", 0) >= rounds + 3, "no further cycles")
    end = snapshot(api, user)
    require(status()["phase"] == "ready" and end == current,
            f"unstable rollout during settled cycles: {current} -> {end}")
    return current


def publish(api, publisher, raw):
    signal = api.request(INPUT, user=publisher)
    signal["data"]["digest"] = raw
    return api.request(INPUT, "PUT", signal, publisher)


def checkpoint(api):
    return api.request(OUTPUT)["metadata"]["annotations"][CHECKPOINT]


def exercise(api, publisher, user, command, port):
    with controller(api, command, port) as status:
        initial = settle(api, user, status, A, 1)
        publish(api, publisher, B)
        changed = settle(api, user, status, B, 2)
        previous = checkpoint(api)
        publish(api, publisher, B)
        replay = settle(api, user, status, B, 2)
        require(checkpoint(api) == previous and replay == changed, "identical replay wrote the Deployment")
        publish(api, publisher, B.upper())
        until(lambda: checkpoint(api) != previous, "equivalent edit missed its checkpoint")
        equivalent = settle(api, user, status, B, 2)
        require(equivalent == changed, "normalized input changed rollout")
        last = api.request(OUTPUT)["metadata"]["resourceVersion"]
    with controller(api, command, port) as status:
        restarted = settle(api, user, status, B, 2)
        require(restarted == changed and api.request(OUTPUT)["metadata"]["resourceVersion"] == last,
                "restart mutated a settled output or Deployment")
        require(status()["handlers"][0]["lastRunMillisAgo"] is None, "replayed a checkpointed handler")
        publish(api, publisher, "malformed")
        until(lambda: status()["handlers"][0]["lastErrorCode"], "missing failed handler diagnosis")
        require(status()["phase"] == "degraded" and snapshot(api, user) == changed
                and api.request(OUTPUT)["metadata"]["resourceVersion"] == last,
                "failed handler published a partial change")
    # No watcher is alive for this edit. Recovery must relist and checkpoint
    # the normalized equivalent without writing a new Deployment.
    publish(api, publisher, B)
    with controller(api, command, port) as status:
        recovered = settle(api, user, status, B, 2)
        require(recovered == changed and checkpoint(api) == previous
                and api.request(OUTPUT)["metadata"]["resourceVersion"] != last,
                "relist did not commit the missed input without rollout")
    require(snapshot(api, user) == changed, "Deployment changed during shutdown")
    require(changed["replicaRevisions"] == sorted([initial["revision"], changed["revision"]]),
            "ReplicaSet revision did not follow effective data")
    require(initial["revision"] != changed["revision"] and initial["writes"] == [201]
            and changed["writes"] == [201, 200], "expected one creation and exactly one rollout")
    require(not api.request(SHOP).get("status", {}).get("availableReplicas"), "unproved availability")
    return {"generations": [s["generation"] for s in (initial, changed, replay, equivalent, restarted)],
            "replicaSets": len(changed["replicaSets"]), "writes": changed["writes"],
            "restart": "quiet", "handler": "checkpointed", "promotion": "held",
            "invalidInput": "held", "missedEdit": "relisted", "failedDeploymentRequests": 0}


def run():
    command = runtime_binary()
    aps = ROOT / "target/debug/aps"
    port, diagnostics = ports(2)
    with scheduled_api(USERS, webhook_port=port, audit_deployments=True) as api:
        catalog = signal_catalog(api.folder / "signals.json")
        with Fixture(aps, api.folder / "drill", prepare=lambda p, d: prepare(api, p, d),
                     source=HERE / "program.tsx", catalog=catalog) as drill:
            api.request(NS + APP + "/serviceaccounts", "POST",
                        {"kind": "ServiceAccount", "apiVersion": "v1", "metadata": {"name": "default"}})
            active = drill.reserve("qa")
            writer, user, publisher, capabilities = generation(api, drill, active, port)
            proc = subprocess.Popen([aps, "fleet", "admission", "--config", api.folder / "config.json"],
                                    stdout=subprocess.DEVNULL)
            try:
                register(api, port, proc)
                drill.apply_effect(active)
                drill.finish(active, True)
                install(api, active, writer, user, command, diagnostics, capabilities)
                release_field(api, command)
                result = exercise(api, publisher, user, command, diagnostics)
                result["sharedOwnership"] = "released"
                drill.waves.submit(drill.start_command("stg-eu"), reject="no predecessor health")
                return result
            finally:
                stop(proc)


if __name__ == "__main__":
    print(json.dumps(run()))
