"""A reviewed external writer. No native autoscaling support is implied."""
from copy import deepcopy
from dataclasses import dataclass

from fixture import (APP, DEPLOY, FLOOR, HPAS, LABELS, LIMIT, NEW, OLD, ROUTE, SCALE, TARGET,
                     apply, deployment, meta)

FIXED = ("delivery", "Apply", "")
TRANSFER = ("autoscaler", "Apply", "scale")
ACTIVE = ("autoscaler", "Update", "scale")


class Hold(Exception):
    """No authority to advance, roll back or repair."""


def require(condition, reason):
    if not condition:
        raise Hold(reason)


def revision(obj):
    data = obj["metadata"]
    require(not data.get("deletionTimestamp"), "terminating object")
    return data["uid"], data["resourceVersion"], data.get("generation")


def owners(obj):
    result = []
    lifecycle = False
    for field in obj["metadata"]["managedFields"]:
        spec = field["fieldsV1"].get("f:spec", {})
        owner = (field["manager"], field["operation"], field.get("subresource", ""))
        if spec.keys() - {"f:replicas", "."}:
            require(owner == FIXED, "conflicting lifecycle owner")
            lifecycle = {"f:selector", "f:template"} <= spec.keys()
        if "f:replicas" in spec:
            result.append(owner)
    require(lifecycle, "missing lifecycle owner")
    return tuple(sorted(result))


def availability(obj):
    count, status = obj["spec"]["replicas"], obj.get("status", {})
    require(FLOOR <= count <= LIMIT, "capacity gap")
    require(status.get("observedGeneration") == revision(obj)[2] and
            all(status.get(k) == count for k in ("replicas", "updatedReplicas", "availableReplicas",
                                                 "readyReplicas")), "unverified readiness")
    return status["availableReplicas"]


@dataclass(frozen=True)
class Step:
    before: tuple
    after: tuple
    current: str
    desired: str
    following: str


SHARED = tuple(sorted((FIXED, TRANSFER)))
STEPS = {
    "share": Step((FIXED,), SHARED, OLD, OLD, "omit"),
    "omit": Step(SHARED, (TRANSFER,), OLD, OLD, "sync"),
    "sync": Step((ACTIVE,), (ACTIVE,), OLD, NEW, "rollback"),
    "rollback": Step((ACTIVE,), (ACTIVE,), NEW, OLD, "sync"),
}


@dataclass(frozen=True)
class Grant:
    action: str
    deployment: tuple
    policy: tuple
    route: tuple
    count: int
    until: int


def payload(grant):
    metadata = {"name": APP, "uid": grant.deployment[0], "resourceVersion": grant.deployment[1]}
    if grant.action == "share":
        return {"apiVersion": "autoscaling/v1", "kind": "Scale", "metadata": metadata,
                "spec": {"replicas": grant.count}}
    # Construct a fresh spec. Never reuse a Deployment read-back that contains replicas.
    obj = deployment(STEPS[grant.action].desired)
    obj["metadata"].update(metadata)
    return obj


class Review:
    """Test-only authority, with one active approval and an advancing fixture clock."""

    def __init__(self, api, enrolled, route, policy):
        self.api, self.uid, self.route, self.policy = api, revision(enrolled)[0], route, policy
        self.now, self.grant, self.retired = 0, None, set()
        self.acknowledged = None
        self.next_action = "share"
        self.enrolled = deepcopy(enrolled["spec"])

    def expected_spec(self, image, count):
        spec = deepcopy(self.enrolled)
        spec["replicas"] = count
        spec["template"]["spec"]["containers"][0]["image"] = image
        return spec

    def observe(self):
        route = self.api.request(ROUTE, user="review")
        require(route == self.route and route["spec"]["selector"] == LABELS, "route changed")
        policies = self.api.request(HPAS, user="review")
        targets = [o for o in policies["items"] if o["spec"]["scaleTargetRef"]["name"] == APP]
        require(not policies["metadata"].get("continue") and len(targets) == 1, "ambiguous scaling policy")
        policy = targets[0]
        require(revision(policy)[0] == revision(self.policy)[0] and policy["spec"] == self.policy["spec"]
                and policy["spec"]["scaleTargetRef"] == TARGET, "scaling policy changed")
        obj = self.api.request(DEPLOY, user="review")
        view = self.api.request(SCALE, user="review")
        require(revision(obj)[0] == self.uid and meta(obj) == meta(view)
                and obj["spec"]["replicas"] == view["spec"]["replicas"], "ambiguous target")
        return obj, policy

    def snapshot(self, action, until):
        require(action == self.next_action and action in STEPS, "unreviewed transition")
        step = STEPS[action]
        obj, policy = self.observe()
        require("fixed" in self.retired and (action == "share" or "transfer" in self.retired),
                "unconfirmed drain")
        count = availability(obj)
        require(owners(obj) == step.before, "wrong replica owner")
        require(obj["spec"] == self.expected_spec(step.current, count), "wrong release")
        if step.before == (ACTIVE,):
            status = policy.get("status", {})
            positive = {c["type"] for c in status.get("conditions", []) if c["status"] == "True"}
            require(self.acknowledged == revision(policy)
                    and status.get("observedGeneration") == revision(policy)[2]
                    and status.get("desiredReplicas") == status.get("currentReplicas") == count
                    and {"AbleToScale", "ScalingActive"} <= positive, "unverified scaler")
        else:
            require(count == self.enrolled["replicas"], "fixed count changed")
        return Grant(action, revision(obj), revision(policy), revision(self.route), count, until)

    def approve(self, action):
        require(self.grant is None, "outstanding grant")
        self.grant = self.snapshot(action, self.now + 60)
        return self.grant

    def guard(self, grant):
        require(grant is self.grant and grant is not None, "unrecognized grant")
        require(grant == self.snapshot(grant.action, grant.until), "stale grant")
        require(self.grant is grant, "revoked grant")
        require(self.now < grant.until, "expired grant")

    def execute(self, grant, *, interrupt=None):
        try:
            return self._apply(grant, interrupt)
        finally:
            if self.grant is grant:
                self.grant = None

    def _apply(self, grant, interrupt):
        self.guard(grant)
        step, doc = STEPS[grant.action], payload(grant)
        if grant.action == "share":
            path, manager, user = SCALE, "autoscaler", "transfer"
        else:
            path, manager, user = DEPLOY, "delivery", "release"
            require("replicas" not in doc["spec"], "delegated field supplied")
        dry = apply(self.api, path, manager, doc, user=user, preview=True)
        expected = self.expected_spec(step.desired, grant.count)
        require(dry["spec"] == ({"replicas": grant.count} if path == SCALE else expected), "unsafe preview")
        if interrupt:
            interrupt()
        self.guard(grant)
        # A lost reply or inconclusive read-back leaves the sequence paused.
        self.grant = self.next_action = None
        reply = apply(self.api, path, manager, doc, user=user)
        obj, policy = self.observe()
        require(revision(policy) == grant.policy and meta(obj) == meta(reply)
                and revision(obj) != grant.deployment and owners(obj) == step.after
                and obj["spec"] == expected
                and reply["spec"] == dry["spec"], "ambiguous write")
        self.next_action = step.following
        return obj
