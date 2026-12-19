"""One disposable local worker. Reuse the C6 lock, CAS and offline deploy preflight."""
from contextlib import closing
from pathlib import Path
import sqlite3
import sys

from store import Audit, Witness
from actor import commit, emit, exclusive, preflight, read, require
from demo import digest, run


def clock(path, column):
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
        return db.execute(f"SELECT {column} FROM clock_v1 WHERE id=1").fetchone()[0]


def view(aps, local):
    """Reopen every store. Read clock floors before even diagnostic CLI reads advance them."""
    delivery = local / "delivery"
    fence = local / "fence-qa-01"
    clocks = {"waves": clock(delivery / "state.db", "now"),
              "fence": clock(fence / "state.db.clock", "watermark")}
    audit = Audit(local / "audit.db").status()
    wave = run(aps, "audit-waves", "--policy", delivery / "policy.json",
               "--database", delivery / "state.db")
    barrier = run(aps, "fence", "--policy", fence / "policy.json", "--database", fence / "state.db")
    wave_pin = read(delivery / "checkpoint.json")
    fence_pin = read(fence / "checkpoint.json")
    require(wave["anchored"] and wave["replayed"] and barrier["anchored"]
            and wave["head"] == wave_pin["payload"]["head"]
            and barrier["head"] == fence_pin["payload"]["head"], "local heads not anchored")
    sample = read(local / "snapshots/qa-01.json")
    projection = read(fence / "qa-projection.json")
    require(sample["payload"] == projection["payload"]["snapshot"], "inconsistent facts")
    return {"authorization": wave_pin, "fence": fence_pin, "audit": audit, "clocks": clocks,
            "registry": read(local / "effect/qa.json"),
            "facts": {"capturedAt": sample["payload"]["capturedAt"], "snapshot": digest(sample),
                      "projection": digest(projection)}}


def cache(view):
    return {k: digest(v) for k, v in view.items() if k != "clocks"}


def dispatch(aps, local):
    with exclusive(local) as registry:
        effect = read(local / "effect-intent.json")
        witnessed = Witness(local.parent / "protected/witness.db")
        current = view(aps, local)
        require(read(local / "cache.json") == cache(current), "stale derived cache")
        preflight(aps, local / "invocation.json", "invalid workload identity policy")
        witnessed.claim(current, effect)
        release = effect["ticket"]["subject"]["release"]
        commit(registry, effect["before"], release)
        return Audit(local / "audit.db").offer({"accepted": digest(effect)})


if __name__ == "__main__":
    delivered = dispatch(sys.argv[1], Path(sys.argv[2]))
    emit({"accepted": True, "eventQueued": delivered})
    require(input() == "ack", "response lost")
