"""One API, two live preview namespaces, one concurrent enrollment and a zone change."""
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import subprocess

from admission import (CONTROL, NS, ROOT, USERS, Fixture, apply, cm_url, configure, confirm_service,
                       control_plane, create, deny_stale_projection, digest, generation, held,
                       patch_current, ports, prepare, publish_epoch, put_projection,
                       refresh_projection, register, replace_writer, role_label, stop)
from journal import load, now, require, timed

CLUSTER = "preview-01"
FIRST, SECOND, LATE = "pr-142", "pr-143", "pr-144"
MEMBERS = (FIRST, SECOND)


def paths(namespace):
    return {"Deployment": "/apis/apps/v1/namespaces/" + namespace + "/deployments",
            "ConfigMap": NS + namespace + "/configmaps", "Service": NS + namespace + "/services"}


def provision_late(api):
    ns = "shop-pr-144-" + digest(["example/shop", 144, 1])[7:19]
    uid, projection = create(api, ns, None)
    role_label(api, ns, "projection")
    return {"namespace": ns, "namespaceUid": uid, "projectionUid": projection,
            "domain": ns, "lifecycle": 1, "validUntil": now() + 1800}


def blocked(api, ns):
    # A namespace with a reserved projection and no enrolled writer must
    # reject even the lab administrator's application ConfigMap dry-run.
    path = paths(ns)["ConfigMap"]
    obj = {"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"namespace": ns, "name": "probe"}}
    held(api.request(path + "?dryRun=All", "POST", obj, expect=(403,)))


def workload(api, user, writer, *, bootstrap=False):
    ir = load(Path(writer["ir"]))
    ns = ir["domain"]["namespace"]
    urls = paths(ns)
    for resource in ir["resources"]:
        path = urls[resource["kind"]]
        if bootstrap:
            apply(api, path, resource["desired"], user)
        else:
            patch_current(api, path, resource["desired"], user)
    return api.request(urls["Deployment"] + "/shop")


def check_writer(api, user, writer, deny):
    ir = load(Path(writer["ir"]))
    service = next(r["desired"] for r in ir["resources"] if r["kind"] == "Service")
    patch_current(api, paths(ir["domain"]["namespace"])["Service"], service, user, deny=deny)


def rotate(api, drill, cutover, late, originals):
    lane = drill.fence(FIRST)
    # Both previews have active releases. Interrupt the second one's next
    # reservation after quiescence, before its simulated registry dispatch.
    drill.review(drill.original, retain=[FIRST])
    pending = drill.reserve(SECOND)
    enrollment = {"target": LATE, "member": late}
    raced = lane.sign("membership", "profile-command", timed(
        expected=lane.state["head"], operation={"action": "enroll", **enrollment}))
    url = cm_url(CONTROL)
    next_source = api.request(url)
    profile = json.loads(next_source["data"]["profile.json"])
    profile["profileRevision"] += 1
    profile["routing"]["dnsZone"] = "next.preview.example.com"
    sample = json.loads(next_source["data"]["observations.json"])
    sample["profileRevision"] = profile["profileRevision"]
    next_source["data"] = {"profile.json": json.dumps(profile), "observations.json": json.dumps(sample)}
    frozen = drill.freeze(FIRST, profile)
    require(frozen["frozen"]["cohort"] == list(MEMBERS), "unexpected cohort")
    lane.submit({"command": "apply", "request": raced}, reject="stale profile command")
    lane.apply("membership", "enroll", **enrollment, reject="profile frozen")
    for target in MEMBERS:
        check_writer(api, *originals[target], deny=True)

    def drain(target, reject=None):
        lane.apply("drain", "drain", target=target, publicationId="drill-cutover",
                   proof=drill.proof(target, ["drill-cutover", target]), reject=reject)

    drain(FIRST)
    drain(SECOND, "reservation not drained")
    held(api.request(url, "PUT", next_source, cutover, (403,)))
    drill.finish(pending, False)
    proof = drill.drained(pending)
    drill.waves.submit({"command": "abandon", "drain": proof})
    held(api.request(url, "PUT", next_source, cutover, (403,)))
    drain(SECOND)
    applied = api.request(url, "PUT", next_source, cutover)
    publish_epoch(api, drill, FIRST, applied)
    lane.apply("membership", "enroll", **enrollment)
    blocked(api, late["namespace"])
    for target in MEMBERS:
        check_writer(api, *originals[target], deny=True)
    drill.review(drill.admitted_rotation())
    for target in MEMBERS:
        deny_stale_projection(drill, target)
    # The signed projection is still within its wall-clock lifetime. Its
    # previous epoch alone is enough to block both admission and approval.
    delayed = drill.projections[SECOND]
    binding = delayed["payload"]["binding"]
    require(delayed["payload"]["expiresAt"] > now(), "stale projection control expired too early")
    lane.apply("observer", "project", target=SECOND, namespaceUid=binding["namespaceUid"],
               objectUid=binding["projectionUid"], projection=delayed,
               reject="projection differs from approved binding")
    return lane


def exercise(api, drill, active, writers, originals, late, cutover):
    for reservation in active.values():
        drill.apply_effect(reservation)
        drill.finish(reservation, True)
    with ThreadPoolExecutor(max_workers=2) as pool:
        tasks = {key: pool.submit(workload, api, *originals[key], bootstrap=True) for key in MEMBERS}
        prior = {key: task.result() for key, task in tasks.items()}
    for key in MEMBERS:
        confirm_service(api, drill, active[key])
    blocked(api, late["namespace"])
    lane = rotate(api, drill, cutover, late, originals)
    fresh = {}
    report = {}
    for key in MEMBERS:
        refresh_projection(api, drill, key)
        check_writer(api, *originals[key], deny=True)
        current = drill.reserve(key)
        user, writer = generation(api, current, drill.output / "rotated")
        replace_writer(writers[key], writer)
        check_writer(api, user, writer, deny=True)
        drill.apply_effect(current)
        drill.finish(current, True)
        result = workload(api, user, writer)
        confirm_service(api, drill, current)
        check_writer(api, *originals[key], deny=True)
        fresh[key] = user, writer
        ns = current["binding"]["namespace"]
        host = ns + ".next.preview.example.com"
        url = result["spec"]["template"]["spec"]["containers"][0]["env"][0]["value"]
        require(result["metadata"]["uid"] == prior[key]["metadata"]["uid"]
                and result["metadata"]["generation"] == prior[key]["metadata"]["generation"] + 1
                and url == "https://" + host, "incorrect preview rollout")
        report[key] = {"hostname": host, "generation": result["metadata"]["generation"]}
        if key == FIRST:
            check_writer(api, user, writer, deny=False)
            check_writer(api, *originals[SECOND], deny=True)
            deny_stale_projection(drill, SECOND)
            require(api.request(paths(prior[SECOND]["metadata"]["namespace"])["Deployment"] +
                                "/shop") == prior[SECOND], "delayed deployment changed")
    check_writer(api, *fresh[FIRST], deny=False)
    state = lane.read()
    require(state["epoch"] == 2 and state["targets"][LATE]["active"] is None
            and all(state["targets"][t]["active"]["generation"] == 3 for t in MEMBERS),
            "unexpected profile membership")
    blocked(api, late["namespace"])
    return {"epoch": state["epoch"], "targets": report, "pendingActivation": "abandoned",
            "lateEnrollment": "fenced then enrolled without writer", "staleProjection": "held",
            "drain": "simulated", "readiness": "unmeasured", "audit": drill.waves.audit()}


def run(aps):
    port, = ports(1)
    with control_plane(USERS, webhook_port=port) as api:
        output = api.folder / "delivery"
        with Fixture(aps, output, rotation=(CLUSTER, "next.preview.example.com"), prepare=lambda p, d: prepare(
                api, p, d, cluster=CLUSTER, targets=MEMBERS)) as drill:
            late = provision_late(api)
            active = {t: drill.reserve(t) for t in MEMBERS}
            writers = {t: api.folder / (t + ".json") for t in MEMBERS}
            originals = {}
            bindings = {}
            for t in MEMBERS:
                ns = active[t]["binding"]["namespace"]
                put_projection(api, ns, active[t]["projection"])
                originals[t] = generation(api, active[t], output / "original", probes=True)
                replace_writer(writers[t], originals[t][1])
                bindings[ns] = writers[t]
            cutover = configure(api, port, active[FIRST], bindings)
            proc = subprocess.Popen([aps, "fleet", "admission", "--config", api.folder / "config.json"],
                                    stdout=subprocess.DEVNULL)
            try:
                register(api, port, proc, [*bindings, late["namespace"]])
                return exercise(api, drill, active, writers, originals, late, cutover)
            finally:
                stop(proc)


if __name__ == "__main__":
    print(json.dumps(run(ROOT / "target/debug/aps"), indent=2))
