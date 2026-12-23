"""C7/C8. Restore stale signed evidence after an accepted write loses its audit event."""
import argparse
from contextlib import contextmanager
import json
from pathlib import Path
import shutil
import signal
import sqlite3
import subprocess
import sys
import tempfile

from store import Audit, Witness, backup, differences, proposal_matches
from worker import cache, dispatch, view
from actor import exclusive, outcome, read, require
from demo import ROOT, digest, run, write
from fixture import Fixture
from journal import attestation, now, timed

sys.path.insert(0, str(ROOT))
from examples.fleet.outage.run import child, context, receive

DATABASES = ("delivery/state.db", "fence-qa-01/state.db", "fence-qa-01/state.db.clock", "audit.db")
FILES = ("delivery/checkpoint.json", "fence-qa-01/checkpoint.json", "effect/qa.json",
         "snapshots/qa-01.json", "fence-qa-01/qa-projection.json")


@contextmanager
def denied(reason):
    try:
        yield
    except (ValueError, sqlite3.OperationalError) as error:
        require(reason in str(error), f"unexpected refusal: {error}")
    else:
        raise RuntimeError("missing refusal: " + reason)


def transfer(source, destination):
    # All producers are stopped. Individual backups alone do not give cross-file atomicity.
    for name in DATABASES + FILES:
        path = destination / name
        path.parent.mkdir(parents=True, exist_ok=True)
        if name in DATABASES:
            backup(source / name, path)
        else:
            shutil.copyfile(source / name, path)


def refuse(drill, lane, command, expected):
    path = drill.output / "rejected.json"
    write(path, command)
    before = run(drill.aps, lane.kind, *lane.args)
    call = subprocess.run([drill.aps, "fleet", lane.kind, *lane.args, "--command", path],
                          text=True, capture_output=True, timeout=10, check=False)
    require(call.returncode and expected in call.stderr and not before["anchored"]
            and run(drill.aps, lane.kind, *lane.args)["head"] == before["head"],
            f"expected unchanged unanchored {lane.kind} after {expected}")


class CheckedWaves:
    """Wrap the existing fixture signer from the interrupted start onward."""
    def __init__(self, waves, witness):
        self.waves = waves
        self.witness = witness

    def __getattr__(self, key):
        return getattr(self.waves, key)

    def submit(self, command, reject=None):
        if reject is not None:
            return self.waves.submit(command, reject)
        parent = self.waves.read()["head"]
        number = parent["sequence"] + 1
        role = f"command-{number}"
        self.witness.retain(role, timed(command=command, parent=parent))
        path = self.folder / "command.json"
        write(path, command)
        reply = run(self.aps, "waves", *self.args, "--command", path)
        proposal = run(self.aps, "propose-checkpoint", *self.args)
        proposal_matches(self.witness.retained(role), proposal, now())
        require(reply["head"] == proposal["head"], "reply does not match replay")
        # Uniqueness prevents signing two candidates at the same sequence.
        self.witness.retain(f"head-{number}", proposal["head"])
        return self.waves._witness(command, reply)


def prepare(drill, witness):
    drill.activate("qa")
    drill.review(drill.original)
    waves = drill.waves
    command = drill.start_command("qa")
    # An internally consistent but unrequested fork replays. No checkpoint or effect follows.
    fork = drill.output / "alternate.db"
    backup(waves.database, fork)
    path = drill.output / "alternate.json"
    write(path, {**command, "executor": "unrequested-job"})
    args = ["--policy", waves.policy, "--database", fork]
    result = run(drill.aps, "waves", *args, "--command", path)
    candidate = run(drill.aps, "propose-checkpoint", *args)
    require(not result["anchored"] and candidate["head"] == result["head"], "wrong fork")
    role = f'command-{candidate["head"]["sequence"]}'
    with denied("no independently retained command"):
        proposal_matches(witness.retained(role), candidate, now())
    drill.waves = CheckedWaves(waves, witness)
    reservation = drill.reserve("qa")
    with denied("not the intended successor"):
        proposal_matches(witness.retained(role), candidate, now())
    proposal = run(drill.aps, "propose-checkpoint", *waves.args)
    proposal_matches(witness.retained(role), proposal, now())

    ticket = reservation["ticket"]
    context(drill, ticket, reservation["permitId"], "invocation")
    effect = {"ticket": ticket, "permit": reservation["permitId"], "before": read(drill._effect("qa")),
              "operation": reservation["operationDigest"], "proposal": proposal}
    write(drill.output / "effect-intent.json", effect)
    return reservation, effect


def interrupt(drill, witness, audit, effect):
    local = drill.output
    require(audit.offer({"intent": digest(effect)}), "intent not archived")
    audit.flush()
    require(audit.offer({"probe": "unrelated event"}), "queue did not fill")
    initial = view(drill.aps, local)
    witness.advance(None, initial)
    write(local / "cache.json", cache(initial))
    with denied("missing or different effect intent"):
        dispatch(drill.aps, local)
    witness.retain("effect", effect)
    offline = local / "offline.db"
    audit.path.rename(offline)
    try:
        with denied("unable to open database"):
            dispatch(drill.aps, local)
        require(not audit.path.exists(), "missing audit store silently replaced")
    finally:
        offline.rename(audit.path)
    require(read(drill._effect("qa")) == effect["before"] and not witness.gap(), "premature write")
    transfer(local, local.parent / "old")
    with child(drill, Path(__file__).with_name("worker.py").resolve()) as worker:
        require(receive(worker) == {"accepted": True, "eventQueued": False}, "missing overflow")
        worker.kill()
        require(worker.wait(timeout=5) == -signal.SIGKILL, "worker unexpectedly completed")
    require(witness.gap() and audit.status()["dropped"] == 1 and
            audit.history() == [{"intent": digest(effect)}], "audit gap undetected")
    with denied("dispatch already consumed"):
        witness.claim(initial, effect)


def reconcile(drill, witness, audit, reservation):
    effect = witness.retained("effect")
    with exclusive(drill.output) as registry:
        observed = read(registry)
        release = effect["ticket"]["subject"]["release"]
        with denied("ambiguous registry observation"):
            outcome(effect["before"], release, {**observed, "artifactDigest": digest("wrong")})
        require(outcome(effect["before"], release, observed) == "applied", "effect ambiguous")
        require(drill.waves.read()["progress"]["qa"]["pending"] == effect["ticket"]
                and drill.fence("qa").read()["targets"]["qa"]["pending"]["id"] == effect["permit"],
                "operation lost its reservation")
        drill.complete(reservation, late=True)
        receipt = drill.waves.read()["progress"]["qa"]["recovered"]
        require(receipt["ticket"] == effect["ticket"] and receipt["generation"] == observed["generation"]
                and receipt["registryRevision"] == observed["registryRevision"]
                and receipt["artifactDigest"] == observed["artifactDigest"], "incorrect receipt")
        drill.waves.submit(drill.start_command("stg-eu"), reject="recovery requires fresh approval")
        audit.flush()
        role = f'command-{drill.waves.state["head"]["sequence"]}'
        evidence = witness.retained(role)["command"]
        require(evidence["command"] == "reconcile" and evidence["receipt"]["payload"] == receipt
                and evidence["drain"]["payload"]["ticket"] == effect["ticket"], "wrong signed recovery")
        recovery = {"signedRecovery": evidence, "gap": "lost API audit event"}
        require(audit.offer(recovery), "unable to queue recovery")
        audit.flush()
        require(audit.history()[-1] == recovery, "receipt did not survive reopen")
        witness.retain("receipt", recovery)
        require(not witness.gap(), "unresolved operation")


def refresh(drill):
    # Live collection is simulated. A later signed capacity sample changes no stable binding.
    fence = drill.fence("qa")
    key = drill.secrets / "qa-01.der"
    prior = drill.snapshots["qa-01"]["payload"]
    sample = {**prior, "resourceVersion": str(int(prior["resourceVersion"]) + 1), "capturedAt": now(),
              "observation": {**prior["observation"], "nodesReadySchedulable": 3}}
    snapshot = attestation(key, "environment-snapshot", sample)
    write(drill.output / "snapshots/qa-01.json", snapshot)
    fence.apply("observer", "refresh", snapshot=snapshot)
    binding = drill.plan["targets"]["qa"]["input"]["profile"]
    projection = attestation(key, "environment-projection", {
        "snapshot": sample, "binding": binding, "expiresAt": sample["capturedAt"] + 90})
    write(fence.folder / "qa-projection.json", projection)
    fence.apply("observer", "project", target="qa", namespaceUid=binding["namespaceUid"],
                objectUid=binding["projectionUid"], projection=projection)


def restore(drill, witness, audit, effect):
    local = drill.output
    fence = drill.fence("qa")
    high = witness.high()
    transfer(local, local.parent / "current")
    transfer(local.parent / "old", local)
    old = view(drill.aps, local)
    changed = differences(high, old)
    require({"authorization", "facts", "fence", "registry", "audit"} <= set(changed),
            "rollback not detected")
    require(old["registry"] == effect["before"], "backup did not rewind registry")
    # Both old, locally anchored approvals would pass the offline deployment preflight.
    with denied("independent mismatch"):
        dispatch(drill.aps, local)
    require(read(drill._effect("qa")) == effect["before"], "duplicate effect on old registry")

    # Install the protected pins ALONE. Real CLI writes must fail even with authentic requests.
    write(drill.waves.pin, high["authorization"])
    write(fence.pin, high["fence"])
    wave_event = witness.retained("receipt")["signedRecovery"]
    fence_event = read(fence.folder / f'{old["fence"]["payload"]["head"]["sequence"] + 1:04d}.json')
    refuse(drill, drill.waves, wave_event, "new independent delivery checkpoint required")
    refuse(drill, fence, fence_event["proposal"], "profile journal and external checkpoint disagree")

    transfer(local.parent / "current", local)
    restored = view(drill.aps, local)
    require(not differences(high, restored) and audit.history()[-1] == witness.retained("receipt"),
            "restore differs from durable witness")
    with denied("stale derived cache"):
        dispatch(drill.aps, local)
    current = run(drill.aps, "resolve", "--platform", drill.platform,
                  "--catalog", local / "original/catalog.json", "--snapshots", local / "snapshots")
    require(current == drill.plan, "fresh capacity facts altered stable resolution")
    write(local / "cache.json", cache(restored))
    require(read(local / "cache.json") == cache(high), "cache differs from independent facts")
    with denied("dispatch already consumed"):
        witness.claim(restored, effect)
    require(read(drill._effect("qa")) == high["registry"], "effect duplicated after restore")
    # After independent reconciliation only a new review can reopen QA.
    drill.review(drill.original)
    reviewed = view(drill.aps, local)
    witness.advance(high, reviewed)
    write(local / "cache.json", cache(reviewed))
    require("qa" in drill.waves.read()["eligible"], "QA did not reopen after fresh review")
    return changed


def tamper_checks(drill, witness):
    """Corrupt just the detached signature between refresh and independent anchoring."""
    before = witness.high()
    for path in (drill.output / "snapshots/qa-01.json", drill.fence("qa").folder / "qa-projection.json"):
        original = read(path)
        forged = {**original, "signature": "invalid"}
        write(path, forged)
        try:
            with denied("fact envelopes differ from accepted fence events"):
                witness.advance(before, view(drill.aps, drill.output))
            require(before == witness.high(), "unverified fact reached the recovery witness")
        finally:
            write(path, original)


def exercise(aps, root):
    protected = root / "protected"
    protected.mkdir()
    witness = Witness(protected / "witness.db")
    witness.initialize()
    with Fixture(aps, root / "local") as drill:
        audit = Audit(drill.output / "audit.db")
        audit.initialize()
        reservation, effect = prepare(drill, witness)
        interrupt(drill, witness, audit, effect)
        reconcile(drill, witness, audit, reservation)
        refresh(drill)
        tamper_checks(drill, witness)
        witness.advance(witness.high(), view(drill.aps, drill.output))
        changed = restore(drill, witness, audit, effect)
        return {"drill": "C7/C8", "productionTouched": False, "scope": "local CLI and simulated API",
                "C7": {"oldPinsLocallyAnchored": True, "mismatches": changed,
                       "changedSnapshot": "denied", "changedProjection": "denied",
                       "dispatch": "denied", "wavesWrite": "denied", "fenceWrite": "denied",
                       "cache": "rebuilt", "freshReview": drill.revision},
                "C8": {"unrequestedFork": "denied", "missingIntent": "denied",
                       "auditUnavailable": "denied", "dropped": audit.status()["dropped"],
                       "workerExit": "SIGKILL", "readBack": "applied", "receipt": "reconciled",
                       "duplicateEffect": "denied"}, "audit": drill.waves.audit()}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--aps", type=Path, default=ROOT / "target/debug/aps")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="apsides-restore-") as folder:
        print(json.dumps(exercise(args.aps, Path(folder)), indent=2))
