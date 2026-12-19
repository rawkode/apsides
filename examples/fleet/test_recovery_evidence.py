"""A successful single-use recovery requires the same protected allocation before and after the PUT."""
from copy import deepcopy
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
from fleet_drills import check_claim
from demo import digest


class RecoveryEvidence(unittest.TestCase):
    def test_require_scoped_conditional_claim_and_independent_readback(self):
        point = {
            "registryUid": "11111111-1111-4111-8111-111111111111", "logicalExecutor": "executor-a",
            "transition": "tceirceircfardairceirceirce-1", "generation": "gceirceircfardairceirceirce-1",
            "phase": "Staged", "revision": 1, "resourceVersion": "147", "upgrade": False,
            "drainStarted": False, "storedDigest": digest("test transition"),
        }
        ticket = digest(["recovery", point])
        complete = {
            "before": point, "after": {**point, "resourceVersion": "148"}, "ticket": ticket,
            "successfulClaims": 1, "loser": 409, "replay": "held", "registryUid": point["registryUid"],
            "kubernetes": "v1.34.3", "authorityWrite": 403, "registryList": 403,
            "observedDigest": point["storedDigest"], "observedTicket": ticket, "workloadDeployed": False,
            "blobs": "memory",
        }
        check_claim(complete)
        for key in complete:
            with self.subTest(missing=key), self.assertRaises((RuntimeError, KeyError)):
                check_claim({k: v for k, v in complete.items() if k != key})
        for key, value in (("successfulClaims", True), ("successfulClaims", 2), ("loser", 200),
                           ("observedDigest", digest("other")), ("observedTicket", digest("stale")),
                           ("registryList", 200), ("authorityWrite", 200), ("workloadDeployed", True),
                           ("replay", "accepted")):
            with self.subTest(field=key), self.assertRaises(RuntimeError):
                check_claim({**complete, key: value})
        for key, value in (("resourceVersion", "147"), ("logicalExecutor", "executor-b"),
                           ("phase", "Activated"), ("revision", 2), ("revision", True),
                           ("upgrade", 0), ("drainStarted", 0), ("storedDigest", digest("other"))):
            changed = deepcopy(complete)
            changed["after"][key] = value
            with self.subTest(change=key), self.assertRaises(RuntimeError):
                check_claim(changed)
