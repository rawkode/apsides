"""C6. Interrupt only disposable test workers inside this isolated local drill."""
import argparse
import contextlib
import json
from pathlib import Path
import select
import signal
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True
from actor import PERMIT_SECONDS, commit, exclusive, outcome, preflight, read, require

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "drill"))
from fixture import Fixture
from journal import digest, now, write
from demo import ROOT


@contextlib.contextmanager
def child(drill, program, *args):
    process = subprocess.Popen([sys.executable, "-B", HERE / program, *args, drill.aps, drill.output],
                               stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
    try:
        yield process
    finally:
        if process.poll() is None:
            process.kill()
        process.wait(timeout=5)
        process.stdin.close()
        process.stdout.close()


def receive(process, timeout=10):
    require(select.select([process.stdout], [], [], timeout)[0], "child acknowledgement timed out")
    line = process.stdout.readline(1_048_576)
    require(line, "child exited before acknowledgement")
    return json.loads(line)


def send(process, message):
    print(message, flush=True, file=process.stdin)


@contextlib.contextmanager
def controller(drill):
    """Exercise an actual local predecessor process and wait for its exit."""
    with child(drill, "actor.py", "controller") as task:
        require(receive(task)["reconciled"] == drill.baselines["qa"], "wrong predecessor")
        try:
            with exclusive(drill.output):
                raise RuntimeError("two writers admitted")
        except BlockingIOError:
            pass
        yield
        send(task, "quiesce")
        require(task.wait(timeout=5) == 0, "predecessor did not stop")


def context(drill, ticket, permit, name):
    folder = drill.output
    path = folder / f"{name}.json"
    ticket_file = folder / f"{name}-ticket.json"
    stop = folder / "no-identity.json"
    write(ticket_file, ticket)
    write(stop, {})
    fence = drill.fence("qa")
    files = {"ticket": ticket_file, "identityPolicy": stop, "catalog": folder / "original/catalog.json",
             "platform": drill.platform, "snapshots": folder / "snapshots",
             "fenceDatabase": fence.database, "fencePolicy": fence.policy,
             "waveDatabase": drill.waves.database, "wavePolicy": drill.waves.policy,
             "providerCa": stop, "idTokenFile": stop, "clusterCa": stop, "release": stop,
             "placement": stop, "retention": stop}
    write(path, {"activationPermit": permit, **{k: str(v) for k, v in files.items()}})
    return path


def reserve(drill):
    """Use the real journal clock for the interrupted permit."""
    lane = drill.fence("qa")
    drill.review(drill.original)
    started = drill.waves.submit({**drill.start_command("qa"), "executor": f"ci-{drill.revision}"})
    ticket = started["progress"]["qa"]["pending"]
    binding = drill.plan["targets"]["qa"]["input"]["profile"]
    plan = {"generation": ticket["subject"]["revision"], "planDigest": digest(ticket["subject"]),
            "bindingDigest": digest(binding)}
    approved = lane.apply("review", "approve", target="qa", plan=plan)
    operation = {"action": "reserve", "target": "qa", "kind": "activation", "plan": plan,
                 "operationDigest": digest(["apsides.dev/fleet-activation/v1", ticket])}
    at = now()
    signed = lane.sign("activation", "profile-command", {
        "expected": approved["head"], "operation": operation, "issuedAt": at, "expiresAt": at + PERMIT_SECONDS})
    state = lane.submit({"command": "apply", "request": signed})
    permit = state["targets"]["qa"]["pending"]
    context(drill, ticket, permit["id"], "invocation")
    return ticket, permit


def interrupt(drill, mode, ticket, permit):
    lane, folder = drill.fence("qa"), drill.output
    with exclusive(folder) as registry:
        write(folder / "baseline.json", read(registry))
        proof = drill.proof("qa", ["stopped-and-locked", permit["id"]])
    operation = {"action": "quiesce", "target": "qa", "permitId": permit["id"], "proof": proof}
    signed = lane.sign("drain", "profile-command", {
        "expected": lane.state["head"], "operation": operation, "issuedAt": now(),
        "expiresAt": permit["expiresAt"]})
    proposal = {"command": "apply", "request": signed}
    write(folder / "quiesce.json", proposal)
    with child(drill, "actor.py", mode) as worker:
        state = lane._witness(proposal, receive(worker))
        require(state["targets"]["qa"]["pending"]["predecessor"]["evidenceDigest"]
                == proof["evidenceDigest"], "wrong quiescence proof")
        write(folder / "last-audit.json", {**drill.waves.audit(), "checkedAt": now()})
        write(folder / "watch.json", {
            "waveHead": drill.waves.state["head"], "fenceHead": state["head"],
            "nonce": ticket["nonce"], "permitId": permit["id"],
            "activationDue": permit["expiresAt"], "auditDue": permit["expiresAt"] - 1})
        send(worker, "witnessed")
        require(receive(worker) == {"boundary": mode}, "worker stopped at wrong boundary")
        with child(drill, "alarm.py") as monitor:
            require(receive(monitor) == {"armed": True}, "alarm did not arm")
            worker.kill()
            require(worker.wait(timeout=5) == -signal.SIGKILL and now() < permit["expiresAt"],
                    "worker not killed before expiry")
            # No scheduled audit or recovery is run. The observer wakes itself.
            alert = receive(monitor, timeout=PERMIT_SECONDS + 10)
            require(monitor.wait(timeout=5) == 2 and alert["alarms"] == [
                "missed-scheduled-audit", "overdue-activation"], "missed overdue alarm")
    preflight(drill.aps, folder / "invocation.json", "reservation mismatch or expiry")
    require(lane.read()["targets"]["qa"]["pending"]["id"] == permit["id"]
            and drill.waves.read()["progress"]["qa"]["pending"] == ticket,
            "deadline incorrectly cleared outstanding work")
    drill.waves.submit(drill.start_command("qa"), reject="already started")
    drill.waves.submit(drill.start_command("stg-eu"), reject="no predecessor health")
    return alert


def settle(drill, ticket, permit, observed):
    lane = drill.fence("qa")
    release = ticket["subject"]["release"]
    before = read(drill.output / "baseline.json")
    decision = outcome(before, release, observed)
    applied = decision == "applied"
    facts = {"target": "qa", "permit": permit["id"], "workerExit": -signal.SIGKILL,
             "exclusiveLock": True, "before": before, "observed": observed, "decision": decision}
    evidence = drill.evidence(facts)
    proof = {"bindingDigest": permit["plan"]["bindingDigest"], "inFlight": 0,
             "fenced": True, "evidenceDigest": evidence}
    finish = {"target": "qa", "permitId": permit["id"], "applied": applied}
    # Even with the right head and effect, recovery must use the independent
    # drain signer and a current authorization.
    expired = lane.sign("drain", "profile-command", {
        "expected": lane.state["head"], "issuedAt": permit["expiresAt"] - 1,
        "expiresAt": permit["expiresAt"], "operation": {"action": "finish", **finish, "proof": proof}})
    lane.submit({"command": "apply", "request": expired}, reject="expired or invalid profile authorization")
    lane.apply("activation", "finish", proof=proof, reject="signature does not match protected key", **finish)
    lane.apply("drain", "finish", proof={**proof, "inFlight": 1},
               reject="incomplete or mismatched drain", **finish)
    resolution = {"command": "abandon"}
    if applied:
        resolution = {"command": "reconcile", "receipt": drill.readback({"ticket": ticket})}
    drain = {"ticket": ticket, "stopped": True, "observedAt": now(),
             "observedNextSequence": observed["nextSequence"],
             "observedGeneration": observed["generation"], "evidenceDigest": evidence}
    negative = drill.waves.sign("recovery", "delivery-drain", {**drain, "noPendingWrites": False})
    reason = "independent late activation proof" if applied else "need independent writer drain"
    drill.waves.submit({**resolution, "drain": negative}, reject=reason)
    positive = drill.waves.sign("recovery", "delivery-drain", {**drain, "noPendingWrites": True})
    wrong = before["generation"] if applied else release["generation"]
    divergent = drill.waves.sign("recovery", "delivery-drain", {
        **drain, "noPendingWrites": True, "observedGeneration": wrong})
    drill.waves.submit({**resolution, "drain": divergent}, reject=reason)
    lane.apply("drain", "finish", proof=proof, **finish)
    held = drill.waves.submit({**resolution, "drain": positive})
    require("qa" not in held["verified"], "recovery evidence was promoted as health")
    drill.baselines["qa"] = observed["generation"]
    drill.next_sequences["qa"] = observed["nextSequence"]
    return decision


def restore(drill, ticket, permit):
    with exclusive(drill.output) as registry:
        observed = read(registry)
        decision = settle(drill, ticket, permit, observed)
        refusal = "superseded reservation"
        if decision == "applied":
            refusal = "re-review the observed registry allocation"
            drill.waves.submit(drill.start_command("stg-eu"), reject="recovery requires fresh approval")
        preflight(drill.aps, drill.output / "invocation.json", refusal)
        # A stopped writer does not make an old environment projection
        # current. Recheck both journals and the topology after settlement.
        drill.reobserve(drill.original[0], drill.output / "original/catalog.json")
        drill.review(drill.original)
        fresh = drill.reserve("qa")
        current = fresh["ticket"]
        require(current["executor"] != ticket["executor"] and current["nonce"] != ticket["nonce"]
                and fresh["generation"] > permit["plan"]["generation"]
                and fresh["permitId"] != permit["id"], "old deployment authority reused")
        preflight(drill.aps, drill.output / "invocation.json", "superseded reservation")
        descriptor = context(drill, current, fresh["permitId"], "operator")
        preflight(drill.aps, descriptor, "invalid workload identity policy")
        release = current["subject"]["release"]
        commit(registry, observed, release)
        try:
            commit(registry, observed, release)
        except ValueError as error:
            require(str(error) == "registry compare-and-swap lost", "unexpected CAS failure")
        else:
            raise RuntimeError("repeated irreversible effect")
        observed_after = read(registry)
        drill.complete(fresh)
        require("qa" in drill.waves.read()["verified"], "fresh activation lacks health")
    with controller(drill):
        require(read(registry) == observed_after, "resumed controller saw divergent state")
    return {"readBack": decision, "newReview": fresh["generation"],
            "newRegistrySequence": release["sequence"], "duplicateWrite": "denied",
            "oldAuthority": "denied", "controller": "resumed"}


def exercise(aps, folder):
    reports = []
    with Fixture(aps, folder) as drill:
        drill.activate("qa")
        for mode in ("before-effect", "lost-receipt"):
            drill.reobserve(drill.original[0], drill.output / "original/catalog.json")
            with controller(drill):
                ticket, permit = reserve(drill)
            alert = interrupt(drill, mode, ticket, permit)
            result = restore(drill, ticket, permit)
            require(result["readBack"] == ("absent" if mode == "before-effect" else "applied"),
                    "unexpected read-back")
            reports.append({"boundary": mode, "workerExit": "SIGKILL", "alarm": alert,
                            "expiredPermit": "denied", "incompleteDrain": "denied",
                            "expiredDrain": "denied", "wrongSigner": "denied",
                            "changedReadBack": "denied", **result})
        return {"drill": "C6", "scope": "local processes and CLI, simulated registry and drain",
                "productionTouched": False, "runs": reports, "audit": drill.waves.audit()}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--aps", type=Path, default=ROOT / "target/debug/aps")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="apsides-c6-") as work:
        print(json.dumps(exercise(args.aps, Path(work)), indent=2))
