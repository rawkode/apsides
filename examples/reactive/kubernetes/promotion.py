"""Signed occurrence → live ConfigMaps → locked V8 → local compare-and-swap Git."""
from dataclasses import asdict
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import time
from unittest.mock import patch

from objects import ROOT, check, refused

sys.path.insert(0, str(ROOT / "examples" / "fleet"))
from demo import digest, key_pair, sign, write
from git_owner import PATCH, SUBJECT, Repository
from lab import lab as upstream

INPUT = "apsides.dev/occurrence-input/v1"
RECEIPT = "apsides.dev/occurrence-receipt/v1"


class Lane:
    def __init__(self, aps, root, first):
        self.request = root / "command.json"
        self.keys = {name: root / (name + ".der") for name in ("ingress", "receipt", "recovery")}
        self.scope = {"tenant": "shop", "domain": "shop-reactive", "generation": 1,
                      "scenario": "promotion", "subjectDigest": SUBJECT}
        policy = root / "policy.json"
        write(policy, {"scope": self.scope, "firstSequence": first, "receiptLimit": 8, "maxAttempts": 2,
                       **{k + "Key": key_pair(key) for k, key in self.keys.items()}})
        self.command = [aps, "fleet", "inbox", "--policy", policy, "--database", root / "lane.sqlite"]
        status = self.send("status", initialize=True)
        check(status["cursor"] == first - 1 and not status["outstanding"], "unexpected genesis")

    def send(self, op, *, initialize=False, deny=None, **fields):
        # Reopen the lane for every operation, including recovery. No credentials
        # or Git write authority are visible to the handler.
        write(self.request, {"command": op, **fields})
        options = ["--initialize"] if initialize else ["--command", self.request]
        reply = subprocess.run([*self.command, *options], capture_output=True, text=True, timeout=15)
        if deny:
            check(reply.returncode and deny in reply.stderr, "expected inbox refusal: " + deny)
            return
        check(reply.returncode == 0, "inbox operation failed: " + op)
        return json.loads(reply.stdout)


def request(lab, lane, sequence):
    at = int(time.time())
    data = {**lab.inputs["promotion"].read()["data"],
            "subjectDigest": SUBJECT, "sequence": str(sequence), "occurrenceId": f"release-{sequence}",
            "observedAt": str(at), "asOf": str(at), "expiresAt": str(at + 260),
            "requested": "pre-production", "qaDigest": SUBJECT, "stgEuDigest": SUBJECT,
            "stgUsDigest": SUBJECT, "preprodDigest": "none", "productionDigest": "none",
            "productionApproval": "none", "testsPassed": "true", "slo": "proceed"}
    envelope = sign(lane.keys["ingress"], INPUT, {"scope": lane.scope, "data": data})
    status = lane.send("accept", input=envelope)
    key = status["outstanding"]["key"]
    lane.send("accept", input=envelope, deny="occurrence lane occupied")
    published = lane.send("publish")["publication"]
    check(published == data, "publication changed")
    lab.now = at
    record = lab.publish("promotion", published)
    lab.validate(record, subject=SUBJECT)
    check(record.result["next"] == "pre-production" and record.result["decision"] == "propose",
          "unexpected promotion request")
    item = lab.inputs["promotion"]
    current = item.read()
    changed = {**current, "data": {**published, "productionApproval": SUBJECT}}
    calls = lab.calls
    with patch.object(item, "read", return_value=changed):
        refused(lambda: lab.invoke("promotion", expected=published), "admitted publication changed")
    check(lab.calls == calls, "edited signed publication reached V8")
    check(lab.invoke("promotion", expected=published) == record, "handler replay changed")
    lane.send("dispatch", key=key, decision={**record.result, "next": "production"},
              deny="mismatched occurrence result")
    handoff = lane.send("dispatch", key=key, decision=record.result)
    ticket = handoff["outstanding"]["ticket"]
    check(handoff["outstanding"]["phase"] == "uncertain" and ticket["attempt"] == 1
          and ticket["key"] == key and ticket["inputDigest"] == digest(envelope)
          and ticket["decisionDigest"] == digest(record.result), "ticket mismatch")
    return envelope, ticket, record


def recover(lane, repo, change, ticket, record, envelope):
    # Simulate a lost success reply. Resolve via read-back only, never from a
    # status ticket alone and never by invoking the mutating sink a second time.
    pending = lane.send("status")["outstanding"]
    check(pending["ticket"] == ticket and pending["phase"] == "uncertain", "lost dispatch")
    lane.send("dispatch", key=ticket["key"], decision=record.result,
              deny="occurrence held or awaiting retry")
    lane.send("publish", deny="occurrence held or awaiting retry")
    refused(lambda: repo.read_back(change, {**ticket, "attempt": 2}), "unconfirmed Git effect")
    head = repo.read_back(change, ticket)
    at = int(time.time())
    proof = {"ticket": ticket, "observedAt": at, "expiresAt": at + 120, "outcome": "applied"}
    wrong = sign(lane.keys["ingress"], RECEIPT, proof)
    lane.send("resolve", receipt=wrong, deny="signature does not match")
    receipt = sign(lane.keys["receipt"], RECEIPT, proof)
    confirmed = lane.send("resolve", receipt=receipt)
    sequence = int(record.data["sequence"])
    check(confirmed["cursor"] == sequence and not confirmed["outstanding"]
          and confirmed["receipts"] == [{"sequence": sequence, "key": ticket["key"],
                                          "kind": "applied", "evidenceDigest": digest(receipt)}],
          "missing durable receipt")
    lane.send("accept", input=envelope, deny="replayed or out-of-order occurrence")
    lane.send("resolve", receipt=receipt, deny="occurrence lane empty")
    check(lane.send("status")["cursor"] == sequence and head == repo.head(),
          "duplicate event changed state")
    return head


def exercise(lab, aps, cache, *, flux=False):
    with TemporaryDirectory(prefix="aps-git-") as folder, upstream(cache, live=flux) as tools:
        root = Path(folder)
        repo = Repository(root / "review.git", tools)
        sequence = int(lab.inputs["promotion"].read()["data"]["sequence"]) + 1
        lane = Lane(aps, root, sequence)
        envelope, ticket, record = request(lab, lane, sequence)

        # A protected test approver retains an exact commitment. A real owner
        # needs its own independently authenticated review and predecessor proofs.
        def authorize(review, clock=time.time):
            def guard(candidate, issued):
                before = clock()
                lab.now = int(before)
                lab.validate(record, subject=SUBJECT)
                check(issued == ticket and record.data == envelope["payload"]["data"]
                      and digest([asdict(candidate), record.pin, issued]) == review, "stale Git approval")
                # The final namespace read can take us past the deadline. Do
                # not perform more I/O between this sample and update-ref.
                after = clock()
                check(issued["issuedAt"] <= before <= after < min(
                    int(record.result["expiresAt"]), issued["expiresAt"]), "Git authority expired")
            return guard

        def delayed_read(change, review, instant):
            # Cross the deadline or regress the clock inside the last real GET.
            reading = ticket["expiresAt"] - 1
            original = lab.lease

            def delayed_lease():
                nonlocal reading
                original()
                reading = instant

            with patch.object(lab, "lease", delayed_lease):
                refused(lambda: repo.publish(change, ticket, authorize(review, lambda: reading)),
                        "Git authority expired")
            ref = repo.receipt_ref(ticket)
            check(repo.head() == change.parent
                  and repo.run("show-ref", "--verify", "--quiet", ref).returncode == 1,
                  "invalid clock changed Git refs")

        def approve(proposal):
            return digest([asdict(proposal), record.pin, ticket])

        initial = repo.candidate(repo.base, ticket)
        old = approve(initial)
        conflict = repo.commit(repo.base, {PATCH: b"{}"}, "Overlapping intent")
        refused(lambda: repo.candidate(conflict, ticket), "overlapping change")
        winner = repo.competing_change()
        check(not repo.publish(initial, ticket, authorize(old)) and repo.head() == winner,
              "lost update on competing Git change")
        fresh = repo.candidate(winner, ticket)
        check(initial.render != fresh.render, "shared edit failed to change review")
        refused(lambda: repo.publish(fresh, ticket, authorize(old)), "stale Git approval")
        check(repo.head() == winner, "old approval advanced Git")
        renewed = approve(fresh)
        delayed_read(fresh, renewed, ticket["expiresAt"])
        delayed_read(fresh, renewed, ticket["expiresAt"] - 2)
        check(repo.publish(fresh, ticket, authorize(renewed)), "fresh Git promotion did not land")
        head = recover(lane, repo, fresh, ticket, record, envelope)
        check(repo.git("rev-list", "--count", winner + ".." + head).strip() == b"1",
              "more than one promotion")
        report = {"wave": "pre-production", "cursor": sequence, "effectCount": 1,
                "gitCommit": head, "render": fresh.render, "readBack": "verified",
                "staleApproval": "held", "conflict": "held", "replay": "held",
                "delayedExpiry": "held", "clockRollback": "held", "changedInput": "held",
                "approval": "fixture", "remote": False, "excluded": "Helm test hooks"}
        if flux:
            from flux_local.reconcile import exercise as flux_sync
            report["flux"] = flux_sync(lab.api, repo, fresh, root)
            check(repo.read_back(fresh, ticket) == head, "controller moved the reviewed receipt")
        return report
