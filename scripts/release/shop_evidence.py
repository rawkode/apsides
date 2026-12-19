"""Check the five shop observations before accepting the native report hash."""
import hashlib
import re

INITIAL = "twelve-decisions-and-two-serving-pods"
EQUIVALENT = "equivalent-edit-keeps-both-pods"
CHANGED = "effective-edit-replaces-both-pods-once"
RESTARTED = "restart-preserves-checkpoints-and-replicas"
RESUMED = "replacement-processes-fresh-input-without-rollout"
CHECKS = {INITIAL, EQUIVALENT, CHANGED, RESTARTED, RESUMED}
HANDLERS = {"blue-green", "canary", "capacity", "config", "failover", "incident",
            "migration", "preview", "promotion", "slo", "supply-chain", "workflow"}


def require(ok):
    if not ok:
        raise ValueError("inconsistent reactive-shop evidence")


def fields(value, names):
    require(isinstance(value, dict) and value.keys() == names)


def identity(value):
    require(isinstance(value, str) and 0 < len(value) <= 1024 and not any(c.isspace() for c in value))
    return value


def snapshot(value, checkout):
    fields(value, {"inputs", "outputs", "deploymentUid", "generation", "revision",
                   "sets", "currentSet", "pods"})
    uids = [identity(value["deploymentUid"])]
    for key, suffix in [("inputs", "-input"), ("outputs", "-result")]:
        fields(value[key], {name + suffix for name in HANDLERS})
        for version in value[key].values():
            fields(version, {"uid", "resourceVersion"})
            uids.append(identity(version["uid"]))
            identity(version["resourceVersion"])
    require(type(value["generation"]) is int and value["generation"] > 0)
    require(re.fullmatch(r"sha256:[0-9a-f]{64}", identity(value["revision"])))
    sets = value["sets"]
    require(isinstance(sets, dict) and sets.get(identity(value["currentSet"])) == value["revision"])
    uids.extend(identity(uid) for uid in sets)
    pods = value["pods"]
    require(isinstance(pods, dict) and len(pods) == 2)
    for uid, pod in pods.items():
        uids.append(identity(uid))
        fields(pod, {"name", "container", "imageId", "digest"})
        identity(pod["imageId"])
        body = f"{uid}\n1\n{checkout}\nfalse\n".encode()
        require(pod["digest"] == "sha256:" + hashlib.sha256(body).hexdigest())
    for key in ("name", "container"):
        require(len({identity(pod[key]) for pod in pods.values()}) == 2)
    require(len(set(uids)) == len(uids))


def edit(before, after, rollout=False):
    for key, target in [("inputs", "config-input"), ("outputs", "config-result")]:
        old = before[key]
        new = after[key]
        require(old[target]["uid"] == new[target]["uid"] and old[target] != new[target])
        require(old | {target: new[target]} == new)
    require(before["deploymentUid"] == after["deploymentUid"])
    if not rollout:
        require(before | {"inputs": after["inputs"], "outputs": after["outputs"]} == after)
        return
    require(after["generation"] == before["generation"] + 1)
    require(before["revision"] != after["revision"] and after["currentSet"] not in before["sets"])
    require(before["sets"] | {after["currentSet"]: after["revision"]} == after["sets"])
    require(before["pods"].keys().isdisjoint(after["pods"]))
    require({p["container"] for p in before["pods"].values()}.isdisjoint(
        p["container"] for p in after["pods"].values()))


def verify(evidence):
    """Reject placeholders, unrelated snapshots and incomplete writer replacements.

    The producing job observes Kubernetes. This independent check can detect
    inconsistencies in its redacted report, not authenticate cluster events.
    """
    first, equal, changed = (evidence[name] for name in (INITIAL, EQUIVALENT, CHANGED))
    restart, resumed = evidence[RESTARTED], evidence[RESUMED]
    for observation in (restart, resumed):
        fields(observation, {"writer", "shop"})
    writer = restart["writer"]
    fields(writer, {"deploymentUid", "replicaSetUid", "previous", "current"})
    for process in ("previous", "current"):
        fields(writer[process], {"uid", "container"})
    require(writer == resumed["writer"])
    for value in (first, equal):
        snapshot(value, "true")
    for value in (changed, restart["shop"], resumed["shop"]):
        snapshot(value, "false")
    require(len(first["sets"]) == 1 and restart["shop"] == changed)
    edit(first, equal)
    edit(equal, changed, rollout=True)
    edit(changed, resumed["shop"])

    # Versions are opaque. A later response cannot reuse any earlier version
    # of the same changed object, even one from before the rollout.
    states = (first, equal, changed, resumed["shop"])
    for key, target in [("inputs", "config-input"), ("outputs", "config-result")]:
        require(len({s[key][target]["resourceVersion"] for s in states}) == len(states))

    # Each logical identity appears once below. The transition checks above
    # establish which occurrences must repeat between samples. The final
    # snapshot retains both ReplicaSets and all original ConfigMap UIDs.
    uids = [first["deploymentUid"], *changed["sets"], *first["pods"], *changed["pods"],
            identity(writer["deploymentUid"]), identity(writer["replicaSetUid"])]
    uids.extend(item["uid"] for key in ("inputs", "outputs") for item in first[key].values())
    containers = [p["container"] for s in (first, changed) for p in s["pods"].values()]
    for process in ("previous", "current"):
        uids.append(identity(writer[process]["uid"]))
        containers.append(identity(writer[process]["container"]))
    require(len(set(uids)) == len(uids) and len(set(containers)) == len(containers))
