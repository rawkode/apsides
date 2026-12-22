"""C6. Rotate an interrupted QA job using protected journals and a simulated native read-back."""
from copy import deepcopy
import subprocess

from journal import attestation, digest, load, now, require, write
from placement import report


def resume(drill, pending, invocation):
    old = pending["ticket"]
    release = old["subject"]["release"]
    point = {k: release[k] for k in ("registryUid", "transition", "generation")}
    point.update({"logicalExecutor": old["executor"], "phase": "Staged", "revision": 1,
                  "resourceVersion": "14", "upgrade": True, "drainStarted": False,
                  "storedDigest": digest(["simulated-staged-upgrade", release])})
    stop = {"ticket": old, "observedAt": now(), "point": point, "stopped": True,
            "accessRevoked": True, "inFlight": 0,
            "evidenceDigest": drill.evidence(["simulated-drain", pending["permitId"]])}
    drill.finish(pending, applied=False)
    stopped = drill.waves.submit({"command": "interrupt",
                                  "interruption": drill.waves.sign("recovery", "interrupt-activation", stop)})
    require(stopped["progress"]["qa"]["interrupted"] == stop and "qa" not in stopped["eligible"],
            "interrupt lost the allocation")

    def refuse(reason):
        result = subprocess.run([drill.aps, "fleet", "preflight", "--context", invocation],
                                check=False, timeout=15, capture_output=True, text=True)
        require(result.returncode != 0 and reason in result.stderr and not result.stdout,
                "stale recovery input escaped preflight")

    refuse("superseded reservation")
    review = deepcopy(drill.approved)
    drill.revision += 1
    review.update({"revision": drill.revision, "issuedAt": now(), "interruptions": {"qa": digest(stop)}})
    drill.waves.submit({"command": "review", "review": drill.waves.sign("review", "delivery-review", review)})
    drill.review_digest = digest(review)
    preview = drill.waves.read(command="preview", target="qa")
    require("qa" not in preview["eligible"], "recovery must not issue an ordinary start")
    grant = {"subject": preview["requestedSubject"], "interruptionDigest": digest(stop),
             "predecessorDigest": digest({}), "point": point, "action": "resize", "executor": "github-812-2",
             "observedAt": now(), "expiresAt": now() + 180}
    state = drill.waves.submit({
        "command": "resume",
        "observation": drill.waves.sign("observer", "observe-interrupted-transition", grant),
        "approval": drill.waves.sign("recovery", "authorize-transition-recovery", grant)})
    ticket = state["progress"]["qa"]["pending"]
    require(ticket["recovery"] == grant and ticket["subject"]["release"] == release
            and ticket["nonce"] != old["nonce"], "recovery changed the allocation")
    next_run = drill.permit("qa", ticket)
    require(next_run["permitId"] != pending["permitId"], "activation permit reused")
    files = load(drill.output / "invocation.json")
    write(drill.output / "ticket.json", ticket)
    refuse("profile reservation mismatch")
    files["activationPermit"] = next_run["permitId"]
    write(drill.output / "invocation.json", files)
    refuse("does not match ticket")
    cluster = pending["binding"]["clusterBinding"]
    sample = report(ticket, drill.snapshots[cluster])
    write(drill.output / "placement.json",
          attestation(drill.secrets / (cluster + ".der"), "placement", sample))
    refuse("stale or mismatched rollback availability")
    from custody import probe_archives
    probe_archives(drill, ticket)
    return {"oldRetention": "denied", "external": ticket["executor"], "logical": point["logicalExecutor"], "action": grant["action"],
            "oldPermit": "denied", "oldTicket": "denied", "oldPlacement": "denied",
            "missingTransition": "held", "drain": "simulated", "checkpoint": "simulated"}
