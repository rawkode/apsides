"""Fast tests for the C7/C8 local witness, backup and audit transport."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from pathlib import Path
import sqlite3
import tempfile
import unittest

from store import Audit, Witness, backup, connect, differences, digest, proposal_matches


class RestoreTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.witness = Witness(self.root / "protected.db")
        self.witness.initialize()
        self.audit = Audit(self.root / "audit.db")
        self.audit.initialize()
        self.high = {"authorization": {"payload": {"head": {"sequence": 4}}},
                     "fence": "f", "facts": "new", "registry": "generation-2",
                     "audit": self.audit.status(), "clocks": {"fence": 101, "waves": 102}}

    def test_sqlite_backup_copies_committed_wal_only(self):
        active = self.root / "active.db"
        snapshot = self.root / "copy.db"
        with closing(sqlite3.connect(active)) as db:
            db.execute("PRAGMA journal_mode=WAL")
            db.execute("CREATE TABLE data (n INTEGER)")
            db.execute("INSERT INTO data VALUES (1)")
            db.commit()
            db.execute("INSERT INTO data VALUES (2)")
            backup(active, snapshot)
        with connect(snapshot) as restored:
            self.assertEqual(restored.execute("SELECT n FROM data").fetchall(), [(1,)])

    def test_disconnected_services_never_reinitialize(self):
        for path, operation in ((self.audit.path, self.audit.status),
                                (self.witness.path, self.witness.high)):
            path.rename(path.with_suffix(".offline"))
            with self.assertRaises(sqlite3.OperationalError):
                operation()
            self.assertFalse(path.exists())

    def test_overflow_and_altered_archive_detected_on_reopen(self):
        self.assertTrue(self.audit.offer({"intent": 1}))
        self.assertFalse(self.audit.offer({"accepted": 1}))
        reopened = Audit(self.audit.path)
        self.assertEqual(reopened.status()["dropped"], 1)
        reopened.flush()
        self.assertEqual(reopened.history(), [{"intent": 1}])
        with connect(self.audit.path) as db:
            db.execute("UPDATE archive SET body='{}'")
        with self.assertRaisesRegex(ValueError, "broken audit chain"):
            self.audit.status()

    def test_each_independent_rollback_or_absence_fences_dispatch(self):
        self.witness.advance(None, self.high)
        self.witness.retain("effect", {"id": 1})
        for key in self.high:
            stale = {"waves": 102, "fence": 100} if key == "clocks" else "different"
            for copy in ({**self.high, key: stale}, {k: v for k, v in self.high.items() if k != key}):
                with self.subTest(key=key):
                    self.assertEqual(differences(self.high, copy), [key])
                    with self.assertRaisesRegex(ValueError, "independent mismatch"):
                        self.witness.claim(copy, {"id": 1})
        self.assertFalse(self.witness.gap())
        self.witness.claim({**self.high, "clocks": {"fence": 150, "waves": 151}}, {"id": 1})

    def test_missing_or_wrong_intent_and_racing_dispatch(self):
        with self.assertRaisesRegex(ValueError, "no independent high water"):
            self.witness.claim(self.high, {"id": 1})
        self.witness.advance(None, self.high)
        with self.assertRaisesRegex(ValueError, "missing or different"):
            self.witness.claim(self.high, {"id": 1})
        self.witness.retain("effect", {"id": 1})
        with self.assertRaisesRegex(ValueError, "missing or different"):
            self.witness.claim(self.high, {"id": 2})

        def attempt(_):
            try:
                Witness(self.witness.path).claim(self.high, {"id": 1})
            except ValueError as error:
                return str(error)
            return "claimed"

        with ThreadPoolExecutor(max_workers=2) as pool:
            self.assertCountEqual(pool.map(attempt, range(2)), ["claimed", "dispatch already consumed"])
        self.assertTrue(Witness(self.witness.path).gap())

    def test_stale_checkpoint_cannot_replace_unique_successor(self):
        self.witness.advance(None, self.high)
        head = {"sequence": 5, "checksum": "approved"}
        successor = {**self.high, "authorization": {"payload": {"head": head}}}
        with self.assertRaisesRegex(ValueError, "unapproved delivery head"):
            self.witness.advance(self.high, successor)
        self.witness.retain("head-5", head)
        with self.assertRaises(sqlite3.IntegrityError):
            self.witness.retain("head-5", {**head, "checksum": "alternate"})
        self.witness.advance(self.high, successor)
        with self.assertRaisesRegex(ValueError, "compare-and-swap lost"):
            self.witness.advance(self.high, self.high)
        self.assertEqual(self.witness.high(), successor)

    def test_proposal_binds_parent_command_sequence_and_time(self):
        parent = {"fleetId": "shop", "sequence": 9, "checksum": "parent"}
        intent = {"command": {"target": "qa"}, "parent": parent, "issuedAt": 100, "expiresAt": 110}
        proposal = {"head": {"sequence": 10, "fleetId": "shop"}, "parent": parent,
                    "commandDigest": digest(intent["command"]), "acceptedAt": 102}
        proposal_matches(intent, proposal, 102)
        for delta in ({"parent": {**parent, "checksum": "other"}}, {"commandDigest": "unrelated"},
                      {"head": {"sequence": 11, "fleetId": "shop"}}, {"acceptedAt": 99},
                      {"acceptedAt": 103}):
            with self.assertRaisesRegex(ValueError, "not the intended successor"):
                proposal_matches(intent, {**proposal, **delta}, 102)
        with self.assertRaisesRegex(ValueError, "not the intended successor"):
            proposal_matches(intent, proposal, 110)


if __name__ == "__main__":
    unittest.main()
