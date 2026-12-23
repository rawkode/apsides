"""One-shot, independent test observer. No signing keys, scheduler or recovery commands."""
import json
from pathlib import Path
import subprocess
import sys
import time

from actor import PERMIT_SECONDS, emit, read, require


def evaluate(watch, audit, wave, fence, now):
    """Classify overdue work only for the witnessed incident being monitored."""
    alarms = []
    if not (audit.get("anchored") and audit.get("replayed") and audit["head"] == watch["waveHead"]
            and watch["auditDue"] <= audit["checkedAt"] <= now):
        if now >= watch["auditDue"]:
            alarms.append("missed-scheduled-audit")
    if not (wave.get("anchored") and fence.get("anchored")
            and wave.get("head") == watch["waveHead"] and fence.get("head") == watch["fenceHead"]):
        return alarms + ["unverified-journal"]
    ticket = wave["progress"]["qa"].get("pending")
    target = fence["targets"]["qa"]
    permit = target.get("pending")
    if not (ticket and ticket["nonce"] == watch["nonce"] and permit
            and permit["id"] == watch["permitId"] and permit["predecessor"]
            and permit["expiresAt"] == watch["activationDue"]
            and ticket["subject"]["revision"] == permit["plan"]["generation"]
            and permit["plan"] == target["approved"] and target["active"] != target["approved"]):
        return alarms + ["different-transition"]
    if now >= watch["activationDue"]:
        alarms.append("overdue-activation")
    return alarms


def check(aps, folder, watch):
    def status(command, lane):
        return json.loads(subprocess.check_output([
            aps, "fleet", command, "--policy", lane / "policy.json", "--database",
            lane / "state.db"], timeout=5, stderr=subprocess.DEVNULL))
    wave = status("waves", folder / "delivery")
    fence = status("fence", folder / "fence-qa-01")
    return evaluate(watch, read(folder / "last-audit.json"), wave, fence, int(time.time()))


def observe(aps, folder):
    watch = read(folder / "watch.json")
    remaining = watch["activationDue"] - time.time()
    require(0 < remaining <= PERMIT_SECONDS and not check(aps, folder, watch), "incident not armed")
    emit({"armed": True})
    # No heartbeat or wake-up signal from the worker is needed to alarm.
    time.sleep(max(0, min(remaining, watch["activationDue"] - time.time())))
    require(time.time() >= watch["activationDue"], "clock regressed")
    return check(aps, folder, watch)


if __name__ == "__main__":
    try:
        alerts = observe(sys.argv[1], Path(sys.argv[2]))
    except (KeyError, TypeError, ValueError, OSError, subprocess.SubprocessError):
        alerts = ["evidence-unavailable"]
    emit({"alarms": alerts, "workloadHealth": "unknown"})
    sys.exit(2 if alerts else 0)
