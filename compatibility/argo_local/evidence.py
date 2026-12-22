"""Reconcile the reviewed chart, reject missing inputs, and exercise self-healing."""
from datetime import datetime
import re
import time

from contracts import argo_synced
from argo_local.fixture import APP, APPLICATIONS, DEPLOY, MARKER, NS, SERVICE
from lab import Hold, require, select
from pins import KUBE
from live import prepare
from readback import admitted_spec, matches_spec

PATH = APPLICATIONS + "/" + APP


def tracked(obj):
    md = obj["metadata"]
    group = obj["apiVersion"].partition("/")[0] if "/" in obj["apiVersion"] else ""
    expected = f"{APP}:{group}/{obj['kind']}:{NS}/{md['name']}"
    return (md.get("namespace") == NS and not md.get("deletionTimestamp")
            and md.get("annotations", {}).get("argocd.argoproj.io/tracking-id") == expected
            and any(m["manager"] == "argocd-controller" and not m.get("subresource")
                    for m in md.get("managedFields", [])))


def timestamp(raw):
    if not isinstance(raw, str) or not re.fullmatch(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ", raw):
        raise ValueError("invalid operation timestamp")
    return int(datetime.fromisoformat(raw).timestamp())


def current_operation(operation, previous, earliest):
    try:
        start, end = (timestamp(operation.get(k)) for k in ("startedAt", "finishedAt"))
        return ((previous is None or start > timestamp(previous))
                and earliest <= start <= end <= int(time.time()))
    except ValueError:
        return False


def verified(app, spec, marker, previous, earliest=0):
    sha = spec["source"]["targetRevision"]
    if app["spec"] != spec or not argo_synced(app, sha) or app.get("operation"):
        return False
    status = app["status"]
    operation = status["operationState"]
    compared = status["sync"].get("comparedTo", {})
    required = {("apps", "Deployment", NS), ("", "Service", NS)}
    if marker:
        required.add(("", "ConfigMap", "retired-marker"))
    resources = status.get("resources", [])
    return (status.get("sourceType") == "Helm" and not status.get("conditions")
            and compared.get("source") == spec["source"] and compared.get("destination") == spec["destination"]
            and operation.get("operation", {}).get("initiatedBy", {}).get("automated") is True
            and current_operation(operation, previous, earliest)
            and len(resources) == len(required) and all(
                r["namespace"] == NS and r.get("status") == "Synced" for r in resources)
            and {(r.get("group", ""), r["kind"], r["name"]) for r in resources} == required)


def monitor(api, obj):
    count = obj["spec"]["replicas"]
    obj["status"] = {"observedGeneration": obj["metadata"]["generation"], "replicas": count,
                     "availableReplicas": count, "updatedReplicas": count, "readyReplicas": count}
    api.request(DEPLOY + "/status", "PUT", obj, user="guestbook-health", expect=(200, 409))


def conditional(obj, changes):
    return {"metadata": {k: obj["metadata"][k] for k in ("uid", "resourceVersion")}, "spec": changes}


class Drill:
    def __init__(self, api, renderer, url, check):
        self.api, self.check = api, check
        self.app = renderer.argo_application()
        self.spec = self.app["spec"]
        self.spec["source"]["repoURL"] = url
        self.spec["source"]["helm"]["valueFiles"] = ["fixture-values.json"]
        self.spec["destination"]["server"] = api.endpoint
        # Namespace is pre-created. The API-only lab has no foreground garbage collector.
        self.spec["syncPolicy"]["syncOptions"] = ["PrunePropagationPolicy=background"]
        self.uid = None
        self.workload = None
        self.previous = None

    def read(self):
        obj = self.api.request(PATH)
        require(obj["metadata"]["uid"] == self.uid and not obj["metadata"].get("deletionTimestamp"),
                "Application identity changed")
        return obj

    def target(self, sha, *, guard=None):
        source = self.spec["source"]
        if not self.uid:
            source["targetRevision"] = sha
            if guard:
                guard()
            obj = self.api.request(APPLICATIONS, "POST", self.app)
            self.uid = obj["metadata"]["uid"]
            return
        for _ in range(10):
            current = self.read()
            require(current["spec"] == self.spec, "spec changed")
            patch = conditional(current, {"source": {"targetRevision": sha}})
            # Every read and retry can outlive the proposal. Recheck after
            # the conditional patch has been built and before dispatch.
            if guard:
                guard()
            result = self.api.request(PATH, "PATCH", patch, content_type="application/merge-patch+json",
                                      expect=(200, 409))
            if result.get("code") != 409:
                source["targetRevision"] = sha
                require(result["spec"] == self.spec, "wrong update")
                return
        raise Hold("Application busy")

    def wait(self, test, reason):
        deadline = time.monotonic() + 75
        while time.monotonic() < deadline:
            self.check()
            result = test(self.read())
            if result:
                self.check()
                if time.monotonic() < deadline:
                    return result
                break
            time.sleep(.3)
        raise Hold(reason)

    def converge(self, docs, marker, earliest):
        desired = admitted_spec(self.api, DEPLOY, select(docs, "Deployment"), NS)
        route = admitted_spec(self.api, SERVICE, select(docs, "Service"), NS)

        def observe(current):
            obj = self.api.request(DEPLOY, expect=(200, 404))
            if obj.get("kind") != "Deployment" or not matches_spec(obj, desired) or not tracked(obj):
                return False
            md, status = obj["metadata"], obj.get("status", {})
            if status.get("observedGeneration") != md["generation"]:
                monitor(self.api, obj)
                return False
            if not verified(current, self.spec, marker, self.previous, earliest):
                return False
            count = desired["replicas"]
            require(all(status.get(k) == count for k in ("replicas", "updatedReplicas", "availableReplicas",
                                                         "readyReplicas")), "unverified simulated status")
            service = self.api.request(SERVICE)
            require(tracked(service) and matches_spec(service, route), "Service mismatch")
            ids = md["uid"], service["metadata"]["uid"]
            require(not self.workload or self.workload == ids, "workload replacement")
            expected = (200,) if marker else (404,)
            retired = self.api.request(MARKER, expect=expected)
            if marker:
                require(tracked(retired), "untracked marker")
            if (self.api.request(DEPLOY) != obj or self.api.request(SERVICE) != service
                    or self.api.request(MARKER, expect=expected) != retired or self.read() != current):
                return False
            self.workload = ids
            self.previous = current["status"]["operationState"]["startedAt"]
            return obj

        return self.wait(observe, "no current automated reconciliation")

    def missing_value(self, sha):
        before = [self.api.request(path) for path in (DEPLOY, SERVICE, MARKER)]
        self.target(sha)

        def blocked(current):
            status = current.get("status", {})
            sync = status.get("sync", {})
            return (sync.get("status") == "Unknown"
                    and sync.get("comparedTo", {}).get("source") == self.spec["source"]
                    and any(c["type"] == "ComparisonError" and "fixture-values.json" in c["message"]
                            for c in status.get("conditions", [])))

        self.wait(blocked, "missing values did not block")
        require(before == [self.api.request(path) for path in (DEPLOY, SERVICE, MARKER)],
                "failed source changed live state")


def exercise(api, renderer, url, commit, check, advisor=None):
    version = api.request("/version")["gitVersion"]
    require(version == "v" + KUBE, "wrong API version")
    drill = Drill(api, renderer, url, check)
    files, _, initial = prepare(renderer, "argo", "stg-eu", 2, True)
    first = commit(files)
    initial_time = int(time.time())
    drill.target(first)
    before = drill.converge(initial, marker=True, earliest=initial_time)
    del files["helm-guestbook/fixture-values.json"]
    failed = commit(files, parent=first)
    drill.missing_value(failed)

    replicas = advisor.propose(before) if advisor else 3
    files, values, updated = prepare(renderer, "argo", "stg-eu", replicas, False)
    guard = advisor.guard if advisor else None
    second = commit(files, parent=failed, guard=guard)
    change_time = int(time.time())
    drill.target(second, guard=guard)
    changed = drill.converge(updated, marker=False, earliest=change_time)
    # Argo records operation start times at second precision. Demand a new operation.
    time.sleep(1.1)
    drift_time = int(time.time())
    injected = api.request(DEPLOY, "PATCH", conditional(changed, {"replicas": 1}), user="drift",
                           content_type="application/merge-patch+json")
    require(injected["metadata"]["uid"] == changed["metadata"]["uid"] and injected["spec"]["replicas"] == 1,
            "drift not injected")
    healed = drill.converge(updated, marker=False, earliest=drift_time)
    sequence = (before, changed, injected, healed)
    generations = [obj["metadata"]["generation"] for obj in sequence]
    require(generations == [1, 2, 3, 4], "unexpected Deployment writes")
    check()
    report = {"passed": True, "argo": "v3.3.8", "kubernetes": version,
            "commits": [first, failed, second], "missingValues": "ComparisonError", "markerPruned": True,
            "generations": generations, "replicas": [obj["spec"]["replicas"] for obj in sequence],
            "stableUIDs": True, "selfHealed": True, "readiness": "simulated"}
    if advisor:
        report.update(advisor.evidence(values, failed, second))
    return report
