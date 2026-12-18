"""Disposable purpose-specific API owners. No credential or endpoint enters handler data."""
from copy import deepcopy
import time

from objects import NAMESPACE, NS, RBAC, Object, check, identity, refused


def image(obj):
    return obj["spec"]["template"]["spec"]["containers"][0]["image"]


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


def weights(green):
    return [{"backendRefs": [
        {"name": "shop-blue", "port": 80, "weight": 100 - green},
        {"name": "shop-green", "port": 80, "weight": green}]}]


class Owners:
    def __init__(self, lab, release, stable):
        self.lab, self.api, self.release, self.stable = lab, lab.api, release, stable
        self.workloads = {}
        for name in ("qa", "stg-eu", "stg-us", "pre-production", "production", "capacity", "blue", "green"):
            digest = stable if name in ("pre-production", "production", "blue") else release
            spec = deepcopy(lab.rollout.desired["spec"])
            spec["template"]["spec"]["containers"][0]["image"] = "shop.example/store@" + digest
            spec["template"]["metadata"]["labels"] = spec["selector"]["matchLabels"] = {"slot": name}
            owner = name if name in ("capacity", "pre-production", "production") else None
            self.workloads[name] = Object(self.api, owner, "Deployment", "shop-" + name, spec=spec)
        self.services = {
            name: Object(self.api, "routing" if name == "front" else None, "Service", "shop-" + name, spec={
                "selector": {"slot": "blue" if name == "front" else name},
                "ports": [{"port": 80, "targetPort": 8080}]})
            for name in ("blue", "green", "front")}
        self.parent = {"group": "gateway.networking.k8s.io", "kind": "Gateway", "name": "local"}
        self.route = Object(self.api, "routing", "HTTPRoute", "shop", spec={
            "parentRefs": [self.parent], "hostnames": ["shop.example.com"], "rules": weights(5)})
        self.freeze = Object(self.api, "incident", "ConfigMap", "release-freeze")

    def objects(self):
        return [*self.workloads.values(), *self.services.values(), self.route, self.freeze]

    def initialize(self):
        for obj in self.workloads.values():
            ready(obj)
        self.acknowledge()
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

        service.commit(desired, guard, after_preview=fault)
        check(service.read()["spec"]["selector"] == {"slot": target}, "selector did not change")

    def blue_green(self):
        green = self.lab.invoke("blue-green")
        self.outage(lambda fault: self.selector(green, "blue", "green", fault))
        self.selector(green, "blue", "green")
        refused(lambda: self.selector(green, "blue", "green"), "wrong route state")
        back = self.lab.issue("blue-green", active="green", smokePassed="false")
        ready(self.workloads["blue"], False)
        refused(lambda: self.selector(back, "green", "blue"), "stale deployment health")
        ready(self.workloads["blue"])
        self.selector(back, "green", "blue")
        return {"selector": self.services["front"].read()["spec"]["selector"],
                "writes": self.services["front"].writes, "outage": "held"}

    def acknowledge(self):
        route = self.route.read()
        conditions = [{"type": name, "status": "True", "reason": name,
                       "observedGeneration": route["metadata"]["generation"],
                       "lastTransitionTime": "2026-01-02T12:00:00Z", "message": "API fixture"}
                      for name in ("Accepted", "ResolvedRefs")]
        self.route.attest({"parents": [{"parentRef": self.parent, "controllerName": "shop.example/lab",
                                       "conditions": conditions}]})

    def current_weight(self, current, *, acknowledged=True):
        route = self.route.read()
        rule, = route["spec"]["rules"]
        backends = rule["backendRefs"]
        check([(b["name"], b["port"], b["weight"]) for b in backends] ==
              [("shop-blue", 80, 100 - current), ("shop-green", 80, current)], "wrong backend weights")
        if acknowledged:
            owner, = route["status"]["parents"]
            accepted = {c["type"] for c in owner["conditions"] if c["status"] == "True" and
                        c["observedGeneration"] == route["metadata"]["generation"]}
            check(owner["controllerName"] == "shop.example/lab" and owner["parentRef"]["name"] == "local"
                  and {"Accepted", "ResolvedRefs"} <= accepted, "unacknowledged route")
        return backends[1]["weight"]

    def change_weight(self, record):
        current = int(record.data["weight"])
        next_step = {"advance": {5: 25, 25: 50, 50: 100}, "abort": {100: 0}}
        selected = next_step.get(record.result["decision"], {}).get(current)
        check(selected is not None and record.result["nextWeight"] == str(selected), "weight held")
        desired = deepcopy(self.route.desired)
        desired["spec"]["rules"] = weights(selected)

        def guard():
            self.current_weight(current)
            verify_ready(self.workloads["blue"], self.stable)
            if selected:
                verify_ready(self.workloads["green"], self.release)
            for key in ("blue", "green"):
                check(self.services[key].read()["spec"]["selector"]["slot"] == key, "backend changed")
            self.lab.validate(record)

        self.route.commit(desired, guard)
        return self.current_weight(selected, acknowledged=False)

    def canary(self):
        history = [self.current_weight(5)]
        for current in (5, 25, 50, 100):
            evidence = {"weight": str(current), "stableWeight": str(100 - current),
                        "liveStableRequests": str(200 * (100 - current)), "candidateRequests": str(200 * current)}
            if current == 100:
                healthy = self.lab.issue("canary", **evidence)
                check(healthy.result["decision"] == "complete", "completion signal missing")
                ready(self.workloads["green"], False)
                evidence["candidateP95Ms"] = "350"
            record = self.lab.issue("canary", **evidence)
            if current == 25:
                refused(lambda: self.change_weight(record), "unacknowledged route")
                self.acknowledge()
            history.append(self.change_weight(record))
            if history[-1] != 25:
                self.acknowledge()
        check(self.current_weight(0) == 0 and history == [5, 25, 50, 100, 0], "unsafe progression")
        return history
