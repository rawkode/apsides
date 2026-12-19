"""Read-back and integrity regressions without Docker or Kubernetes."""
from copy import deepcopy
from pathlib import Path
import sys
import tempfile
import unittest

from flux_local.binaries import PINS, verified
from pins import PODINFO, pinned

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from fleet_drills import FLUX_VALUES, check_flux


class ControllerTests(unittest.TestCase):
    def test_controller_pins_reject_replacement(self):
        with tempfile.TemporaryDirectory() as root:
            for name, (version, _) in PINS.items():
                self.assertRegex(pinned(f"ghcr.io/fluxcd/{name}:{version}"), r"@sha256:[a-f0-9]{64}$")
                fake = Path(root) / name
                fake.write_bytes(b"wrong")
                with self.assertRaisesRegex(ValueError, "unpinned"):
                    verified(name, fake)

    def test_hold_mixed_or_stale_evidence(self):
        def step(index, count, generation):
            sha = str(index) * 40
            values, config = FLUX_VALUES[count]
            return {"commit": sha, "marker": index == 1, "version": index, "generation": generation,
                    "sourceArtifact": "sha256:" + str(index) * 64, "chartArtifact": "sha256:" + str(index + 4) * 64,
                    "values": values, "configDigest": config, "replicas": count,
                    "chart": PODINFO + "+" + sha[:12],
                    "uids": [f"00000000-0000-0000-0000-00000000000{n}" for n in range(3)]}

        result = {"steps": [step(1, 2, 1), step(2, 3, 2), step(3, 2, 5)], "scope": "loopback",
                  "conflict": 409, "pruned": True, "restart": True, "driftRecovered": 4,
                  "sourceCommit": "4" * 40, "render": "sha256:" + "a" * 64, "staleRevision": "held",
                  "applicationReadiness": "untested"}
        parent = {"gitCommit": result["sourceCommit"], "render": result["render"], "flux": result,
                  "readBack": "verified", "effectCount": 1, "remote": False, "wave": "pre-production",
                  "approval": "fixture", "excluded": "Helm test hooks", "cursor": 42,
                  **{k: "held" for k in ("staleApproval", "conflict", "replay", "changedInput",
                                         "delayedExpiry", "clockRollback")}}
        report = {"version": "v1.34.3", "fixtures": 12, "invocations": 70, "gitPromotion": parent}
        check_flux(report)
        for key, value in (("approval", "forged"), ("wave", "production"), ("excluded", ""), ("cursor", 0)):
            with self.subTest(key=key), self.assertRaises(RuntimeError):
                check_flux({**report, "gitPromotion": {**parent, key: value}})
        for key in ("commit", "chart", "values", "configDigest", "generation", "marker",
                    "version", "replicas", "sourceArtifact", "chartArtifact"):
            mixed = deepcopy(report)
            steps = mixed["gitPromotion"]["flux"]["steps"]
            steps[1][key] = steps[0][key]
            with self.subTest(key=key), self.assertRaises(RuntimeError):
                check_flux(mixed)
        for key, forged in (("sourceCommit", "5" * 40), ("render", "sha256:" + "b" * 64),
                            ("driftRecovered", 3), ("applicationReadiness", "verified")):
            with self.subTest(key=key), self.assertRaises(RuntimeError):
                check_flux({**report, "gitPromotion": {**parent, "flux": {**result, key: forged}}})
