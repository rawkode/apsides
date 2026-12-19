"""Exercise B5 and D4 on an isolated API server. Emit one report only on success."""
from dataclasses import replace
import json
from pathlib import Path
import sys

from contract import ACTIVE, TRANSFER, Hold, Review, availability, owners, payload, require, revision
from fixture import (ACTORS, DEPLOY, FLOOR, HPA, HPAS, LIMIT, OLD, ROUTE, SCALE,
                     active, apply, deployment, enable, meta, ready, retire, scale, scaler, seed, setup)

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "lab"))
from control_plane import control_plane


def held(reason, action):
    try:
        action()
    except Hold as error:
        if str(error) == reason:
            return
        raise
    raise AssertionError("unexpected success for " + reason)


def reversed_order(api):
    # Negative control on a separate, unserved Deployment.
    path = DEPLOY.rsplit("/", 1)[0] + "/unsafe"
    seed(api, "unsafe")
    before = ready(api, path, user="lab-admin")
    desired = deployment(OLD, "unsafe")
    desired["metadata"] = meta(before)
    after = apply(api, path, "delivery", desired, user="lab-admin")
    require(after["spec"]["replicas"] == 1 and not owners(after), "gap not reproduced")
    observed = ready(api, path, user="lab-admin")
    held("capacity gap", lambda: availability(observed))
    return {"replicas": [before["spec"]["replicas"], after["spec"]["replicas"]],
            "simulatedAvailable": [availability(before), observed["status"]["availableReplicas"]]}


def scale_to(review, count, *, initial=False):
    # Simulated HPA algorithm, real conditional write to the scale subresource.
    api = review.api
    before, _ = review.observe()
    availability(before)
    require(owners(before) == ((TRANSFER,) if initial else (ACTIVE,)) and FLOOR <= count <= LIMIT,
            "inactive scaler")
    response = api.request(SCALE + "?fieldManager=autoscaler&fieldValidation=Strict", "PUT",
                           scale(before, count), user="hpa", expect=(200,))
    obj, _ = review.observe()
    require(meta(obj) == meta(response) and owners(obj) == (ACTIVE,)
            and obj["spec"] == {**before["spec"], "replicas": count}, "scale altered delivery state")
    ready(api)
    if initial:
        held("unverified scaler", lambda: review.approve("sync"))
    review.acknowledged = revision(active(api, count))


def check_rbac(api):
    for user, path in (("hpa", DEPLOY), ("hpa", ROUTE), ("release", SCALE), ("release", ROUTE),
                       ("release", HPA), ("review", DEPLOY), ("fixed", DEPLOY), ("transfer", SCALE)):
        api.request(path, "PATCH", {}, user=user, content_type="application/merge-patch+json", expect=(403,))


def experiment(api):
    require(api.request("/version")["gitVersion"] == "v1.34.3", "wrong Kubernetes version")
    review = Review(api, *setup(api))
    unsafe = reversed_order(api)
    counts, available, managers = [], [], []

    def record():
        obj, _ = review.observe()
        available.append(availability(obj))
        counts.append(obj["spec"]["replicas"])
        managers.append([manager for manager, _, _ in owners(obj)])
        return obj

    start = record()
    held("unconfirmed drain", lambda: review.approve("share"))
    retire(api, "fixed", DEPLOY)
    review.retired.add("fixed")
    enable(api, "transfer")
    grant = review.approve("share")
    held("outstanding grant", lambda: review.approve("share"))
    held("unrecognized grant", lambda: review.execute(replace(grant, count=1)))
    held("expired grant", lambda: review.execute(grant, interrupt=lambda: setattr(review, "now", grant.until)))
    require(revision(review.observe()[0]) == revision(start), "unapproved transfer")
    share = review.approve("share")
    review.execute(share)
    held("unrecognized grant", lambda: review.execute(share))
    record()

    held("unconfirmed drain", lambda: review.approve("omit"))
    retire(api, "transfer", SCALE)
    review.retired.add("transfer")
    enable(api, "release")
    review.execute(review.approve("omit"))
    record()
    enable(api, "hpa")
    check_rbac(api)
    scale_to(review, 5, initial=True)
    record()

    # The scaler moves the count after preview. Discard the approval, then probe
    # the API's own concurrency guard with that exact stale conditional request.
    grant = review.approve("sync")
    held("stale grant", lambda: review.execute(grant, interrupt=lambda: scale_to(review, 6)))
    before = record()
    apply(api, DEPLOY, "delivery", payload(grant), user="release", expect=(409,))
    conflict = deployment(OLD)
    conflict["metadata"] = meta(before)
    conflict["spec"]["replicas"] = FLOOR
    refused = apply(api, DEPLOY, "delivery", conflict, user="release", expect=(409,))
    require("replicas" in refused["message"] and "autoscaler" in refused["message"]
            and revision(review.observe()[0]) == revision(before), "replica contention was not isolated")

    # Real omission during a reviewed app change, including rollback.
    changed = review.execute(review.approve("sync"))
    held("unverified readiness", lambda: review.approve("rollback"))
    ready(api)
    stable = record()
    rollback = review.approve("rollback")
    held("ambiguous scaling policy", lambda: review.execute(rollback, interrupt=lambda: scaler(api, "peer")))
    require(api.request(DEPLOY, user="review") == stable, "ambiguous rollback persisted")
    peer = api.request(HPAS + "/peer")
    api.request(HPAS + "/peer", "DELETE", {"kind": "DeleteOptions", "apiVersion": "v1",
                "preconditions": {k: meta(peer)[k] for k in ("uid", "resourceVersion")}})
    held("unrecognized grant", lambda: review.execute(rollback))
    recovered = review.execute(review.approve("rollback"))
    require(revision(recovered)[2] == revision(changed)[2] + 1, "rollback did not advance generation")
    ready(api)
    last = record()
    require(counts == available == [4, 4, 4, 5, 6, 6, 6], "unsafe replica sequence")

    # Inject a competing same-value lifecycle manager only after the safe sequence.
    claim = deployment(OLD)
    claim["metadata"] = meta(last)
    apply(api, DEPLOY, "peer", claim, user="lab-admin")
    held("conflicting lifecycle owner", lambda: review.approve("sync"))
    return {"passed": True, "kubernetes": "v1.34.3", "replicas": counts,
            "simulatedAvailable": available, "replicaManagers": managers, "unsafeOmission": unsafe,
            "staleWrite": 409, "fieldConflict": 409, "service": "unchanged",
            "rollback": {"unready": "held", "secondHpa": "held", "generation": revision(recovered)[2]}}


if __name__ == "__main__":
    with control_plane(ACTORS) as server:
        result = experiment(server)
    print(json.dumps(result, separators=(",", ":")))
