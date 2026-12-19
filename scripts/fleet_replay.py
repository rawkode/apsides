"""Require the same command vectors in the model and the dual-engine HTTPS replay."""
from hashlib import sha256
import json
import re


INVOCATIONS = {
    "config": 6, "slo": 8, "supply-chain": 13, "promotion": 8,
    "blue-green": 5, "canary": 7, "preview": 8, "capacity": 4,
    "incident": 9, "migration": 11, "failover": 7, "workflow": 27,
}


def check_vectors(traces, root):
    if traces.keys() != {"snapshot", "routing", "failover"}:
        raise RuntimeError("missing or unexpected replay model")
    for model, records in traces.items():
        cases = json.loads((root / f"{model}.json").read_bytes())
        if [record["name"] for record in records] != list(cases):
            raise RuntimeError(f"unexpected replay cases for {model}")
        for record in records:
            commands = cases[record["name"]]
            encoded = json.dumps(commands, separators=(",", ":"), ensure_ascii=False).encode()
            if (record["steps"] != len(commands)
                    or record["commandSha256"] != sha256(encoded).hexdigest()
                    or record["denied"] != [cmd for cmd in commands if cmd.startswith("!")]):
                raise RuntimeError(f"replay diverged from {model}/{record['name']}")
    return {row["name"]: row["observed"] for records in traces.values() for row in records}


def check_results(observed):
    snapshots = ["normalizedReplay", "watchRecovery", "evidenceExpiry", "candidateBinding"]
    if [[observed[name][key] for key in ("commits", "rollouts", "gates", "checkout", "deploymentUid")]
            for name in snapshots] != [
                [2, 1, 0, "true", 1], [1, 0, 0, "false", 2],
                [0, 0, 1, "false", 1], [0, 0, 1, "false", 1]]:
        raise RuntimeError("incomplete snapshot recovery")
    for name, weights, recovery in (("progressive", [5, 25, 50, 100, 0], "abort"),
                                    ("blueGreen", [100, 0], "rollback-blue")):
        result = observed[name]
        if (result["weights"] != weights or result["observedGreenPer100"] != [0, *weights]
                or result["lastRevision"] != len(weights) + 1 or result["failedInFlight"] != 8
                or result["recovery"] != recovery):
            raise RuntimeError(f"incomplete routing recovery for {name}")
    restored, held = observed["partitionAndFailback"], observed["oldPrimaryAlive"]
    history = [{"position": n, "source_epoch": n} for n in (1, 2)]
    if (restored["epoch"] != 3 or restored["primary"] != "east" or restored["fenced"] is not False
            or restored["east"] != history or restored["west"] != history
            or [a["decision"] for a in restored["assessments"]] != [
                "recommend-failover", "recommend-failover", "recommend-failback"]
            or held != {"epoch": 1, "primary": "east", "east": history[:1],
                        "west": [], "fenced": True, "assessments": []}):
        raise RuntimeError("incomplete failover or missing fence")


def check_replay(report, root):
    if (report["schemaVersion"] != 1 or report["mode"] != "loopback-only"
            or not re.fullmatch("[0-9a-f]{64}", report["irSha256"])
            or report["verified"] != len(INVOCATIONS) or report["invocations"] != INVOCATIONS
            or report["engine"] != {"compared": sum(INVOCATIONS.values()), "rejected": 2}
            or report["requests"] != 2328 or report["isolation"] != {
                "untrustedTLS": "rejected", "missingCredential": 403, "writeToReadOnly": 405}):
        raise RuntimeError("incomplete HTTPS or engine coverage")
    traces = report["traces"]
    observations = check_vectors(traces, root)
    rows = [row for records in traces.values() for row in records]
    totals = (len(rows), sum(row["steps"] for row in rows), sum(len(row["denied"]) for row in rows))
    if totals != (8, 133, 39) or totals != (report["vectors"], report["steps"], report["denied"]):
        raise RuntimeError("unexpected trace coverage")
    check_results(observations)
    exercises = report["exercises"]
    workflow = exercises["workflow"]
    if (exercises["delivery"]["proposals"] != ["staging", "pre-production", "production"]
            or "no-production-approval" not in exercises["delivery"]["blocked"]
            or exercises["previews"]["survivingRoutes"] != ["/shop-142-4", "/shop-143-1"]
            or exercises["capacity"]["activeListeners"] != [2, 5, 2]
            or exercises["capacity"]["hpaWriteBlocked"] is not True
            or exercises["incidents"]["readBackAfterLostAck"] != ["record", "freeze"]
            or exercises["migrations"]["restored"] != [7, 8]
            or exercises["migrations"]["manualOnUncertainty"] is not True
            or [a["decision"] for a in exercises["recoveryDeadline"]["assessments"]] != [
                "recommend-failover", "hold", "hold"]
            or [(workflow[key]["decision"], workflow[key]["cleanups"])
                for key in ("joined", "exhausted", "replaced")] != [
                    ("complete", 0), ("compensate", 1), ("manual", 0)]):
        raise RuntimeError("incomplete reactive exercise evidence")
