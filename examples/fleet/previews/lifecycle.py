"""Single-host, platform-side PR inventory and explicit retirement adapter."""
from contextlib import closing
from dataclasses import asdict, dataclass
import fcntl
import json
import os
import re
import sqlite3
import time

from .resources import Hold, REPO, digest, hostname, name, require, resources


def positive(value):
    return type(value) is int and 0 < value < 2**63


@dataclass(frozen=True)
class Pull:
    number: int
    lifecycle: int
    version: int
    open: bool
    head: str
    repository: str
    head_repository: str


@dataclass(frozen=True)
class Grant:
    """Independent reviewer input. Never parse this from a PR or application artifact."""
    pull: Pull
    image: str
    expires_at: int


@dataclass(frozen=True)
class Retirement:
    """Verified platform decision for one exact plan, including writer drain evidence."""
    plan_digest: str
    expires_at: int
    fenced: bool
    drained: bool
    exclusive: bool


def direct(source, number):
    require(positive(number), "invalid PR number")
    try:
        pull = source.get(number)
    except OSError:
        raise Hold("PR authority unavailable") from None
    require(isinstance(pull, Pull) and positive(pull.number) and pull.number == number
            and positive(pull.lifecycle) and positive(pull.version) and type(pull.open) is bool
            and pull.repository == REPO and pull.head_repository == REPO
            and isinstance(pull.head, str) and re.fullmatch("[a-f0-9]{40}", pull.head),
            "missing, untrusted or malformed direct PR observation")
    return pull


def inventory(source):
    numbers, seen, cursor = set(), set(), None
    while True:
        require(cursor not in seen and len(seen) < 100, "incomplete PR listing")
        seen.add(cursor)
        page, cursor = source.page(cursor)
        require(isinstance(page, list) and len(page) <= 100 and all(map(positive, page)),
                "invalid PR listing")
        numbers.update(page)
        if cursor is None:
            return numbers
        require(isinstance(cursor, str) and 0 < len(cursor) <= 256, "invalid page cursor")


def record(db, pull):
    row = db.execute("SELECT body FROM observed WHERE pr=?", (pull.number,)).fetchone()
    if row:
        last = Pull(**json.loads(row[0]))
        if pull == last:
            return
        require(pull.version > last.version and pull.lifecycle >= last.lifecycle
                and (pull.lifecycle != last.lifecycle or last.open or not pull.open),
                "stale, reused or equivocal PR identity")
    with db:
        db.execute("INSERT OR REPLACE INTO observed VALUES (?,?)",
                   (pull.number, json.dumps(asdict(pull))))


class Previews:
    def __init__(self, directory, platform, source, *, initialize=False, capacity=4, clock=lambda: int(time.time())):
        require(positive(capacity) and capacity <= 64, "invalid fleet quota")
        require(directory.is_absolute() and directory.resolve() == directory and directory.is_dir()
                and directory.stat().st_uid == os.getuid() and not directory.stat().st_mode & 0o077,
                "private platform directory required")
        self.directory, self.platform, self.source = directory, platform, source
        self.clock, self.capacity = clock, capacity
        self.path = directory / "previews.db"
        if initialize:
            self.path.touch(mode=0o600, exist_ok=False)
        with self._connect() as db, db:
            policy = (platform.system_uid, capacity)
            if initialize:
                db.executescript("""
                    CREATE TABLE policy(id INTEGER PRIMARY KEY, uid TEXT, capacity INTEGER);
                    CREATE TABLE observed(pr INTEGER PRIMARY KEY, body TEXT);
                    CREATE TABLE watermark(id INTEGER PRIMARY KEY CHECK(id=1), at INTEGER NOT NULL);
                    INSERT INTO watermark VALUES(1,0);
                    CREATE TABLE slots(
                        pr INTEGER, cycle INTEGER, host TEXT UNIQUE, preview TEXT, uids TEXT, phase TEXT,
                        PRIMARY KEY(pr, cycle));
                """)
                db.execute("INSERT INTO policy VALUES (1,?,?)", policy)
            require(db.execute("SELECT uid,capacity FROM policy WHERE id=1").fetchone() == policy,
                    "wrong cluster or fleet quota")

    def _connect(self):
        require(self.path.is_file() and not self.path.is_symlink(), "missing protected inventory")
        return closing(sqlite3.connect(self.path.as_uri() + "?mode=rw", uri=True, timeout=10))

    def _time(self, db):
        # Commit every observation before checking deadlines, including denials.
        # Use the same serialized time for all workers sharing this inventory.
        with db:
            db.execute("BEGIN IMMEDIATE")
            current = self.clock()
            require(positive(current) and current < 2**63, "invalid platform clock")
            prior = db.execute("SELECT at FROM watermark WHERE id=1").fetchone()
            require(prior and current >= prior[0], "platform clock regressed")
            db.execute("UPDATE watermark SET at=? WHERE id=1", (current,))
        return current

    def scan(self, grants, approvals=()):
        # Enumerate first. A lost page or failed direct read never becomes a close.
        numbers = inventory(self.source)
        with self._connect() as db:
            numbers.update(row[0] for row in db.execute("SELECT pr FROM slots WHERE phase!='retired'"))
        results = {}
        for number in sorted(numbers):
            try:
                results[number] = self.reconcile(number, grants.get(number), approvals)
            except Hold as error:
                results[number] = {"target": None, "retirements": [], "hold": str(error)}
        return results

    def reconcile(self, number, grant=None, approvals=()):
        require(positive(number), "invalid PR number")
        # Separate local processes share a PR lock and a transactional host registry.
        with (self.directory / f"pr-{number}.lock").open("a") as lock, self._connect() as db:
            fcntl.flock(lock, fcntl.LOCK_EX)
            self._time(db)
            pull = direct(self.source, number)
            record(db, pull)
            target, retirements, active = None, [], pull.open
            rows = db.execute("SELECT preview,uids,phase FROM slots WHERE pr=? ORDER BY cycle",
                              (number,)).fetchall()
            for preview, uids, phase in rows:
                old = json.loads(preview)
                same = pull.lifecycle == old["lifecycle"]
                if same and active and phase == "reserved" and self._time(db) < old["expiresAt"]:
                    continue
                if same:
                    active = False
                if phase != "retired":
                    retirements.append(self._review(db, pull, old, json.loads(uids), approvals))
            if active and grant is not None:
                target = self._provision(db, pull, grant)
            return {"target": target, "retirements": retirements}

    def _guard(self, db, pull, deadline, old=None):
        self.platform.identify()
        current = direct(self.source, pull.number)
        if current != pull:
            # Keep the newer watermark even when this attempt is interrupted.
            record(db, current)
            raise Hold("PR changed before effect")
        now = self._time(db)
        require(now < deadline, "expired authorization")
        if old:
            require(not pull.open or pull.lifecycle > old["lifecycle"] or now >= old["expiresAt"],
                    "preview still active")

    def _provision(self, db, pull, grant):
        now = self._time(db)
        require(isinstance(grant, Grant) and grant.pull == pull and positive(grant.expires_at)
                and now < grant.expires_at <= now + 3600
                and isinstance(grant.image, str)
                and re.fullmatch("example[.]com/shop@sha256:[0-9a-f]{64}", grant.image),
                "unreviewed PR, mutable image or invalid lifetime")
        key = (pull.number, pull.lifecycle)
        ns = name(*key)
        require(len(ns) <= 40, "overlong domain")
        self._guard(db, pull, grant.expires_at)
        preview = {"pullRequest": pull.number, "lifecycle": pull.lifecycle, "head": pull.head,
                   "image": grant.image, "expiresAt": grant.expires_at}
        with db:
            db.execute("BEGIN IMMEDIATE")
            prior = db.execute("SELECT preview,uids FROM slots WHERE pr=? AND cycle=?", key).fetchone()
            if prior:
                previous = json.loads(prior[0])
                require(previous["expiresAt"] == grant.expires_at, "expiry changed")
                require(previous["head"] != pull.head or previous["image"] == grant.image,
                        "different image for same reviewed head")
                uids = json.loads(prior[1])
                db.execute("UPDATE slots SET preview=? WHERE pr=? AND cycle=?", (json.dumps(preview), *key))
            else:
                used = db.execute("SELECT count(*) FROM slots WHERE phase!='retired'").fetchone()[0]
                require(used < self.capacity, "fleet quota exhausted")
                require(not db.execute("SELECT 1 FROM slots WHERE host=?", (hostname(ns),)).fetchone(),
                        "host already reserved")
                db.execute("INSERT INTO slots VALUES (?,?,?,?,'{}','reserved')",
                           (*key, hostname(ns), json.dumps(preview)))
                uids = {}
        for resource in resources(ns):
            self.platform.ensure(resource, uids, lambda: self._guard(db, pull, grant.expires_at))
            with db:
                db.execute("UPDATE slots SET uids=? WHERE pr=? AND cycle=?", (json.dumps(uids), *key))
        live = self.platform.inspect(ns, uids)
        require(live and all(meta and not meta.get("deletionTimestamp") for meta in live.values()),
                "incomplete namespace")
        self._guard(db, pull, grant.expires_at)
        return {"stage": "preview", "clusterBinding": "preview-01", "policyRef": "platform/shop",
                "namespace": ns, "namespaceUid": uids["Namespace"], "projectionUid": uids["ConfigMap"],
                "domain": ns, "dnsLabel": ns, "preview": preview}

    def _review(self, db, pull, old, uids, approvals):
        key = (pull.number, old["lifecycle"])
        ns = name(*key)
        with db:
            db.execute("UPDATE slots SET phase='retiring' WHERE pr=? AND cycle=?", key)
        plan = {"operation": "retire-preview/v1", "cluster": self.platform.system_uid,
                "namespace": ns, "host": hostname(ns), "preview": old,
                "currentPull": asdict(pull), "uids": uids,
                "delete": [r.path for r in reversed(resources(ns))
                           if r.user == "router" or r.kind == "Namespace"]}
        proposal = {"plan": plan, "planDigest": digest(plan), "status": "review"}
        for approval in approvals:
            if approval.plan_digest != proposal["planDigest"]:
                continue
            require(isinstance(approval, Retirement) and approval.exclusive is True
                    and approval.fenced is True and approval.drained is True
                    and positive(approval.expires_at) and approval.expires_at <= self._time(db) + 300,
                    "need fresh approval, sole namespace ownership, fencing and confirmed drain")
            proposal["status"] = self._retire(db, pull, old, ns, uids, approval)
            if proposal["status"] == "retired":
                with db:
                    db.execute("UPDATE slots SET phase='retired' WHERE pr=? AND cycle=?", key)
            break
        return proposal

    def _retire(self, db, pull, old, ns, uids, approval):
        # Never force a finalizer. Confirm removal of DNS, route and certificate
        # before asking Kubernetes to retire the isolated namespace.
        self._guard(db, pull, approval.expires_at, old)
        namespace, *children = resources(ns)
        routes = [r for r in reversed(children) if r.user == "router"]
        for resource in [*routes, namespace]:
            live = self.platform.inspect(ns, uids)
            if not live:
                self._guard(db, pull, approval.expires_at, old)
                return "retired"
            if resource == namespace:
                require(not any(live[r.kind] for r in routes), "route still present")
            meta = live[resource.kind]
            if not meta:
                continue
            if meta.get("deletionTimestamp"):
                return "terminating"
            self._guard(db, pull, approval.expires_at, old)
            self.platform.delete(resource, meta)
            if self.platform.observe(resource, uids):
                return "terminating"
        return "retired"
