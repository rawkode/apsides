"""B7/B8. Observe the application, pin the source and retire the original Pod only."""
from dataclasses import dataclass
from hashlib import sha256
import json
from uuid import UUID

from cluster import until
from lab import canonical, require
from pins import pinned


NAMESPACE = "compat"
BASE = f"/api/v1/namespaces/{NAMESPACE}/"
IMAGE = pinned("docker.io/library/bash:5.2.37")
BEFORE = "config-revision-A"
AFTER = "config-revision-B"
# Keep the probe in the application process. Exec would start a separate
# process with its own environment. Report only the Pod UID and digests.
READER = """set -eu
test "$(id -u)" = 65532
sequence=0
while true; do
  sequence=$((sequence + 1))
  envsum=$(printf '%s' "$VERSION" | sha256sum | cut -d' ' -f1)
  filesum=$(sha256sum /settings/version | cut -d' ' -f1)
  subsum=$(sha256sum /tmp/snapshot | cut -d' ' -f1)
  echo "CONFIG $POD_UID $sequence $envsum $filesum $subsum"
  sleep 2
done
"""


@dataclass(frozen=True)
class Reading:
    version: str
    container: str
    sequence: int
    pattern: str


def identity(obj):
    require(isinstance(obj, dict), "missing configuration fixture")
    meta = obj.get("metadata", {})
    uid, version = meta.get("uid"), meta.get("resourceVersion")
    try:
        key = UUID(uid) if isinstance(uid, str) else None
    except ValueError:
        key = None
    require(key and str(key) == uid and key.int and isinstance(version, str) and version
            and not meta.get("deletionTimestamp"), "missing or terminating configuration fixture")
    return uid


def mutate(c, verb, path, payload):
    raw = c.k(verb, "--raw", BASE + path, "-f", "-", data=canonical(payload).encode())
    return json.loads(raw)


def config(c, name, immutable=False):
    return mutate(c, "create", "configmaps", {
        "apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": name, "namespace": NAMESPACE},
        "data": {"version": BEFORE}, "immutable": immutable,
    })


def reader_spec(name):
    cm = "rollback" if name == "stable" else "settings"
    failing = name == "candidate"
    container = {
        "name": "reader", "image": IMAGE, "command": ["/bin/sh", "-c", "exit 7" if failing else READER],
        "securityContext": {"allowPrivilegeEscalation": False, "capabilities": {"drop": ["ALL"]},
                            "readOnlyRootFilesystem": True},
        "env": [{"name": "POD_UID", "valueFrom": {"fieldRef": {"apiVersion": "v1", "fieldPath": "metadata.uid"}}},
                {"name": "VERSION", "valueFrom": {"configMapKeyRef": {"name": cm, "key": "version"}}}],
        "volumeMounts": [{"name": "settings", "mountPath": "/settings", "readOnly": True},
                         {"name": "settings", "mountPath": "/tmp/snapshot", "subPath": "version",
                          "readOnly": True}],
    }
    return {
        "restartPolicy": "Never", "automountServiceAccountToken": False,
        "enableServiceLinks": False, "terminationGracePeriodSeconds": 1,
        "securityContext": {"runAsUser": 65532, "runAsGroup": 65532, "runAsNonRoot": True,
                            "seccompProfile": {"type": "RuntimeDefault"}},
        "containers": [container],
        "volumes": [{"name": "settings", "configMap": {"name": cm, "defaultMode": 0o644}}],
    }


def verify_reader(pod, name):
    expected = reader_spec(name)
    spec = pod["spec"]
    containers = spec["containers"]
    require(pod["metadata"]["name"] == name and pod["metadata"]["namespace"] == NAMESPACE
            and len(containers) == 1 and not spec.get("initContainers") and not spec.get("ephemeralContainers")
            and all(canonical(spec.get(k)) == canonical(v) for k, v in expected.items() if k != "containers"),
            "configuration Pod or volume changed")
    # Kubelet can update status and the API defaults fields such as the pull
    # policy. Bind all reader inputs, including the UID field and subPath.
    actual = containers[0]
    require(all(canonical(actual.get(k)) == canonical(v) for k, v in expected["containers"][0].items())
            and not any(actual.get(k) for k in ("args", "envFrom", "lifecycle")),
            "reader image, command or configuration references changed")


def reader(c, name):
    pod = mutate(c, "create", "pods", {
        "apiVersion": "v1", "kind": "Pod", "metadata": {"name": name, "namespace": NAMESPACE},
        "spec": reader_spec(name),
    })
    verify_reader(pod, name)
    return identity(pod)


def status(c, name, uid, *, failure=False):
    obj = c.get(NAMESPACE, "pod/" + name)
    require(obj and identity(obj) == uid, "replaced configuration Pod")
    verify_reader(obj, name)
    state = obj.get("status", {})
    statuses = state.get("containerStatuses", [])
    if not statuses:
        return None
    require(len(statuses) == 1 and statuses[0]["name"] == "reader"
            and type(statuses[0]["restartCount"]) is int and statuses[0]["restartCount"] == 0,
            "unexpected reader or restart")
    current = statuses[0]
    if failure:
        if state.get("phase") != "Failed":
            return None
        terminated = current["state"]["terminated"]
        require(type(terminated["exitCode"]) is int and terminated["exitCode"] == 7
                and terminated.get("reason") == "Error",
                "candidate failed for an unexpected reason")
    else:
        require(state.get("phase") not in ("Failed", "Succeeded"), "reader stopped")
        if not (state.get("phase") == "Running" and current["ready"] is True
                and any(x["type"] == "Ready" and x["status"] == "True" for x in state.get("conditions", []))):
            return None
    require(isinstance(current["containerID"], str) and current["containerID"], "missing container identity")
    return obj["metadata"]["resourceVersion"], current["containerID"]


def observe(c, name, uid, expected, prior=None):
    revisions = {sha256(value.encode()).hexdigest(): label for value, label in ((BEFORE, "A"), (AFTER, "B"))}

    def sample():
        nonlocal prior
        before = status(c, name, uid)
        if not before:
            return None
        line = c.k("-n", NAMESPACE, "logs", name, "-c", "reader", "--tail=1", "--limit-bytes=512")
        after = status(c, name, uid)
        if not after or before != after:
            return None
        if not line:
            return None
        parts = line.decode("ascii", errors="replace").split()
        require(len(parts) == 6 and parts[:2] == ["CONFIG", uid]
                and parts[2].isdigit() and int(parts[2]) > 0 and all(d in revisions for d in parts[3:]),
                "unexpected reader observation")
        reading = Reading(after[0], after[1], int(parts[2]), "".join(revisions[d] for d in parts[3:]))
        if prior:
            require(prior.container == reading.container and reading.sequence >= prior.sequence,
                    "reader container changed or sequence regressed")
            if prior.sequence == reading.sequence:
                require(prior.pattern == reading.pattern, "conflicting reports for one reader sample")
                return None
        if reading.pattern != expected:
            # Only the pre-edit state may persist while waiting for volume refresh.
            require(expected == "ABA" and reading.pattern == "AAA", "unexpected configuration state")
            prior = reading
            return None
        return reading

    return until(sample, "reader did not load the expected configuration")


def check_source(c, name, original, expected):
    current = c.get(NAMESPACE, "configmap/" + name)
    require(identity(current) == identity(original)
            and current["metadata"]["resourceVersion"] == original["metadata"]["resourceVersion"]
            and current["data"] == {"version": expected}
            and (name != "rollback" or current.get("immutable") is True),
            "configuration source changed or was replaced")


def retire(c, uid, version):
    mutate(c, "delete", "pods/stable", {
        "kind": "DeleteOptions", "apiVersion": "v1",
        "preconditions": {"uid": uid, "resourceVersion": version},
    })

    def absent():
        pod = c.get(NAMESPACE, "pod/stable")
        require(not pod or pod["metadata"]["uid"] == uid, "replacement during retirement")
        return not pod

    until(absent, "stable reader still present")


def config_delivery(c):
    settings = config(c, "settings")
    rollback = config(c, "rollback", immutable=True)
    check_source(c, "settings", settings, BEFORE)
    check_source(c, "rollback", rollback, BEFORE)
    initial = reader(c, "reader")
    stable = reader(c, "stable")
    first = observe(c, "reader", initial, "AAA")
    original = observe(c, "stable", stable, "AAA")

    updated = mutate(c, "replace", "configmaps/settings", {**settings, "data": {"version": AFTER}})
    require(identity(updated) == identity(settings)
            and updated["metadata"]["resourceVersion"] != settings["metadata"]["resourceVersion"],
            "source edit did not advance in place")
    live = observe(c, "reader", initial, "ABA", first)
    replacement = reader(c, "replacement")
    fresh = observe(c, "replacement", replacement, "BBB")
    check_source(c, "settings", updated, AFTER)

    candidate = reader(c, "candidate")
    until(lambda: status(c, "candidate", candidate, failure=True), "candidate did not fail as expected")
    # The latest line might predate the failure. Sample once after observing
    # exit 7, then require the same process to report another reading.
    baseline = observe(c, "stable", stable, "AAA", original)
    retained = observe(c, "stable", stable, "AAA", baseline)
    check_source(c, "rollback", rollback, BEFORE)
    retire(c, stable, retained.version)
    recovered = reader(c, "stable")
    require(len({initial, stable, replacement, candidate, recovered, identity(updated), identity(rollback)}) == 7,
            "configuration fixture identity reused")
    restored = observe(c, "stable", recovered, "AAA")
    check_source(c, "rollback", rollback, BEFORE)
    return {
        "B7": {"reader": initial, "replacement": replacement, "settings": identity(updated),
               "order": ["environment", "volume", "subPath"],
               "observed": [first.pattern, live.pattern, fresh.pattern],
               "samePodSamples": [first.sequence, live.sequence], "restarts": 0},
        "B8": {"original": stable, "recovered": recovered, "rollback": identity(rollback),
               "candidate": candidate, "exitCode": 7,
               "observed": [original.pattern, baseline.pattern, retained.pattern, restored.pattern],
               "samePodSamples": [original.sequence, baseline.sequence, retained.sequence]},
    }
