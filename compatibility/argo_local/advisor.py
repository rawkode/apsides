"""Apply the fixed-capacity TypeScript decision to an Argo-owned Helm review."""
import json
from pathlib import Path
import sys
import time

from argo_local.fixture import DEPLOY, NS
from lab import digest, guestbook_values, require
from pins import pinned

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "examples/reactive/kubernetes"))
from reactive_lab import CASES, Lab
from objects import USERS as REACTORS, authorize, check, identity, refused

IMAGE = pinned("gcr.io/google-samples/gb-frontend:v5")
SUBJECT = IMAGE.split("@")[1]
AUTOSCALERS = f"/apis/autoscaling/v2/namespaces/{NS}/horizontalpodautoscalers"


class Capacity:
    def __init__(self, api, plan):
        lab = Lab(api, json.loads(plan.read_bytes()))
        self.lab = lab
        authorize(api, [*lab.inputs.values(), *lab.outputs.values(), lab.rollout])
        lab.fixtures()
        for actor, path in (("handler", DEPLOY), ("sync", lab.outputs["capacity"].path)):
            api.request(path, "PATCH", {}, user=actor, expect=(403,), content_type="application/merge-patch+json")

    def propose(self, deployment):
        self.before = deployment
        spec = deployment["spec"]
        container, = spec["template"]["spec"]["containers"]
        require(container["image"] == IMAGE and spec["replicas"] == 2, "unreviewed target")
        self.issued = self.lab.now = int(time.time())
        data = {"subjectDigest": SUBJECT, "current": str(spec["replicas"]), "scheduledRps": "285",
                "loadRps": "150", "peakStart": str(self.issued + 180), "peakEnd": str(self.issued + 900),
                "lastChange": str(self.issued - 1200)}
        delegated = self.lab.issue("capacity", mode="hpa", **data)
        self.lab.validate(delegated, subject=SUBJECT)
        require(delegated.result["decision"] == "hold" and delegated.result["reason"] == "delegated"
                and delegated.result["replicas"] == "none", "delegated request escaped")
        self.record = self.lab.issue("capacity", mode="fixed", **data)
        self.guard()
        decision = self.record.result
        require(decision["decision"] == "propose" and decision["reason"] == "scheduled-demand"
                and decision["replicas"] == "3", "wrong capacity proposal")
        return int(decision["replicas"])

    def guard(self):
        lab = self.lab
        live = lab.api.request(DEPLOY)
        check(identity(live) == identity(self.before) and live == self.before, "stale capacity subject")
        autoscalers = lab.api.request(AUTOSCALERS)
        check(not autoscalers["metadata"].get("continue") and not any(
            item["spec"]["scaleTargetRef"]["name"] == NS for item in autoscalers["items"]),
            "external scaling owner")
        lab.validate(self.record, subject=SUBJECT)
        now = int(time.time())
        check(lab.now <= now < int(self.record.result["expiresAt"]), "capacity evidence expired")
        lab.now = now

    def evidence(self, values, parent, commit):
        refused(self.guard, "stale capacity subject")
        require(values == guestbook_values(int(self.record.result["replicas"])), "wrong approved values")
        return {"fixtures": len(CASES), "invocations": self.lab.calls, "decision": {
            "subject": SUBJECT, "scenario": "capacity", "reason": self.record.result["reason"],
            "replicas": int(self.record.result["replicas"]), "namespace": NS, "hpa": "held", "stale": "held",
            "values": digest(values), "parent": parent, "commit": commit, "remote": False}}
