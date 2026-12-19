"""D2 and D6. Change only independently signed headroom for a fixed issued ticket."""
from copy import deepcopy
import json
import subprocess

from journal import attestation, digest, now, require, write


def resources(cpu, memory, pods):
    return {"cpuMilli": cpu, "memoryMi": memory, "pods": pods}


def headroom(cpu, memory, pods):
    return {"remaining": resources(cpu, memory, pods), "pending": resources(0, 0, 0)}


def report(ticket, signed):
    source = signed["payload"]
    at = now()
    observation = source["observation"]
    return {"schemaVersion": 1, "ticketDigest": digest(ticket), "snapshotDigest": digest(signed),
            "sourceVersion": source["resourceVersion"], "observationDigest": digest(observation),
            "observedAt": at, "expiresAt": at + 90, "minZones": 1,
            "nodes": [{"id": digest(["node", index]), "zone": "west" if index % 2 == 0 else "east",
                       "readySchedulable": index < observation["nodesReadySchedulable"],
                       "blockingTaint": False, "eligible": True, "resources": headroom(10, 16, 1)}
                      for index in range(observation["nodesTotal"])],
            "quota": headroom(200, 128, 2)}


def checks(api, drill, pending, invocation, reject_before_exchange):
    cluster = pending["binding"]["clusterBinding"]
    path = drill.output / "placement.json"
    key = drill.secrets / (cluster + ".der")
    claim = pending["ticket"]
    sample = report(claim, drill.snapshots[cluster])
    ir = drill.output / "original/qa/artifact/ir.json"
    before = ir.read_bytes()
    require(len(sample["nodes"]) == 5 and claim["subject"]["target"] == "qa", "unexpected fixture")

    def run(data, holds=None, reject=None, tamper=False):
        signed = attestation(key, "placement", deepcopy(data))
        if tamper:
            signed["payload"]["minZones"] += 1
        write(path, signed)
        reply = subprocess.run([drill.aps, "fleet", "preflight", "--context", invocation],
                               timeout=10, text=True, capture_output=True)
        require(all(token not in reply.stdout + reply.stderr for token in api.identities.values())
                and all(node["id"] not in reply.stdout + reply.stderr for node in sample["nodes"]),
                "credential or raw node evidence disclosed")
        if reject:
            require(reply.returncode != 0 and reject in reply.stderr and not reply.stdout,
                    "unsafe capacity proof accepted")
            return
        require((reply.returncode != 0) == bool(holds), "unexpected placement exit")
        result = json.loads(reply.stdout)
        summary = result["assessment"]
        require(now() < result["validUntil"] <= summary["validUntil"], "unsafe preflight lifetime")
        require(summary["holds"] == (holds or []) and summary["surge"] == 1
                and summary["replicas"] == 1 and summary["ticketDigest"] == digest(claim)
                and summary["evidenceDigest"] == digest(signed), "inconsistent capacity decision")
        return summary

    original = run(sample)
    require(original["eligibleSlots"] == 4 and original["quotaSlots"] == 2, "wrong headroom")
    fragmented = deepcopy(sample)
    for index, node in enumerate(fragmented["nodes"]):
        # Aggregate CPU and memory would allow two Pods but no node can host one.
        node["resources"] = headroom(20, 0, 1) if index % 2 else headroom(0, 32, 1)
    require(run(fragmented, ["insufficient-slots", "insufficient-zones"])["eligibleSlots"] == 0,
            "fragmented resources counted as one pool")
    reject_before_exchange()

    constrained = deepcopy(sample)
    constrained["nodes"][0]["blockingTaint"] = True
    constrained["nodes"][1]["eligible"] = False
    constrained["nodes"][2]["resources"]["pending"] = resources(0, 0, 1)
    require(run(constrained, ["insufficient-slots"])["eligibleSlots"] == 1,
            "surge, taint or pending work ignored")
    quota = deepcopy(sample)
    quota["quota"]["pending"] = resources(1, 0, 0)
    run(quota, ["insufficient-quota"])
    topology = deepcopy(sample)
    topology["minZones"] = 2
    for node in topology["nodes"]:
        node["zone"] = "west"
    run(topology, ["insufficient-zones"])
    duplicate = deepcopy(sample)
    duplicate["nodes"][1]["id"] = duplicate["nodes"][0]["id"]
    run(duplicate, reject="repeated placement node")
    # Another cluster can use the same key, resourceVersion and observations.
    foreign = deepcopy(drill.snapshots[cluster]["payload"])
    foreign["kubeSystemUid"] = "other-uid"
    other = attestation(key, "environment-snapshot", foreign)
    replacement = {**sample, "snapshotDigest": digest(other)}
    run(replacement, reject="does not match ticket")
    run({**sample, "sourceVersion": "previous"}, reject="does not match ticket")
    run({**sample, "ticketDigest": digest("different ticket")}, reject="does not match ticket")
    run({**sample, "expiresAt": now()}, reject="expired or invalid placement")
    run({**sample, "observedAt": claim["issuedAt"] - 1}, reject="expired or invalid placement")
    run({**sample, "expiresAt": sample["observedAt"] + 121}, reject="expired or invalid placement")
    run({**sample, "observedAt": now() + 50}, reject="expired or invalid placement")
    run({**sample, "observationDigest": digest("unrelated")}, reject="does not match ticket")
    run({**sample, "nodes": sample["nodes"][:-1]}, reject="does not match ticket")
    inconsistent = deepcopy(sample)
    inconsistent["nodes"][0]["readySchedulable"] = False
    run(inconsistent, reject="readiness differs")
    run(sample, reject="signature does not match", tamper=True)
    require(run(sample) == original and ir.read_bytes() == before, "volatile capacity changed release")
    return {"fit": True, "sameIR": True, "sameNodeCount": True, "fragmented": "held",
            "taintsAndQueue": "held", "quota": "held", "topology": "held",
            "exchangeOnHold": 0, "scheduler": "unmeasured"}
