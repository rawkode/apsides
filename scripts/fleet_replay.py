"""Require the same command vectors in the model and the dual-engine HTTPS replay."""
from hashlib import sha256
import json
import re


INVOCATIONS = {
    "config": 6, "slo": 8, "supply-chain": 13, "promotion": 8,
    "blue-green": 5, "canary": 7, "preview": 8, "capacity": 4,
    "incident": 9, "migration": 11, "failover": 7, "workflow": 27,
}


def expect(label, actual, expected):
    # Python equality silently equates 1, 1.0 and True. Keep JSON types intact.
    if json.dumps(actual, sort_keys=True) != json.dumps(expected, sort_keys=True):
        raise RuntimeError(f"unexpected replay evidence for {label}")


def snapshot(commits=0, rollouts=0, gates=1, checkout="false", uid=1):
    return {"commits": commits, "rollouts": rollouts, "gates": gates,
            "checkout": checkout, "deploymentUid": uid}


def routing(weights, recovery):
    return {"weights": weights, "observedGreenPer100": [0, *weights],
            "lastRevision": len(weights) + 1, "recovery": recovery, "failedInFlight": 8}


def regional(epoch, east, west, fenced, decisions):
    assessments = [{"sequence": n, "elapsed": elapsed, "decision": decision}
                   for n, (elapsed, decision) in enumerate(decisions, start=82)]
    return {"epoch": epoch, "primary": "east", "east": east, "west": west,
            "fenced": fenced, "assessments": assessments}


def check_vectors(traces, root):
    history = [{"position": n, "source_epoch": n} for n in (1, 2)]
    outcomes = {
        "snapshot": {
            "normalizedReplay": snapshot(commits=2, rollouts=1, gates=0, checkout="true"),
            "watchRecovery": snapshot(commits=1, gates=0, uid=2),
            "evidenceExpiry": snapshot(),
            "candidateBinding": snapshot(),
        },
        "routing": {
            "progressive": routing([5, 25, 50, 100, 0], "abort"),
            "blueGreen": routing([100, 0], "rollback-blue"),
        },
        "failover": {
            "partitionAndFailback": regional(3, history, history, False, [
                (30, "recommend-failover"), (90, "recommend-failover"), (90, "recommend-failback")]),
            "oldPrimaryAlive": regional(1, history[:1], [], True, []),
        },
    }
    if traces.keys() != outcomes.keys():
        raise RuntimeError("missing or unexpected replay model")
    for model, observations in outcomes.items():
        cases = json.loads((root / f"{model}.json").read_bytes())
        expect(model, list(cases), list(observations))
        expected = []
        for name, commands in cases.items():
            encoded = json.dumps(commands, separators=(",", ":"), ensure_ascii=False).encode()
            expected.append({
                "name": name, "steps": len(commands),
                "commandSha256": sha256(encoded).hexdigest(),
                "denied": [cmd for cmd in commands if cmd.startswith("!")],
                "observed": observations[name],
            })
        expect(model, traces[model], expected)


def check_exercises(exercises):
    def migration(version, sql):
        return {"version": version, "checksum": "sha256:" + sha256(sql).hexdigest()}

    def workflow(decision, scans, cleanups):
        return {"decision": decision, "attempts": {"scan": scans, "tests": 1}, "cleanups": cleanups}

    outcomes = {
        "delivery": {
            "proposals": ["staging", "pre-production", "production"],
            "blocked": ["revoked", "expired", "bad-signature", "id-reuse", "partial-staging",
                        "wrong-release", "skipped-wave", "no-production-approval"],
        },
        "previews": {"survivingRoutes": ["/shop-142-4", "/shop-143-1"],
                     "blocked": ["fork", "stale-close", "replaced-uid"]},
        "capacity": {"activeListeners": [2, 5, 2], "hpaWriteBlocked": True, "readyBeforePeak": 5},
        "incidents": {"cases": 1, "freezes": 1, "readBackAfterLostAck": ["record", "freeze"]},
        "migrations": {
            "versions": [
                migration(8, b"ALTER TABLE orders ADD COLUMN current TEXT; UPDATE orders SET current=legacy;"),
                migration(9, b"ALTER TABLE orders DROP COLUMN legacy;"),
            ],
            "restored": [7, 8], "retainedRows": 2, "manualOnUncertainty": True,
        },
        "recoveryDeadline": regional(1, [], [], True, [(180, "recommend-failover"),
                                                       (181, "hold"), (330, "hold")]),
        "workflow": {"joined": workflow("complete", 1, 0), "exhausted": workflow("compensate", 3, 1),
                     "replaced": workflow("manual", 3, 0)},
    }
    if exercises.keys() != outcomes.keys():
        raise RuntimeError("missing or unexpected reactor exercise")
    for name, expected in outcomes.items():
        expect(name, exercises[name], expected)


def check_replay(report, root):
    if not re.fullmatch("[0-9a-f]{64}", report["irSha256"]):
        raise RuntimeError("missing compiled plan digest")
    header = {
        "schemaVersion": 1, "mode": "loopback-only", "verified": len(INVOCATIONS),
        "invocations": INVOCATIONS, "engine": {"compared": sum(INVOCATIONS.values()), "rejected": 2},
        "requests": 2328, "isolation": {"untrustedTLS": "rejected", "missingCredential": 403,
                                       "writeToReadOnly": 405},
        "vectors": 8, "steps": 133, "denied": 39,
    }
    for key, expected in header.items():
        expect(key, report[key], expected)
    traces = report["traces"]
    check_vectors(traces, root)
    rows = [row for records in traces.values() for row in records]
    totals = (len(rows), sum(row["steps"] for row in rows), sum(len(row["denied"]) for row in rows))
    expect("totals", totals, (report["vectors"], report["steps"], report["denied"]))
    check_exercises(report["exercises"])
