"""Missing or negative replay and recovery evidence must prevent a passing CI result."""
from copy import deepcopy
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
from fleet_check import check_traffic


class ReportTest(unittest.TestCase):
    def test_require_each_check(self):
        report = {
            "audit": {"anchored": True, "replayed": True}, "productionTouched": False,
            "partialPromotion": "held", "completePromotion": "eligible", "outage": "held",
            "editedIR": "rejected", "sameInput": "unchanged", "equivalentEdit": "unchanged",
            "restart": "unchanged", "staging": {"stg-eu": {"replicasVerified": 2},
                                                "stg-us": {"replicasVerified": 3}}}
        check_traffic(report)
        for key in report:
            with self.subTest(key=key):
                partial = deepcopy(report)
                del partial[key]
                with self.assertRaises((KeyError, RuntimeError)):
                    check_traffic(partial)
        for key in ("anchored", "replayed"):
            with self.subTest(key=key):
                changed = deepcopy(report)
                changed["audit"][key] = False
                with self.assertRaises(RuntimeError):
                    check_traffic(changed)
        for key in ("sameInput", "equivalentEdit", "restart"):
            with self.subTest(key=key), self.assertRaises(RuntimeError):
                check_traffic({**report, key: "changed"})
