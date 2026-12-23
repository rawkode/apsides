"""Test-only controller, CI process and single-host conditional registry."""
import contextlib
import fcntl
import json
from pathlib import Path
import subprocess
import sys

# Leave time to witness the reservation, audit both journals and start
# the observer on a shared CI runner before the real permit expires.
PERMIT_SECONDS = 12


def require(ok, message):
    if not ok:
        raise ValueError(message)


def read(path):
    return json.loads(path.read_bytes())


def emit(value):
    print(json.dumps(value), flush=True)


@contextlib.contextmanager
def exclusive(folder):
    # A real, nonblocking local exclusion check. This says nothing about
    # remote API requests. Those require independent drain evidence.
    with (folder / "writer.lock").open("a") as handle:
        fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield folder / "effect/qa.json"


def after(before, release):
    require(before["generation"] == release["expectedGeneration"]
            and before["nextSequence"] == release["sequence"], "wrong registry baseline")
    return {"generation": release["generation"], "artifactDigest": release["releaseDigest"],
            "nextSequence": release["sequence"] + 1,
            "registryRevision": str(int(before["registryRevision"]) + 1)}


def outcome(before, release, observed):
    expected = after(before, release)
    if observed == before:
        return "absent"
    if observed == expected:
        return "applied"
    raise ValueError("ambiguous registry observation")


def commit(path, before, release):
    # Called under exclusive() by the only two possible local writers.
    require(read(path) == before, "registry compare-and-swap lost")
    next_state = after(before, release)
    temp = path.with_suffix(".pending")
    temp.write_text(json.dumps(next_state))
    temp.replace(path)
    require(read(path) == next_state, "registry read-back mismatch")


def preflight(aps, context, expected):
    # Production Reservation::load runs before identity exchange. The empty
    # policy deliberately stops a fresh invocation there, without a credential.
    descriptor = read(context)
    require(read(Path(descriptor["identityPolicy"])) == {}, "expected the offline identity stop")
    probe = subprocess.run([aps, "fleet", "deploy", "--context", context], timeout=8,
                           capture_output=True, text=True, check=False)
    require(probe.returncode != 0 and expected in probe.stderr,
            f"deployment did not stop at {expected!r} (exit {probe.returncode}): "
            f"{probe.stderr.strip()[:512]}")


def worker(aps, folder, mode):
    with exclusive(folder) as registry:
        lane = folder / "fence-qa-01"
        reply = subprocess.check_output([
            aps, "fleet", "fence", "--policy", lane / "policy.json", "--database",
            lane / "state.db", "--command", folder / "quiesce.json"], timeout=8)
        emit(json.loads(reply))
        require(input() == "witnessed", "missing independent checkpoint")
        context = folder / "invocation.json"
        preflight(aps, context, "invalid workload identity policy")
        ticket = read(Path(read(context)["ticket"]))
        require(read(registry) == read(folder / "baseline.json"), "baseline drift")
        if mode == "lost-receipt":
            commit(registry, read(folder / "baseline.json"), ticket["subject"]["release"])
        emit({"boundary": mode})
        # Deterministic interruption point. No child or CLI command is running.
        require(input() == "acknowledge", "completion withheld")


if __name__ == "__main__":
    role, binary, root = sys.argv[1:]
    if role == "controller":
        with exclusive(Path(root)) as state:
            emit({"reconciled": read(state)["generation"]})
            require(input() == "quiesce", "unexpected controller command")
    else:
        require(role in ("before-effect", "lost-receipt"), "unknown worker boundary")
        worker(binary, Path(root), role)
