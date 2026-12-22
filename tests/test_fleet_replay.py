"""Regression tests against the freshly collected, unsigned HTTPS report."""
from copy import deepcopy
import json
import os
from pathlib import Path
import sys
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
from fleet_replay import check_replay


@unittest.skipUnless(os.getenv("APSIDES_REACTIVE_REPORT"), "requires fleetTest HTTPS report")
class ReplayCoverage(unittest.TestCase):
    def setUp(self):
        self.report = json.loads(Path(os.environ["APSIDES_REACTIVE_REPORT"]).read_bytes())

    def test_rejects_substitutions_despite_matching_totals(self):
        root = ROOT / "verification/traces"
        check_replay(self.report, root)
        for keys, replacement in (
            (("invocations", "config"), 5),
            (("engine", "rejected"), 1),
            (("isolation", "untrustedTLS"), "accepted"),
            (("traces", "snapshot", 1), self.report["traces"]["snapshot"][0]),
            (("traces", "snapshot", 0, "denied", 0), "!rollout"),
            (("traces", "routing", 0, "commandSha256"), "0" * 64),
            (("traces", "routing", 1, "observed", "observedGreenPer100"), [0, 100, 100]),
            (("traces", "failover", 1, "observed", "fenced"), False),
            (("traces", "failover", 1, "observed", "fenced"), 1),
            (("traces", "failover", 0, "observed", "assessments", 1, "sequence"), 82),
            (("traces", "snapshot", 0, "observed", "rollouts"), True),
            (("exercises", "recoveryDeadline", "primary"), "west"),
            (("exercises", "recoveryDeadline", "epoch"), 2),
            (("exercises", "recoveryDeadline", "fenced"), False),
            (("exercises", "recoveryDeadline", "assessments", 0, "elapsed"), 301),
            (("exercises", "workflow", "exhausted", "attempts", "scan"), 0),
            (("exercises", "workflow", "replaced", "cleanups"), 1),
            (("exercises", "workflow", "replaced", "cleanups"), False),
            (("exercises", "capacity", "readyBeforePeak"), 0),
            (("exercises", "incidents", "freezes"), 0),
            (("exercises", "delivery", "blocked"), ["no-production-approval"]),
            (("exercises", "delivery", "blocked", 0), "expired"),
            (("exercises", "previews", "blocked"), []),
        ):
            with self.subTest(keys=keys):
                report = deepcopy(self.report)
                dest = report
                for key in keys[:-1]:
                    dest = dest[key]
                dest[keys[-1]] = replacement
                with self.assertRaises(RuntimeError):
                    check_replay(report, root)


if __name__ == "__main__":
    unittest.main()
