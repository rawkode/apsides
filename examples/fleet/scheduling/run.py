"""Compare a signed fleet preflight with decisions of kube-scheduler on synthetic Nodes."""
from copy import deepcopy
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory

from components import ROOT, require, scheduled_api, until

sys.path.insert(0, str(ROOT / "examples/fleet/drill"))
from activation import (CLUSTER, TARGET, ProtectedFixture, enroll, executable, prepare_descriptor,
                        probe)
from journal import attestation, digest, load, now, write
from placement import headroom, report

NODES = "/api/v1/nodes"
NS = "/api/v1/namespaces/" + TARGET
APPS = "/apis/apps/v1/namespaces/" + TARGET
PODS = NS + "/pods"
DEPLOYMENTS = APPS + "/deployments"
ZONE = "topology.kubernetes.io/zone"


def set_nodes(api, fragmented):
    for i in range(5):
        name = "lab-" + str(i)
        path = NODES + "/" + name
        if fragmented:
            api.request(NODES, "POST", {"apiVersion": "v1", "kind": "Node",
                        "metadata": {"name": name, "labels": {ZONE: "a" if i % 2 else "b"}},
                        "spec": {"unschedulable": i == 4}})
        node = api.request(path)
        # Keep total available CPU and memory constant, changing only how they are distributed.
        cpu, memory = ("10m", "16Mi")
        if fragmented and i < 4:
            cpu, memory = ("20m", "0") if i % 2 else ("0", "32Mi")
        capacity = {"cpu": cpu, "memory": memory, "pods": "1"}
        node["status"] = {"capacity": capacity, "allocatable": capacity,
                          "conditions": [{"type": "Ready", "status": "True"}]}
        node = api.request(path + "/status", "PUT", node)
        # There is no node lifecycle controller. Complete synthetic enrollment.
        node["spec"].pop("taints", None)
        api.request(path, "PUT", node)


def quantity(text, unit):
    if text == "0":
        return 0
    require(text.endswith(unit) and text[:-len(unit)].isdigit(), "unmeasured resource unit")
    return int(text[:-len(unit)])


def inventory(api, before=None):
    require(not api.request("/api/v1/pods")["items"], "expected an empty disposable cluster")
    entries, versions = [], {}
    for node in api.request(NODES)["items"]:
        meta, spec, status = node["metadata"], node["spec"], node["status"]
        require(not spec.get("taints") and not meta.get("deletionTimestamp"), "unstable lab Node")
        require([c["status"] for c in status["conditions"] if c["type"] == "Ready"] == ["True"],
                "lab Node is not Ready")
        available = status["allocatable"]
        require(available["pods"] == "1", "unexpected pod budget")
        versions[meta["uid"]] = meta["resourceVersion"]
        entries.append({"id": digest(meta["uid"]), "zone": meta["labels"][ZONE],
                        "readySchedulable": not spec.get("unschedulable", False),
                        "blockingTaint": False, "eligible": True,
                        "resources": headroom(quantity(available["cpu"], "m"),
                                              quantity(available["memory"], "Mi"), 1)})
    require(len(versions) == len(entries) == 5 and sum(e["readySchedulable"] for e in entries) == 4,
            "changed node count")
    if before is not None:
        require(before.keys() == versions.keys(), "replaced Node")
    totals = [sum(e["resources"]["remaining"][key] for e in entries if e["readySchedulable"])
              for key in ("cpuMilli", "memoryMi", "pods")]
    require(totals == [40, 64, 4], "capacity totals changed")
    return entries, versions


def attest(drill, sample):
    folder = drill.output
    path = folder / "measured.json"
    write(path, sample)
    key = drill.secrets / (CLUSTER + ".der")
    options = {"--platform": drill.platform, "--ticket": folder / "ticket.json",
               "--snapshot": folder / "snapshots" / (CLUSTER + ".json"), "--target": "qa",
               "--cluster": CLUSTER, "--sample": path, "--signing-key": key}

    def collect(overrides):
        args = [part for item in {**options, **overrides}.items() for part in item]
        return subprocess.run([drill.aps, "fleet", "attest-placement", *args],
                              timeout=10, capture_output=True)

    for change in ({"--cluster": "stg-eu"}, {"--target": "stg-us"},
                   {"--signing-key": drill.secrets / "stg-eu.der"},
                   {"--snapshot": folder / "snapshots/stg-eu.json"}):
        denied = collect(change)
        require(denied.returncode != 0 and not denied.stdout
                and sample["nodes"][0]["id"].encode() not in denied.stderr, "wrong authority signed sample")
    for invalid in ({"ticketDigest": digest("other")}, {"nodes": sample["nodes"][:-1]},
                    {"observedAt": now() + 25}, {"observationDigest": digest("old")}):
        write(path, {**sample, **invalid})
        denied = collect({})
        require(denied.returncode != 0 and not denied.stdout, "invalid placement accepted")
    write(path, sample)
    accepted = collect({})
    require(accepted.returncode == 0, "trusted collector refused measurement")
    envelope = json.loads(accepted.stdout)
    require(envelope == attestation(key, "placement", sample), "unexpected signed measurement")
    return envelope


def placement(api, drill, pending, invocation, held, previous=None):
    ticket = pending["ticket"]
    entries, versions = inventory(api, previous)
    sample = report(ticket, drill.snapshots[CLUSTER])
    sample["nodes"] = entries
    evidence = attest(drill, sample)
    write(drill.output / "placement.json", evidence)
    result = subprocess.run([drill.aps, "fleet", "preflight", "--context", invocation],
                            capture_output=True, timeout=12)
    decision = json.loads(result.stdout)
    assessment = decision["assessment"]
    expected = ["insufficient-slots", "insufficient-zones"] if held else []
    require((result.returncode != 0) == held and assessment["holds"] == expected
            and assessment["ticketDigest"] == digest(ticket) and assessment["evidenceDigest"] == digest(evidence)
            and assessment["eligibleSlots"] == (0 if held else 4)
            and assessment["replicas"] + assessment["surge"] == 2 and now() < decision["validUntil"]
            and inventory(api)[1] == versions, "invalid scheduler preflight")
    return versions, decision["validUntil"]


def scheduled(pod):
    return next((c for c in pod["status"].get("conditions", []) if c["type"] == "PodScheduled"), {})


def footprint(spec):
    require(len(spec["containers"]) == 1 and not spec.get("initContainers")
            and not spec.get("overhead") and not spec.get("resources"), "unsupported pod shape")
    container, = spec["containers"]
    return digest([container["name"], container["image"], container["resources"]])


def verify_workload(obj, approved):
    spec = obj["spec"]
    if obj["kind"] in ("Deployment", "ReplicaSet"):
        require(spec["replicas"] == 1, "unapproved replica count")
        spec = spec["template"]["spec"]
    else:
        require(obj["kind"] == "Pod", "unexpected workload kind")
    require(footprint(spec) == approved, "unreviewed image or resources")


def submit(api, path, pin, deadline, approved):
    start = now()
    plan = load(path)
    require(digest(plan) == pin, "stale plan")
    workload, = [r["desired"] for r in plan["resources"] if r["kind"] == "Deployment"]
    verify_workload(workload, approved)
    require(start <= now() < deadline, "expired before scheduling probe")
    deployed = api.request(DEPLOYMENTS, "POST", workload)
    verify_workload(deployed, approved)
    return deployed


def negative_control(api, spec, approved):
    # An independent Pod probe with no owner or workload labels, never a deployment.
    probe_pod = api.request(PODS, "POST", {"apiVersion": "v1", "kind": "Pod",
                            "metadata": {"name": "fragmented-probe"}, "spec": deepcopy(spec)})
    verify_workload(probe_pod, approved)
    path = PODS + "/fragmented-probe"

    def unschedulable():
        live = api.request(path)
        require(live["metadata"]["uid"] == probe_pod["metadata"]["uid"]
                and not live["spec"].get("nodeName"), "fragmented Pod bound or replaced")
        verify_workload(live, approved)
        condition = scheduled(live)
        if condition.get("status") == "False" and condition.get("reason") == "Unschedulable":
            reason = condition["message"]
            require("Insufficient cpu" in reason and "Insufficient memory" in reason,
                    "unexpected scheduling refusal")
            return live
        return None

    refused = until(unschedulable, "missing scheduler refusal")
    api.request(path, "DELETE", {"kind": "DeleteOptions", "apiVersion": "v1",
                "gracePeriodSeconds": 0, "preconditions": {
                    key: refused["metadata"][key] for key in ("uid", "resourceVersion")}})
    require(not api.request(DEPLOYMENTS)["items"] and not api.request(PODS)["items"],
            "negative control left a workload")


def owned(obj, parent):
    refs = [item for item in obj["metadata"].get("ownerReferences", []) if item.get("controller")]
    return len(refs) == 1 and refs[0]["uid"] == parent["metadata"]["uid"]


def rollout(api, deployed, node_ids, approved):
    def bound():
        replicas, pods = (api.request(path)["items"] for path in (APPS + "/replicasets", PODS))
        if not replicas or not pods:
            return False
        require(len(replicas) == len(pods) == 1 and owned(replicas[0], deployed)
                and owned(pods[0], replicas[0]), "unexpected controller ownership")
        pod = pods[0]
        node = pod["spec"].get("nodeName")
        if not node or scheduled(pod).get("status") != "True":
            return False
        chosen = api.request(NODES + "/" + node)
        meta = chosen["metadata"]
        require(node_ids.get(meta["uid"]) == meta["resourceVersion"]
                and not chosen["spec"].get("unschedulable"), "unapproved node binding")
        # Typed collection items omit TypeMeta on Kubernetes JSON responses.
        verify_workload({"kind": "ReplicaSet", **replicas[0]}, approved)
        verify_workload({"kind": "Pod", **pod}, approved)
        state = api.request(DEPLOYMENTS + "/shop")
        verify_workload(state, approved)
        if state["status"].get("observedGeneration") != deployed["metadata"]["generation"]:
            return False
        require(state["metadata"]["uid"] == deployed["metadata"]["uid"]
                and state["status"].get("availableReplicas", 0) == 0
                and pod["status"]["phase"] == "Pending", "unexpected workload state")
        return True
    until(bound, "approved Deployment did not schedule")


def exercise(api, drill, binary):
    folder = drill.output / "original/qa"
    probe(binary, "seal", str(folder))
    predecessor = drill.activate("qa")["ticket"]
    pending = drill.approve_signed(predecessor, load(folder / "pins.json"))
    invocation = prepare_descriptor(api, drill, pending)
    pin = pending["ticket"]["subject"]["release"]["irDigest"]
    plan = load(folder / "artifact/ir.json")
    require(digest(plan) == pin, "unapproved IR")
    workload, = [r["desired"] for r in plan["resources"] if r["kind"] == "Deployment"]
    require(workload["metadata"]["namespace"] == TARGET, "unexpected namespace")
    api.request(NS + "/serviceaccounts", "POST", {"kind": "ServiceAccount", "apiVersion": "v1",
                "metadata": {"name": "default"}, "automountServiceAccountToken": False})
    before, _ = placement(api, drill, pending, invocation, True)
    approved = footprint(workload["spec"]["template"]["spec"])
    negative_control(api, workload["spec"]["template"]["spec"], approved)
    set_nodes(api, False)
    versions, deadline = placement(api, drill, pending, invocation, False, before)
    deployed = submit(api, folder / "artifact/ir.json", pin, deadline, approved)
    rollout(api, deployed, versions, approved)
    wave = drill.waves.read()
    require(wave["progress"]["qa"]["pending"] == pending["ticket"] and not wave["verified"]
            and not set(wave["eligible"]) & {"stg-eu", "stg-us", "preprod", "prod"},
            "scheduler decision advanced a wave")
    return {"kubernetes": "v1.34.3", "scope": "loopback", "syntheticNodes": 5,
            "eligibleNodes": 4, "sameTicket": True, "sameIR": True, "sameTotals": True,
            "signature": "verified", "rejectedMeasurementsPerLayout": 8,
            "fragmented": {"preflight": "held", "podScheduled": False, "reason": "Unschedulable"},
            "balanced": {"preflight": "fit", "podScheduled": True, "availableReplicas": 0},
            "controllerChain": ["Deployment", "ReplicaSet", "Pod"], "kubelets": 0,
            "ticket": "pending", "staging": "held", "productionTouched": False}


if __name__ == "__main__":
    test_binary = executable()
    with TemporaryDirectory() as work, scheduled_api() as server:
        set_nodes(server, True)
        with ProtectedFixture(ROOT / "target/debug/aps", Path(work),
                              prepare=lambda registry, folder: enroll(server, registry, folder)) as fixture:
            print(json.dumps(exercise(server, fixture, test_binary)))
