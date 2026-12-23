"""Single-process test witnesses. Never point this drill at a production journal."""
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from demo import digest, key_pair, run, sign, write


def require(ok, message):
    if not ok:
        raise ValueError(message)


def now():
    return int(time.time())


def load(path):
    return json.loads(path.read_bytes())


def timed(**payload):
    at = now()
    return {**payload, "issuedAt": at, "expiresAt": at + 85}


def attestation(key, purpose, payload):
    return sign(key, "apsides.dev/" + purpose + "/v1", payload)


def fence_head(pins, previous, proposal, reply, sequence):
    """Recompute the commitment to the exact command, signed evidence and resulting state."""
    state = {k: v for k, v in reply.items() if k not in ("acceptedAt", "anchored", "head")}
    if previous:
        require(proposal["request"]["payload"]["expected"] == previous["head"],
                "fence request references a different prior head")
        parent = previous["head"]["digest"]
        event = digest(proposal["request"])
    else:
        require(not state["targets"] and state["epoch"] == pins["cluster"]["epoch"],
                "unexpected fence genesis")
        parent, event = "genesis", "initialize"
    policy_digest = digest(pins)
    commitment = digest(["apsides.dev/profile-head/v1", policy_digest, sequence,
                         reply["acceptedAt"], parent, event, state])
    return {"policyDigest": policy_digest, "sequence": sequence, "digest": commitment}


class Journal:
    """Make every mutation in a separate aps process and re-read its checkpoint."""

    def __init__(self, fixture, kind, name, policy, roles):
        self.kind = kind
        self.aps = fixture.aps
        self.folder = fixture.output / name
        self.folder.mkdir()
        self.policy = self.folder / "policy.json"
        self.database = self.folder / "state.db"
        self.pin = self.folder / "checkpoint.json"
        self.keys = {role: fixture.secrets / f"{name}-{role}.der" for role in roles}
        self.pins = {**policy, "checkpointPath": str(self.pin),
                     **{role + "Key": key_pair(key) for role, key in self.keys.items()}}
        write(self.policy, self.pins)
        self.args = ["--policy", self.policy, "--database", self.database]
        self.state = None
        self.refusals = 0
        self._witness({"command": "status"}, run(self.aps, kind, *self.args, "--initialize"))

    def sign(self, role, purpose, payload):
        return attestation(self.keys[role], purpose, payload)

    def _check_wave(self, proposal, reply, sequence):
        # Read, never edit, the CLI's retained journal. audit-waves separately
        # re-executes every transition with signatures and the admission rules.
        db = sqlite3.connect(self.database.as_uri() + "?mode=ro", uri=True)
        try:
            body, checksum = db.execute(
                "SELECT body,checksum FROM waves_v1 WHERE seq=?", (sequence,)).fetchone()
        finally:
            db.close()
        record = json.loads(body)
        parent = self.state["head"] if self.state else {
            "fleetId": self.pins["fleetId"], "sequence": 0,
            "checksum": digest(["delivery-v1", self.pins])}
        require(record["sequence"] == sequence and record["parent"] == parent
                and record["policyDigest"] == digest(self.pins)
                and record["command"] == proposal and record["book"]["progress"] == reply["progress"]
                and checksum == digest(record), "delivery chain differs from submitted transition")
        return {"fleetId": self.pins["fleetId"], "sequence": sequence, "checksum": checksum}

    def _check_fence(self, proposal, reply, sequence):
        return fence_head(self.pins, self.state, proposal, reply, sequence)

    def _witness(self, proposal, reply):
        seq = self.state["head"]["sequence"] + 1 if self.state else 0
        check = self._check_wave if self.kind == "waves" else self._check_fence
        require(not reply["anchored"] and reply["head"] == check(proposal, reply, seq),
                "unexpected journal commitment")
        signed = self._checkpoint(reply["head"])
        write(self.folder / f"{seq:04d}.json", {"proposal": proposal, "result": reply, "pin": signed})
        self.state = reply
        return self._publish(signed)

    def _checkpoint(self, head):
        purpose = "delivery-checkpoint" if self.kind == "waves" else "profile-checkpoint"
        return self.sign("checkpoint", purpose, timed(head=head))

    def _publish(self, signed):
        temporary = self.folder / ".pending-pin"
        write(temporary, signed)
        temporary.replace(self.pin)
        self.last_pin = signed
        self.state = self.read()
        return self.state

    def attest_unchanged(self):
        """Before resuming, witness only the independently retained journal head."""
        require(load(self.pin) == self.last_pin and self.last_pin["payload"]["head"] == self.state["head"],
                "checkpoint changed during compilation")
        if self.kind == "waves":
            proposal = run(self.aps, "propose-checkpoint", *self.args)
            require(proposal["head"] == self.state["head"], "different delivery history after compilation")
        else:
            reply = run(self.aps, "fence", *self.args)
            require({**reply, "anchored": True} == self.state, "different fence after compilation")
        return self._publish(self._checkpoint(self.state["head"]))

    def read(self, **query):
        path = self.folder / "read.json"
        write(path, query or {"command": "status"})
        status = run(self.aps, self.kind, *self.args, "--command", path)
        require(status["anchored"] and status["head"] == self.state["head"],
                "fresh process observed missing or divergent witness")
        return status

    def submit(self, proposal, reject=None):
        path = self.folder / "command.json"
        write(path, proposal)
        if reject is None:
            return self._witness(proposal, run(self.aps, self.kind, *self.args, "--command", path))
        failed = subprocess.run([self.aps, "fleet", self.kind, *self.args, "--command", path],
                                check=False, text=True, capture_output=True)
        require(failed.returncode != 0 and reject in failed.stderr,
                f"expected rejection {reject!r}, got {failed.returncode} {failed.stderr!r}")
        # Assertions against the fresh process catch partial state changes.
        self.read()
        self.refusals += 1
        write(self.folder / f"rejected-{self.refusals:02d}.json",
              {"proposal": proposal, "unchangedHead": self.state["head"], "reason": reject})
        return None

    def apply(self, role, action, *, reject=None, **fields):
        operation = {"action": action, **fields}
        request = timed(expected=self.state["head"], operation=operation)
        signed = self.sign(role, "profile-command", request)
        return self.submit({"command": "apply", "request": signed}, reject)

    def audit(self):
        result = run(self.aps, "audit-waves", *self.args)
        require(result["head"] == self.state["head"] and result["anchored"] and result["replayed"],
                "delivery audit did not reproduce the witnessed head")
        return result
