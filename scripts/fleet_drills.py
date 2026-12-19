"""Acceptance checks for the rollback, ownership and routing evidence."""
from pathlib import Path
import re
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "compatibility"))
from pins import LIVE


def check_scheduling(report):
    if report != {
            "kubernetes": "v1.34.3", "scope": "loopback", "syntheticNodes": 5, "eligibleNodes": 4,
            "sameTicket": True, "sameIR": True, "sameTotals": True, "signature": "verified",
            "rejectedMeasurementsPerLayout": 8,
            "fragmented": {"preflight": "held", "podScheduled": False, "reason": "Unschedulable"},
            "balanced": {"preflight": "fit", "podScheduled": True, "availableReplicas": 0},
            "controllerChain": ["Deployment", "ReplicaSet", "Pod"], "kubelets": 0,
            "ticket": "pending", "staging": "held", "productionTouched": False}:
        raise RuntimeError("unverified placement or scheduling decision")


def check_restore(report):
    recovery, gap, audit = report["C7"], report["C8"], report["audit"]
    required = {"audit", "authorization", "facts", "fence", "registry"}
    if (report["drill"] != "C7/C8" or report["scope"] != "local CLI and simulated API"
            or report["productionTouched"] is not False
            or recovery["oldPinsLocallyAnchored"] is not True
            or not required <= set(recovery["mismatches"]) <= required | {"clocks"}
            or any(recovery[key] != "denied" for key in ("dispatch", "wavesWrite", "fenceWrite",
                                                        "changedSnapshot", "changedProjection"))
            or recovery["cache"] != "rebuilt" or recovery["freshReview"] != 3
            or gap != {"unrequestedFork": "denied", "missingIntent": "denied",
                       "auditUnavailable": "denied", "dropped": 1, "workerExit": "SIGKILL",
                       "readBack": "applied", "receipt": "reconciled", "duplicateEffect": "denied"}
            or audit["anchored"] is not True or audit["replayed"] is not True
            or audit["head"]["fleetId"] != "shop-test" or audit["head"]["sequence"] != 8
            or not re.fullmatch("sha256:[0-9a-f]{64}", audit["head"]["checksum"])):
        raise RuntimeError("unverified restoration or audit recovery")


def check_handoff(report):
    samples = [4, 4, 4, 5, 6, 6, 6]
    owners = [["delivery"], ["autoscaler", "delivery"]] + [["autoscaler"]] * 5
    if (report["kubernetes"] != "v1.34.3" or report["passed"] is not True
            or report["replicas"] != samples or report["simulatedAvailable"] != samples
            or report["replicaManagers"] != owners or report["staleWrite"] != 409
            or report["fieldConflict"] != 409 or report["service"] != "unchanged"
            or report["rollback"] != {"generation": 5, "secondHpa": "held", "unready": "held"}
            or report["unsafeOmission"] != {"replicas": [4, 1], "simulatedAvailable": [4, 1]}):
        raise RuntimeError("missing replica ownership control")


def check_edge(report):
    stable = "shop.staging.apsides.test"
    if (report["schemaVersion"] != "apsides.dev/routing-lab/v1" or report["result"] != "passed"
            or report["kubernetes"] != "1.34.3" or report["etcd"] != "3.6.5"
            or report["gatewaySchemaSourceSha256"] != LIVE["envoy.yaml"][1]
            or report["scope"] != "loopback" or report["productionTouched"] is not False
            or set(report["simulated"]) != {"gateway-controller", "ingress-controller",
                                           "service-network", "DNS-provider"}
            or report["D3"] != [{"defaults": count, "implicit": name, "explicit": "lab-approved"}
                                for count, name in enumerate([None, "default-a", "default-z"])]
            or report["denials"] != {"class": 403, "rbac": 4, "wrongHost": 421,
                                     "wrongSan": "rejected", "unapproved": 503}
            or report["dns"] != {"host": stable, "type": "A", "address": "127.0.0.1", "ttl": "60",
                                "authoritative": True, "unchangedUidVersion": True}
            or report["tls"]["san"] != stable or not re.fullmatch("[0-9a-f]{64}", report["tls"]["leafSha256"])
            or not report["httpRouteUid"] or report["requests"] != 13):
        raise RuntimeError("unverified DNS, TLS or explicit class selection")
    blue, green = "shop-blue", "shop-green"
    stale, rejected, approved = "stale acknowledgement", "route rejected", "accepted"
    expected = [(1, blue, approved, blue)] * 4 + [
        (2, green, stale, blue), (2, green, rejected, blue),
        (3, blue, stale, blue), (3, blue, approved, blue),
        (4, green, stale, blue), (4, green, approved, green),
        (5, blue, stale, green), (5, blue, rejected, green), (5, blue, approved, blue),
    ]
    labels = ["defaults-0", "defaults-1", "defaults-2", "class-rejected"]
    for step in ("candidate-rejected", "restore-stable", "cutover", "rollback-rejected"):
        labels.extend([step + "-pending", step])
    samples = report["A6"]
    if [s["step"] for s in samples] != labels + ["rollback"]:
        raise RuntimeError("missing or reordered route probe")
    if ([(s["generation"], s["desired"], s["decision"], s["backend"]) for s in samples] != expected
            or [s["revision"] for s in samples] != ["shop-v1"] * 9 + ["shop-v2"] * 3 + ["shop-v1"]):
        raise RuntimeError("incorrect revision during cutover or rollback")
