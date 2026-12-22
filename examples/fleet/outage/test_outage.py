"""Fast checks for the C6 observer clock and isolated conditional registry."""
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from actor import after, commit, exclusive, outcome, read
from alarm import evaluate


class AlarmTests(unittest.TestCase):
    def setUp(self):
        self.watch = {"waveHead": "w", "fenceHead": "f", "nonce": "n", "permitId": "p",
                      "auditDue": 109, "activationDue": 110}
        self.audit = {"anchored": True, "replayed": True, "head": "w", "checkedAt": 108}
        ticket = {"subject": {"revision": 2}, "nonce": "n"}
        self.wave = {"anchored": True, "head": "w", "progress": {"qa": {"pending": ticket}}}
        self.target = {"approved": {"generation": 2}, "active": {"generation": 1},
                       "pending": {"id": "p", "expiresAt": 110, "plan": {"generation": 2},
                                   "predecessor": {"evidenceDigest": "proof"}}}
        self.fence = {"anchored": True, "head": "f", "targets": {"qa": self.target}}

    def alerts(self, at):
        return evaluate(self.watch, self.audit, self.wave, self.fence, at)

    def test_distinct_deadlines_are_inclusive(self):
        self.assertEqual(self.alerts(108), [])
        self.assertEqual(self.alerts(109), ["missed-scheduled-audit"])
        self.assertEqual(self.alerts(110), ["missed-scheduled-audit", "overdue-activation"])

    def test_current_audit_cannot_clear_pending_activation(self):
        self.audit["checkedAt"] = 109
        self.assertEqual(self.alerts(109), [])
        self.assertEqual(self.alerts(111), ["overdue-activation"])

    def test_unrelated_unverified_or_future_audit_cannot_hide_outage(self):
        for changes in ({"head": "other"}, {"anchored": False}, {"replayed": False}, {"checkedAt": 111}):
            with self.subTest(changes=changes):
                self.audit = {**self.audit, "checkedAt": 109, "head": "w", "anchored": True,
                              "replayed": True, **changes}
                self.assertIn("missed-scheduled-audit", self.alerts(110))

    def test_observer_requires_pinned_heads(self):
        self.wave["anchored"] = False
        self.assertEqual(self.alerts(108), ["unverified-journal"])
        self.wave["anchored"] = True
        self.fence["head"] = "different"
        self.assertEqual(self.alerts(108), ["unverified-journal"])

    def test_wrong_permit_ticket_or_absent_quiescence_cannot_arm(self):
        for key, value in (("id", "other"), ("expiresAt", 111), ("predecessor", None),
                           ("plan", {"generation": 3})):
            with self.subTest(key=key):
                permit = self.target["pending"]
                original = permit[key]
                permit[key] = value
                self.assertEqual(self.alerts(108), ["different-transition"])
                permit[key] = original
        self.watch["nonce"] = "other"
        self.assertEqual(self.alerts(108), ["different-transition"])


class RegistryTests(unittest.TestCase):
    before = {"generation": "g1", "artifactDigest": "a", "registryRevision": "9", "nextSequence": 2}
    release = {"expectedGeneration": "g1", "sequence": 2, "generation": "g2", "releaseDigest": "b"}

    def test_exact_baseline_or_successor_required(self):
        successor = after(self.before, self.release)
        self.assertEqual(outcome(self.before, self.release, self.before), "absent")
        self.assertEqual(outcome(self.before, self.release, successor), "applied")
        for state in (self.before, successor):
            for key in state:
                with self.subTest(key=key, generation=state["generation"]):
                    with self.assertRaisesRegex(ValueError, "ambiguous"):
                        outcome(self.before, self.release, {**state, key: "drift"})

    def test_wrong_release_rejected_even_for_absence(self):
        with self.assertRaisesRegex(ValueError, "wrong registry baseline"):
            outcome(self.before, {**self.release, "sequence": 3}, self.before)

    def test_exclusion_and_replayed_effect(self):
        with TemporaryDirectory() as root:
            folder = Path(root)
            (folder / "effect").mkdir()
            with exclusive(folder) as path:
                with self.assertRaises(BlockingIOError), exclusive(folder):
                    self.fail("concurrent writer admitted")
                path.write_text(json.dumps(self.before))
                commit(path, self.before, self.release)
            with exclusive(folder) as path:
                with self.assertRaisesRegex(ValueError, "compare-and-swap lost"):
                    commit(path, self.before, self.release)
                self.assertEqual(read(path), after(self.before, self.release))


if __name__ == "__main__":
    unittest.main()
