"""Small local stand-ins for an independent witness and a bounded audit transport."""
from contextlib import contextmanager, closing
import json
from pathlib import Path
import sqlite3
import sys

FLEET = Path(__file__).resolve().parent.parent
sys.path[:0] = [str(FLEET), str(FLEET / "outage"), str(FLEET / "drill")]
from actor import require
from demo import digest


@contextmanager
def connect(path, create=False):
    # Never let a missing witness or audit database look like an empty service.
    mode = "rwc" if create else "rw"
    with closing(sqlite3.connect(path.as_uri() + "?mode=" + mode, uri=True, timeout=2)) as db:
        db.execute("PRAGMA synchronous=FULL")
        db.execute("BEGIN IMMEDIATE")
        with db:
            yield db


def backup(source, destination):
    """Call SQLite's online backup API in both directions, including committed WAL pages."""
    with closing(sqlite3.connect(source.as_uri() + "?mode=ro", uri=True)) as src:
        with closing(sqlite3.connect(destination)) as dest:
            src.backup(dest)
            require(dest.execute("PRAGMA integrity_check").fetchall() == [("ok",)], "bad backup")
            require(dest.execute("PRAGMA journal_mode=WAL").fetchone() == ("wal",), "WAL unavailable")


class Audit:
    """One in-flight message. Archive writes may lag or drop an accepted API event."""
    def __init__(self, path):
        self.path = path

    def initialize(self):
        with connect(self.path, create=True) as db:
            db.execute("CREATE TABLE archive (seq INTEGER PRIMARY KEY, body TEXT, hash TEXT)")
            db.execute("CREATE TABLE transport (pending TEXT, dropped INTEGER)")
            db.execute("INSERT INTO transport VALUES (NULL,0)")

    def offer(self, event):
        with connect(self.path) as db:
            ok = db.execute("UPDATE transport SET pending=? WHERE pending IS NULL",
                            (json.dumps(event),)).rowcount == 1
            if not ok:
                db.execute("UPDATE transport SET dropped=dropped+1")
            return ok

    def flush(self):
        with connect(self.path) as db:
            raw, = db.execute("SELECT pending FROM transport").fetchone()
            require(raw is not None, "no event queued")
            seq, parent = self.chain(db)
            db.execute("INSERT INTO archive VALUES (?,?,?)",
                       (seq + 1, raw, digest([parent, seq + 1, json.loads(raw)])))
            db.execute("UPDATE transport SET pending=NULL")

    @staticmethod
    def chain(db):
        seq, parent = 0, digest("test-audit-genesis")
        for index, raw, key in db.execute("SELECT seq,body,hash FROM archive ORDER BY seq"):
            require(index == seq + 1 and key == digest([parent, index, json.loads(raw)]),
                    "broken audit chain")
            seq, parent = index, key
        return seq, parent

    def status(self):
        with connect(self.path) as db:
            seq, key = self.chain(db)
            pending, dropped = db.execute("SELECT pending,dropped FROM transport").fetchone()
            return {"sequence": seq, "digest": key, "dropped": dropped,
                    "pending": json.loads(pending) if pending is not None else None}

    def history(self):
        with connect(self.path) as db:
            self.chain(db)
            return [json.loads(row[0]) for row in db.execute("SELECT body FROM archive ORDER BY seq")]


def proposal_matches(intent, proposal, now):
    require(intent is not None, "no independently retained command")
    parent = intent["parent"]
    require(proposal["parent"] == parent and proposal["head"]["fleetId"] == parent["fleetId"]
            and proposal["head"]["sequence"] == parent["sequence"] + 1
            and proposal["commandDigest"] == digest(intent["command"])
            and intent["issuedAt"] <= proposal["acceptedAt"] <= now < intent["expiresAt"],
            "not the intended successor")


def differences(high, local):
    require(high is not None, "no independent high water")
    mismatch = high.keys() ^ local.keys()
    mismatch.update(k for k in high.keys() & local.keys() if local[k] != high[k])
    if all(local.get("clocks", {}).get(k, -1) >= value for k, value in high["clocks"].items()):
        mismatch.discard("clocks")
    return sorted(mismatch)


class Witness:
    """SQLite in a different directory models protected storage outside the restore set."""
    def __init__(self, path):
        self.path = path

    def initialize(self):
        with connect(self.path, create=True) as db:
            db.execute("CREATE TABLE checkpoints (id INTEGER PRIMARY KEY, body TEXT)")
            db.execute("CREATE TABLE intent (role TEXT PRIMARY KEY, body TEXT, claimed INTEGER)")

    @staticmethod
    def latest(db):
        row = db.execute("SELECT body FROM checkpoints ORDER BY id DESC LIMIT 1").fetchone()
        return json.loads(row[0]) if row else None

    def high(self):
        with connect(self.path) as db:
            return self.latest(db)

    def advance(self, previous, checked):
        # The caller must verify the independent evidence before proposing a successor.
        with connect(self.path) as db:
            require(self.latest(db) == previous, "witness compare-and-swap lost")
            if previous is not None:
                prior = previous["authorization"]["payload"]["head"]
                next_head = checked["authorization"]["payload"]["head"]
                row = db.execute("SELECT body FROM intent WHERE role=?", (f'head-{prior["sequence"] + 1}',)).fetchone()
                require(row and json.loads(row[0]) == next_head, "unapproved delivery head")
                if differences(previous, checked) != ["authorization"]:
                    require(checked["fence"]["payload"]["head"]["sequence"] >
                            previous["fence"]["payload"]["head"]["sequence"]
                            and checked["audit"]["sequence"] > previous["audit"]["sequence"]
                            and int(checked["registry"]["registryRevision"]) >
                            int(previous["registry"]["registryRevision"])
                            and checked["facts"]["capturedAt"] >= previous["facts"]["capturedAt"]
                            and "clocks" not in differences(previous, checked), "evidence rollback")
            db.execute("INSERT INTO checkpoints(body) VALUES (?)", (json.dumps(checked),))

    def retain(self, role, body):
        with connect(self.path) as db:
            db.execute("INSERT INTO intent VALUES (?,?,0)", (role, json.dumps(body)))

    def retained(self, role):
        with connect(self.path) as db:
            row = db.execute("SELECT body FROM intent WHERE role=?", (role,)).fetchone()
            return json.loads(row[0]) if row else None

    def claim(self, view, effect):
        # Single-use, consumed BEFORE dispatch. Never reset on crash or timeout.
        with connect(self.path) as db:
            changed = differences(self.latest(db), view)
            require(not changed, "independent mismatch: " + ", ".join(changed))
            row = db.execute("SELECT body FROM intent WHERE role='effect'").fetchone()
            require(row and json.loads(row[0]) == effect, "missing or different effect intent")
            require(db.execute("UPDATE intent SET claimed=1 WHERE role='effect' AND claimed=0")
                    .rowcount == 1, "dispatch already consumed")

    def gap(self):
        with connect(self.path) as db:
            issued = db.execute("SELECT claimed FROM intent WHERE role='effect'").fetchone()
            return issued == (1,) and not db.execute("SELECT 1 FROM intent WHERE role='receipt'").fetchone()
