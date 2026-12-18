"""Synthetic release approvals against real namespaced objects and monitor status."""
from copy import deepcopy
from dataclasses import dataclass

from effects import image, ready, verify_ready
from objects import NS, check, identity, refused


@dataclass(frozen=True)
class Approval:
    wave: str
    digest: str
    request: tuple
    prior: tuple
    until: int


def release(owners):
    lab, candidate = owners.lab, owners.release
    pre, prod = (owners.workloads[key] for key in ("pre-production", "production"))

    def promote(wave, request, metrics, provenance, approval, *, lose_reply=False, interrupt=None):
        obj = owners.workloads[wave]
        desired = deepcopy(obj.desired)
        desired["metadata"]["annotations"] = {"lab.example/receipt": request.data["occurrenceId"]}
        desired["spec"]["template"]["spec"]["containers"][0]["image"] = "shop.example/store@" + candidate

        def guard():
            check(not owners.freeze.read().get("data"), "promotion frozen")
            required = ["qa", "stg-eu", "stg-us"]
            if wave == "production":
                required.append("pre-production")
            for key in required:
                verify_ready(owners.workloads[key], candidate)
            lab.validate(request, metrics, provenance)
            check(metrics.result["decision"] == "proceed" and provenance.result["decision"] == "eligible"
                  and request.result["decision"] == "propose" and request.result["next"] == wave
                  and request.result["occurrenceId"] == request.data["occurrenceId"], "release gates held")
            check(approval and approval.wave == wave and approval.digest == candidate
                  and approval.request == request.output and approval.until > lab.now
                  and (approval.prior == identity(obj.live) or desired == obj.desired), "wrong approval")

        return obj.commit(desired, guard, lose_reply=lose_reply, after_preview=interrupt)

    metrics = lab.invoke("slo")
    request = lab.invoke("promotion")
    revoked = lab.issue("supply-chain", revoked="true")
    approve_pre = Approval("pre-production", candidate, request.output, identity(pre.live), lab.now + 300)
    refused(lambda: promote("pre-production", request, metrics, revoked, approve_pre), "release gates held")
    provenance = lab.issue("supply-chain")
    us = owners.workloads["stg-us"]
    ready(us, False)
    refused(lambda: promote("pre-production", request, metrics, provenance, approve_pre),
            "stale deployment health")
    ready(us)
    refused(lambda: promote("pre-production", request, metrics, provenance, approve_pre,
                            interrupt=lambda: setattr(lab, "now", int(metrics.result["expiresAt"]))),
            "expired evidence")
    check(identity(pre.read()) == approve_pre.prior, "expired dry run persisted")
    # Keep the clock advancing. Require fresh inputs and approval after expiry.
    metrics = lab.issue("slo")
    request = lab.issue("promotion")
    provenance = lab.issue("supply-chain")
    refused(lambda: promote("pre-production", request, metrics, provenance, approve_pre), "wrong approval")
    approve_pre = Approval("pre-production", candidate, request.output, identity(pre.live), lab.now + 240)
    check(promote("pre-production", request, metrics, provenance, approve_pre, lose_reply=True),
          "pre-production did not advance")
    check(not promote("pre-production", request, metrics, provenance, approve_pre), "replayed occurrence")
    next_request = lab.issue("promotion", requested="production", preprodDigest=candidate,
                             productionApproval=candidate)
    approve_prod = Approval("production", candidate, next_request.output, identity(prod.live), lab.now + 240)

    def deploy(approval):
        return promote("production", next_request, metrics, provenance, approval)

    refused(lambda: deploy(approve_prod), "stale deployment health")
    ready(pre)
    refused(lambda: deploy(None), "wrong approval")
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

    def rollback(approval):
        def guard():
            freeze_guard()
            verify_ready(owners.workloads["blue"], owners.stable)
            check(owners.freeze.read()["data"] == freeze["data"] and approval.wave == "rollback"
                  and approval.prior == identity(prod.live) and approval.request == incident.output
                  and approval.digest == owners.stable and lab.now < approval.until, "wrong rollback approval")

        return prod.commit(recovery, guard)

    refused(lambda: rollback(approve_prod), "wrong rollback approval")
    rollback(Approval("rollback", owners.stable, incident.output, identity(prod.live), lab.now + 120))
    recovered = prod.read()
    check(recovered["metadata"]["generation"] == deployed + 1 and image(recovered).endswith("@" + owners.stable),
          "rollback failed to create a new generation")
    check(pre.writes == 1 and prod.writes == 2 and owners.freeze.writes == 1, "extra write")
    return {"preProductionWrites": pre.writes, "productionGeneration": deployed,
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
