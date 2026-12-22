"""Disposable purpose-specific API owners. No credential or endpoint enters handler data."""
from copy import deepcopy
from dataclasses import dataclass
from datetime import datetime, timezone
import time

from objects import NS, RBAC, Object, check, identity, refused


def image(obj):
    return obj["spec"]["template"]["spec"]["containers"][0]["image"]


def revision(obj):
    return (*identity(obj), obj["metadata"]["generation"])


def ready(slot, value=True):
    deployment = slot.read()
    count = deployment["spec"]["replicas"]
    slot.attest({"observedGeneration": deployment["metadata"]["generation"] if value else 0,
                 "replicas": count, "updatedReplicas": count, "availableReplicas": count,
                 "readyReplicas": count})


def verify_ready(slot, digest):
    obj = slot.read()
    status = obj.get("status", {})
    count = obj["spec"]["replicas"]
    check(image(obj).endswith("@" + digest) and count > 0
          and status.get("observedGeneration") == obj["metadata"]["generation"]
          and all(status.get(key) == count for key in (
              "replicas", "readyReplicas", "availableReplicas", "updatedReplicas")),
          "stale deployment health")
    return revision(obj)


def weights(green):
    return [{"backendRefs": [
        {"name": "shop-blue", "port": 80, "weight": 100 - green},
        {"name": "shop-green", "port": 80, "weight": green}]}]


@dataclass(frozen=True)
class Acknowledgement:
    route: tuple
    at: int


@dataclass(frozen=True)
class Analysis:
    route: tuple
    acknowledgement: Acknowledgement | None
    backends: tuple
    sampled: int


class Owners:
    def __init__(self, lab, release, stable, *, images=None):
        self.lab, self.api, self.release, self.stable = lab, lab.api, release, stable
        self.workloads = {}
        for name in ("qa", "stg-eu", "stg-us", "pre-production", "production", "capacity", "blue", "green"):
            digest = stable if name in ("pre-production", "production", "blue") else release
            spec = deepcopy(lab.rollout.desired["spec"])
            container = spec["template"]["spec"]["containers"][0]
            container["image"] = (images or {}).get(name, "shop.example/store@" + digest)
            if images and name in images:
                check(container["image"].endswith("@" + digest), "unexpected traffic backend")
                spec["replicas"] = 1
            spec["template"]["metadata"]["labels"] = spec["selector"]["matchLabels"] = {"slot": name}
            owner = name if name in ("capacity", "pre-production", "production") else None
            self.workloads[name] = Object(self.api, owner, "Deployment", "shop-" + name, spec=spec)
        self.services = {
            name: Object(self.api, "routing" if name == "front" else None, "Service", "shop-" + name, spec={
                "selector": {"slot": "blue" if name == "front" else name},
                "ports": [{"port": 80, "targetPort": 8080}]})
            for name in ("blue", "green", "front")}
        self.parent = {"group": "gateway.networking.k8s.io", "kind": "Gateway", "name": "local"}

        def route(name, initial):
            return Object(self.api, "routing", "HTTPRoute", name, spec={
                "parentRefs": [self.parent], "hostnames": [name + ".example.com"], "rules": weights(initial)})

        self.route = route("shop", 5)
        self.branches = {step: route("risk-" + str(step), step) for step in (5, 25, 50)}
        self.acknowledgements = {}
        self.analyses = {}
        self.smoke_tests = {}
        self.freeze = Object(self.api, "incident", "ConfigMap", "release-freeze")

    def objects(self):
        return [*self.workloads.values(), *self.services.values(), self.route, *self.branches.values(), self.freeze]

    def initialize(self):
        for obj in self.workloads.values():
            ready(obj)
        for obj, user in ((self.route, "handler"), (self.freeze, "production"),
                          (self.workloads["stg-us"], "pre-production"),
                          (self.workloads["production"], "pre-production"),
                          (self.workloads["production"], "capacity"),
                          (self.services["blue"], "routing"), (self.services["front"], "monitor")):
            self.api.request(obj.path, "PATCH", {}, user=user,
                             content_type="application/merge-patch+json", expect=(403,))

    def outage(self, operation):
        # Remove only the independent reader after a successful dry run.
        url = f"/apis/{RBAC}/v1/namespaces/{NS}/rolebindings"
        binding = self.api.request(url + "/lab-review")
        test = self.services["front"].path

        def wait(expected):
            for _ in range(100):
                result = self.api.request(test, user="review", expect=(200, 403))
                if (result.get("code") == 403) == expected:
                    return
                time.sleep(.05)
            raise AssertionError("authorization cache did not converge")

        def interrupt():
            self.api.request(url + "/lab-review", "DELETE")
            wait(True)

        before = identity(self.services["front"].read())
        refused(lambda: operation(interrupt), "reader unavailable")
        self.api.request(url, "POST", {**binding, "metadata": {"name": "lab-review"}})
        wait(False)
        check(identity(self.services["front"].read()) == before, "outage wrote route")

    def backend_versions(self):
        return tuple((revision(self.workloads[key].read()), identity(self.services[key].read()))
                     for key in ("blue", "green"))

    def smoke_test(self, **inputs):
        state = identity(self.services["front"].read()), self.backend_versions()
        record = self.lab.issue("blue-green", **inputs)
        self.smoke_tests[record.pin] = state
        return record

    def selector(self, record, expected, target, fault=None):
        service = self.services["front"]
        desired = deepcopy(service.desired)
        desired["spec"]["selector"]["slot"] = target

        def guard():
            verify_ready(self.workloads["blue"], self.stable)
            if target == "green":
                verify_ready(self.workloads["green"], self.release)
            self.lab.validate(record)
            check(record.result["decision"] == {"green": "switch-green", "blue": "rollback-blue"}[target]
                  and record.data["active"] == expected
                  and service.read()["spec"]["selector"] == {"slot": expected}, "wrong route state")
            check(self.smoke_tests.get(record.pin) == (identity(service.live), self.backend_versions()),
                  "stale smoke test")

        service.commit(desired, guard, after_preview=fault)
        check(service.read()["spec"]["selector"] == {"slot": target}, "selector did not change")

    def blue_green(self):
        green = self.smoke_test()
        self.outage(lambda fault: self.selector(green, "blue", "green", fault))
        self.selector(green, "blue", "green")
        refused(lambda: self.selector(green, "blue", "green"), "wrong route state")
        back = self.smoke_test(active="green", smokePassed="false")
        ready(self.workloads["blue"], False)
        refused(lambda: self.selector(back, "green", "blue"), "stale deployment health")
        ready(self.workloads["blue"])
        refused(lambda: self.selector(back, "green", "blue"), "stale smoke test")
        back = self.smoke_test(active="green", smokePassed="false")
        self.selector(back, "green", "blue")
        return {"selector": self.services["front"].read()["spec"]["selector"],
                "writes": self.services["front"].writes, "outage": "held"}

    def acknowledge(self, route):
        observed = route.read()
        at = self.lab.now
        stamp = datetime.fromtimestamp(at, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
        conditions = [{"type": name, "status": "True", "reason": name,
                       "observedGeneration": observed["metadata"]["generation"],
                       "lastTransitionTime": stamp, "message": "API fixture"}
                      for name in ("Accepted", "ResolvedRefs")]
        route.attest({"parents": [{"parentRef": self.parent, "controllerName": "shop.example/lab",
                                   "conditions": conditions}]})
        self.acknowledgements[route.name] = Acknowledgement(revision(route.read()), at)

    def current_weight(self, route, current, *, acknowledged=True):
        observed = route.read()
        rule, = observed["spec"]["rules"]
        backends = rule["backendRefs"]
        check([(b["name"], b["port"], b["weight"]) for b in backends] ==
              [("shop-blue", 80, 100 - current), ("shop-green", 80, current)], "wrong backend weights")
        if acknowledged:
            owner, = observed["status"]["parents"]
            accepted = {c["type"] for c in owner["conditions"] if c["status"] == "True" and
                        c["observedGeneration"] == observed["metadata"]["generation"]}
            ack = self.acknowledgements.get(route.name)
            check(owner["controllerName"] == "shop.example/lab" and owner["parentRef"] == self.parent
                  and {"Accepted", "ResolvedRefs"} <= accepted and ack and ack.route == revision(observed),
                  "unacknowledged route")
        return backends[1]["weight"]

    def analyze(self, route, current, *, risk=False, false_claim=False):
        # Bind the trusted observer's snapshot to both ConfigMaps outside the handler.
        self.current_weight(route, current, acknowledged=False)
        version = revision(route.live)
        ack = self.acknowledgements.get(route.name)
        if not ack or ack.route != version:
            ack = None
        sample = Analysis(version, ack, self.backend_versions(), self.lab.now)
        elapsed = sample.sampled - ack.at if ack else 0
        record = self.lab.issue("canary", weight=str(current), stableWeight=str(100 - current),
                                liveStableRequests=str(200 * (100 - current)), candidateRequests=str(200 * current),
                                routeAcknowledged="true" if ack or false_claim else "false",
                                dwellSeconds=str(300 if false_claim else elapsed),
                                candidateP95Ms="350" if risk else "215")
        self.analyses[record.pin] = sample
        return record

    def change_weight(self, route, record):
        current = int(record.data["weight"])
        decision = record.result["decision"]
        if decision == "abort" and record.result["reason"] == "regression":
            selected = 0
        elif decision == "complete" and current == 100:
            selected = 100
        else:
            selected = {5: 25, 25: 50, 50: 100}.get(current) if decision == "advance" else None
        expected = "none" if decision == "complete" else str(selected)
        check(current in (5, 25, 50, 100) and selected is not None
              and record.result["nextWeight"] == expected, "weight held")
        desired = deepcopy(route.desired)
        desired["spec"]["rules"] = weights(selected)

        def guard():
            self.current_weight(route, current)
            sample = self.analyses.get(record.pin)
            ack = self.acknowledgements[route.name]
            check(sample and sample.route == revision(route.live) and sample.acknowledgement == ack,
                  "stale route analysis")
            elapsed = sample.sampled - ack.at
            check(ack.at <= sample.sampled == int(record.data["observedAt"]) == int(record.data["asOf"])
                  and elapsed == int(record.data["dwellSeconds"]) and (not selected or elapsed >= 300),
                  "inconsistent dwell")
            verify_ready(self.workloads["blue"], self.stable)
            if selected:
                verify_ready(self.workloads["green"], self.release)
            for key in ("blue", "green"):
                check(self.services[key].read()["spec"]["selector"]["slot"] == key, "backend changed")
            check(sample.backends == self.backend_versions(), "stale backend evidence")
            self.lab.validate(record)

        changed = route.commit(desired, guard)
        check(changed == (selected != current), "unexpected route write")
        return self.current_weight(route, selected, acknowledged=False)

    def abort(self, route, current):
        blue = self.workloads["blue"]
        ready(blue, False)
        risk = self.analyze(route, current, risk=True)
        refused(lambda: self.change_weight(route, risk), "stale deployment health")
        ready(blue)
        refused(lambda: self.change_weight(route, risk), "stale backend evidence")
        fresh = self.analyze(route, current, risk=True)
        check(self.change_weight(route, fresh) == 0, "abort failed")
        self.acknowledge(route)
        return self.current_weight(route, 0)

    def canary(self):
        route = self.route
        history = [self.current_weight(route, 5, acknowledged=False)]
        for current in (5, 25, 50, 100):
            if current == 25:
                # A plausible positive recommendation arrived before status caught up.
                stale = self.analyze(route, current, false_claim=True)
                refused(lambda: self.change_weight(route, stale), "unacknowledged route")
            self.acknowledge(route)
            if current == 25:
                refused(lambda: self.change_weight(route, stale), "stale route analysis")
            self.lab.now += 299
            early = self.analyze(route, current)
            check(early.result["reason"] == "dwell", "early recommendation")
            refused(lambda: self.change_weight(route, early), "weight held")
            forged = self.analyze(route, current, false_claim=True)
            refused(lambda: self.change_weight(route, forged), "inconsistent dwell")
            self.lab.now += 1
            refused(lambda: self.change_weight(route, forged), "inconsistent dwell")
            record = self.analyze(route, current)
            check(record.data["dwellSeconds"] == "300", "wrong boundary sample")
            if current == 100:
                check(self.change_weight(route, record) == 100, "full traffic unconfirmed")
                ready(self.workloads["green"], False)
                history.append(self.abort(route, current))
            else:
                history.append(self.change_weight(route, record))
        check(history == [5, 25, 50, 100, 0] and route.writes == 4, "unsafe progression")
        # Independent acknowledged routes test emergency fallback before the dwell ends.
        for step, branch in self.branches.items():
            self.acknowledge(branch)
            self.lab.now += 1
            check(self.abort(branch, step) == 0 and branch.writes == 1, "unsafe partial abort")
        return {"weights": history, "aborts": [*self.branches, 100], "heldSeconds": 299, "acceptedSeconds": 300}
