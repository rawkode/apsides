"""Synthetic release approvals against real namespaced objects and monitor status."""
from copy import deepcopy
from dataclasses import dataclass, replace

from effects import image, ready, revision, verify_ready
from objects import NS, check, identity, refused


@dataclass(frozen=True)
class Approval:
    wave: str
    digest: str
    evidence: tuple
    prior: tuple
    verified_at: int
    issued_at: int
    until: int

    def valid(self, wave, digest, evidence, now):
        return (self.wave == wave and self.digest == digest and self.evidence == evidence
                and self.verified_at < self.issued_at <= now < self.until <= self.issued_at + 240)


def release(owners):
    lab, candidate = owners.lab, owners.release
    pre, prod = (owners.workloads[key] for key in ("pre-production", "production"))

    def issue(wave, digest, target, verify):
        # The fixture approver can only grant a verified, still-current snapshot.
        evidence, prior = verify(), revision(target.read())
        verified = lab.now
        lab.now += 1
        check(verify() == evidence and revision(target.read()) == prior, "changed during approval")
        return Approval(wave, digest, evidence, prior, verified, lab.now, lab.now + 240)

    def gates(wave, request, metrics, provenance):
        check(not owners.freeze.read().get("data"), "promotion frozen")
        required = ["qa", "stg-eu", "stg-us"]
        if wave == "production":
            required.append("pre-production")
        health = tuple((key, verify_ready(owners.workloads[key], candidate)) for key in required)
        lab.validate(request, metrics, provenance)
        check(metrics.result["decision"] == "proceed" and provenance.result["decision"] == "eligible"
              and request.result["decision"] == "propose" and request.result["next"] == wave
              and request.result["occurrenceId"] == request.data["occurrenceId"], "release gates held")
        return request.pin, metrics.pin, provenance.pin, health

    def approve(wave, request, metrics, provenance):
        return issue(wave, candidate, owners.workloads[wave],
                     lambda: gates(wave, request, metrics, provenance))

    def promote(wave, request, metrics, provenance, approval, *, lose_reply=False, interrupt=None):
        obj = owners.workloads[wave]
        desired = deepcopy(obj.desired)
        desired["metadata"]["annotations"] = {"lab.example/receipt": request.data["occurrenceId"]}
        desired["spec"]["template"]["spec"]["containers"][0]["image"] = "shop.example/store@" + candidate

        def guard():
            evidence = gates(wave, request, metrics, provenance)
            check(approval and approval.valid(wave, candidate, evidence, lab.now)
                  and (approval.prior == revision(obj.live) or desired == obj.desired), "wrong approval")

        return obj.commit(desired, guard, lose_reply=lose_reply, after_preview=interrupt)

    metrics = lab.issue("slo")
    request = lab.issue("promotion")
    revoked = lab.issue("supply-chain", revoked="true")
    refused(lambda: approve("pre-production", request, metrics, revoked), "release gates held")
    provenance = lab.issue("supply-chain")
    us = owners.workloads["stg-us"]
    ready(us, False)
    refused(lambda: approve("pre-production", request, metrics, provenance), "stale deployment health")
    ready(us)
    approve_pre = approve("pre-production", request, metrics, provenance)
    refused(lambda: promote("pre-production", request, metrics, provenance, approve_pre,
                            interrupt=lambda: setattr(lab, "now", int(metrics.result["expiresAt"]))),
            "expired evidence")
    check(revision(pre.read()) == approve_pre.prior, "expired dry run persisted")
    # Keep the clock advancing. Require fresh inputs and approval after expiry.
    metrics = lab.issue("slo")
    request = lab.issue("promotion")
    provenance = lab.issue("supply-chain")
    refused(lambda: promote("pre-production", request, metrics, provenance, approve_pre), "wrong approval")
    approve_pre = approve("pre-production", request, metrics, provenance)
    check(promote("pre-production", request, metrics, provenance, approve_pre, lose_reply=True),
          "pre-production did not advance")
    check(not promote("pre-production", request, metrics, provenance, approve_pre), "replayed occurrence")

    # A request claiming approval cannot replace the independent approver.
    def production_request():
        return lab.issue("promotion", requested="production", preprodDigest=candidate,
                         productionApproval=candidate)

    def grant():
        return approve("production", next_request, metrics, provenance)

    def deploy(approval, interrupt=None):
        return promote("production", next_request, metrics, provenance, approval, interrupt=interrupt)

    next_request = production_request()
    refused(grant, "stale deployment health")
    refused(lambda: deploy(None), "stale deployment health")
    ready(pre)
    refused(lambda: deploy(None), "wrong approval")
    next_request = production_request()
    approval = grant()
    refused(lambda: deploy(replace(approval, issued_at=approval.verified_at)), "wrong approval")

    def refresh_health():
        ready(pre, False)
        ready(pre)

    # Same UID, generation, healthy verdict and request. Only the verified status version moved.
    refused(lambda: deploy(approval, refresh_health), "wrong approval")
    refused(lambda: deploy(approval), "wrong approval")
    approval = grant()
    metrics = lab.issue("slo")
    refused(lambda: deploy(approval), "wrong approval")
    approval = grant()
    provenance = lab.issue("supply-chain", revoked="true")
    refused(lambda: deploy(approval), "release gates held")
    provenance = lab.issue("supply-chain")
    refused(lambda: deploy(approval), "wrong approval")
    check(revision(prod.read()) == approval.prior, "stale approval changed production")
    approve_prod = grant()
    check(deploy(approve_prod), "production did not advance")
    ready(prod)
    verify_ready(prod, candidate)
    deployed = prod.live["metadata"]["generation"]

    # A monitored freeze can stop the wave. It cannot itself choose a rollback image.
    burn = lab.issue("slo", shortErrors="72", longErrors="720")
    incident = lab.issue("incident")
    freeze = {**owners.freeze.desired, "data": {"subject": candidate, "case": incident.result["caseKey"]}}

    def freeze_guard():
        verify_ready(prod, candidate)
        lab.validate(burn, incident)
        check(burn.result["decision"] == "freeze" and incident.result["remediation"] == "freeze-promotions"
              and incident.data["activeDigest"] == candidate, "unverified incident")

    owners.freeze.commit(freeze, freeze_guard, lose_reply=True)
    check(not owners.freeze.commit(freeze, freeze_guard), "repeated incident")
    refused(lambda: deploy(approve_prod), "promotion frozen")
    recovery = deepcopy(prod.desired)
    recovery["metadata"]["annotations"] = {"lab.example/receipt": "approved-recovery"}
    recovery["spec"]["template"]["spec"]["containers"][0]["image"] = "shop.example/store@" + owners.stable

    def rollback_evidence():
        freeze_guard()
        blue = verify_ready(owners.workloads["blue"], owners.stable)
        observed = owners.freeze.read()
        check(observed["data"] == freeze["data"], "missing freeze")
        return burn.pin, incident.pin, identity(observed), blue

    def rollback(approval):
        def guard():
            evidence = rollback_evidence()
            check(approval and approval.valid("rollback", owners.stable, evidence, lab.now)
                  and approval.prior == revision(prod.live), "wrong rollback approval")

        return prod.commit(recovery, guard)

    refused(lambda: rollback(approve_prod), "wrong rollback approval")
    recovery_grant = issue("rollback", owners.stable, prod, rollback_evidence)
    ready(owners.workloads["blue"], False)
    refused(lambda: rollback(recovery_grant), "stale deployment health")
    ready(owners.workloads["blue"])
    refused(lambda: rollback(recovery_grant), "wrong rollback approval")
    rollback(issue("rollback", owners.stable, prod, rollback_evidence))
    recovered = prod.read()
    check(recovered["metadata"]["generation"] == deployed + 1 and image(recovered).endswith("@" + owners.stable),
          "rollback failed to create a new generation")
    check(pre.writes == 1 and prod.writes == 2 and owners.freeze.writes == 1, "extra write")
    return {"preProductionWrites": pre.writes, "productionGeneration": deployed,
            "staleApprovalsHeld": ["pre-production status", "metrics", "provenance", "recovery readiness"],
            "recoveryGeneration": recovered["metadata"]["generation"], "freezes": owners.freeze.writes}


def capacity(owners):
    lab, obj = owners.lab, owners.workloads["capacity"]
    hpas = f"/apis/autoscaling/v2/namespaces/{NS}/horizontalpodautoscalers"

    def resize(record):
        desired = deepcopy(obj.desired)
        count = int(record.result["replicas"])
        desired["spec"]["replicas"] = count

        def guard():
            auto = lab.api.request(hpas, user="capacity")
            check(not auto["metadata"].get("continue") and not any(
                item["spec"]["scaleTargetRef"]["name"] == obj.name for item in auto["items"]),
                "delegated to HPA")
            lab.validate(record)
            check(record.result["decision"] == "propose" and 2 <= count <= 6
                  and record.data["mode"] == "fixed" and
                  obj.read()["spec"]["replicas"] == int(record.data["current"]), "invalid scale request")

        obj.commit(desired, guard)

    resize(lab.invoke("capacity"))
    ready(obj)
    verify_ready(obj, owners.release)
    lab.api.request(hpas, "POST", {"kind": "HorizontalPodAutoscaler", "apiVersion": "autoscaling/v2",
        "metadata": {"name": "external"}, "spec": {"minReplicas": 2, "maxReplicas": 6,
            "scaleTargetRef": {"kind": "Deployment", "apiVersion": "apps/v1", "name": obj.name}}})
    refused(lambda: resize(lab.issue("capacity", loadRps="580", current="5")), "delegated to HPA")
    check(obj.read()["spec"]["replicas"] == 5 and obj.writes == 1, "overrode HPA")
    return {"replicas": 5, "hpaConflict": "held"}
