"""Approve an exact CLI acceptance run offline, or check its attested approval."""
import argparse
import base64
import hashlib
import json
import re
import subprocess
import tempfile
import time
from pathlib import Path

import gate
from gate import require


def candidate(dist, commit, run, attempt, reports=None):
    require(re.fullmatch("[0-9a-f]{40}", commit)
            and all(re.fullmatch("[1-9][0-9]*", n) for n in (run, attempt)), "invalid review context")
    context = {"commit": commit, "workflow": gate.WORKFLOW, "run": run, "attempt": attempt}
    for filename in (gate.MANIFEST, gate.RECEIPT, gate.ARCHIVE, gate.BOM):
        require((dist / filename).is_file() and not (dist / filename).is_symlink(), "invalid subject")
    manifest = (dist / gate.MANIFEST).read_bytes()
    require(manifest == gate.encoded(gate.manifest(dist, context)), "review context or candidate mismatch")
    stage = hashlib.sha256(manifest).hexdigest()
    receipt = (dist / gate.RECEIPT).read_bytes()
    summary = json.loads(receipt)
    observed = summary["reports"] if reports is None else gate.report_hashes(reports)
    require(set(observed) == set(gate.SCENARIOS)
            and all(re.fullmatch("[0-9a-f]{64}", v) for v in [summary["binary"], *observed.values()])
            and receipt == gate.encoded({**context, "schemaVersion": "apsides.dev/cli-acceptance/v1",
                                         "stage": stage, "reports": observed, "binary": summary["binary"]}),
            "acceptance receipt or report mismatch")
    component = json.loads((dist / gate.BOM).read_bytes())["metadata"]["component"]
    require(component["name"] == "aps" and component["version"] == commit
            and component["hashes"] == [{"alg": "SHA-256", "content": summary["binary"]}],
            "wrong accepted executable")
    return {**context, "stage": stage, "receipt": hashlib.sha256(receipt).hexdigest()}


def request(subject, issued):
    return {**subject, "schemaVersion": "apsides.dev/cli-approval/v1",
            "issuedAt": issued, "expiresAt": issued + 900}


def approve(subject, key):
    """Use only on the reviewer's trusted workstation after examining the evidence."""
    issued = int(time.time())
    with tempfile.TemporaryDirectory() as folder:
        message = Path(folder) / "request"
        message.write_bytes(gate.encoded(request(subject, issued)))
        signature = subprocess.check_output([
            "openssl", "pkeyutl", "-sign", "-rawin", "-inkey", str(key), "-in", str(message)])
    require(len(signature) == 64, "Ed25519 signature required")
    return f"{issued}." + base64.b64encode(signature).decode("ascii")


def verify(dist, subject, public_key):
    """Check a past decision. Verify the attestation of acceptedAt separately first."""
    raw = (dist / "approval.json").read_bytes()
    proof = json.loads(raw)
    issued = proof["payload"]["issuedAt"]
    at = proof["acceptedAt"]
    require(type(issued) is int and type(at) is int and 0 < issued <= at < issued + 900,
            "approval was not current at acceptance")
    payload = request(subject, issued)
    require(raw == gate.encoded({"payload": payload, "acceptedAt": at, "signature": proof["signature"]}),
            "approval does not cover candidate")
    signature = base64.b64decode(proof["signature"], validate=True)
    key = public_key.read_bytes()
    require(len(key) == 44 and key.startswith(bytes.fromhex("302a300506032b6570032100"))
            and len(signature) == 64, "Ed25519 public key and signature required")
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder)
        (path / "public").write_bytes(key)
        (path / "signature").write_bytes(signature)
        (path / "request").write_bytes(gate.encoded(payload))
        subprocess.run(["openssl", "pkeyutl", "-verify", "-rawin", "-pubin", "-keyform", "DER",
                        "-inkey", "public", "-sigfile", "signature", "-in", "request"],
                       check=True, cwd=path, capture_output=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dist", required=True, type=Path)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--run", required=True)
    parser.add_argument("--attempt", required=True)
    commands = parser.add_subparsers(dest="action", required=True)
    signer = commands.add_parser("approve")
    signer.add_argument("--reports", required=True, type=Path)
    signer.add_argument("--private-key", required=True, type=Path)
    commands.add_parser("verify").add_argument("--public-key", required=True, type=Path)
    args = parser.parse_args()
    subject = candidate(args.dist, args.commit, args.run, args.attempt, getattr(args, "reports", None))
    if args.action == "verify":
        verify(args.dist, subject, args.public_key)
    else:
        print(approve(subject, args.private_key))


if __name__ == "__main__":
    main()
