"""The fleet signal evidence gate must recognize each failure by name."""
from copy import deepcopy
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
from fleet_drills import check_continuous, check_signals


class Evidence(unittest.TestCase):
    report = {
        "generations": [1, 1, 1, 2, 2], "invocations": 5, "checkpoints": 3, "rejected": 20,
        "holds": ["inactive generation", "wrong publisher", "publisher metadata",
                  "unreviewed bootstrap", "missing output enrollment", "missing checkpoint",
                  "incorrect checkpoint", "forged template", "stale output 2", "stale output 3",
                  "stale checkpoint", "previous template", "replaced publisher", "replaced source",
                  "source replaced before rollout", "output replaced before rollout",
                  "replaced handler output", "publisher frozen", "handler frozen", "rollout frozen"],
        "staging": "held", "podReadiness": "not measured",
    }

    def test_continuous_loop_requires_audited_quiescence_and_recovery(self):
        report = {"generations": [1, 2, 2, 2, 2], "replicaSets": 2, "writes": [201, 200],
                  "failedDeploymentRequests": 0, "restart": "quiet", "handler": "checkpointed",
                  "invalidInput": "held", "missedEdit": "relisted", "promotion": "held",
                  "sharedOwnership": "released"}
        check_continuous(report)
        for field, value in [("writes", [201, 200, 200]), ("failedDeploymentRequests", 1),
                             ("replicaSets", 1), ("missedEdit", "skipped"), ("promotion", "allowed"),
                             ("sharedOwnership", "conflict")]:
            with self.subTest(field=field), self.assertRaises(RuntimeError):
                check_continuous({**report, field: value})

    def test_no_hold_can_be_substituted_or_duplicated(self):
        check_signals(self.report)
        for index, label in enumerate(self.report["holds"]):
            changed = deepcopy(self.report)
            changed["holds"][index] = "unrelated"
            with self.subTest(label=label), self.assertRaises(RuntimeError):
                check_signals(changed)
        for values in [[], self.report["holds"] * 2, [str(n) for n in range(20)]]:
            with self.assertRaises(RuntimeError):
                check_signals({**self.report, "holds": values})

    def test_no_promotion_without_health(self):
        for key, value in [("staging", "eligible"), ("podReadiness", "healthy"),
                           ("generations", [1, 1, 2, 2, 2]), ("invocations", 0)]:
            with self.subTest(key=key), self.assertRaises(RuntimeError):
                check_signals({**self.report, key: value})
