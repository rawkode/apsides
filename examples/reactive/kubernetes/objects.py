"""Exact-name role setup and conditional application in one disposable namespace."""
from copy import deepcopy
from hashlib import sha256
import json
from pathlib import Path
import re
import sys
import time

import yaml

ROOT = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(ROOT / "examples/fleet/lab"), str(ROOT / "compatibility")]
from control_plane import control_plane
from pins import LIVE

NS = "shop-staging"
NAMESPACE = "/api/v1/namespaces/" + NS
GROUP = "gateway.networking.k8s.io"
RBAC = "rbac.authorization.k8s.io"
APIS = {"ConfigMap": ("v1", "configmaps"), "Deployment": ("apps/v1", "deployments"),
        "Service": ("v1", "services"), "HTTPRoute": (GROUP + "/v1", "httproutes")}
APPLY = "application/apply-patch+yaml"
USERS = ("publisher", "handler", "review", "rollout", "pre-production", "production", "routing",
         "capacity", "monitor", "incident", "outsider")


class Hold(Exception):
    """The local owner cannot verify its authority or the latest observation."""


def check(condition, reason):
    if not condition:
        raise Hold(reason)


def refused(action, reason):
    try:
        action()
    except Hold as error:
        if str(error) == reason:
            return
        raise
    raise AssertionError("expected refusal: " + reason)


def bridge(op, **values):
    print(json.dumps({"op": op, **values}), flush=True)
    return json.loads(sys.stdin.readline(65536))


def install_route(api, manifest):
    raw = manifest.read_bytes()
    check(sha256(raw).hexdigest() == LIVE["envoy.yaml"][1], "wrong Gateway API manifest")
    key = "httproutes." + GROUP
    document, = (doc for doc in re.split(r"(?m)^---[ \t]*$", raw.decode()) if "\n  name: " + key + "\n" in doc)
    crd = yaml.safe_load(document)
    check(crd["kind"] == "CustomResourceDefinition" and crd["metadata"]["name"] == key, "wrong CRD")
    path = "/apis/apiextensions.k8s.io/v1/customresourcedefinitions"
    api.request(path, "POST", crd)
    for _ in range(100):
        conditions = api.request(path + "/" + key)["status"].get("conditions") or []
        if any(c["type"] == "Established" and c["status"] == "True" for c in conditions):
            return
        time.sleep(.1)
    raise Hold("HTTPRoute API unavailable")


def grant(api, user, permissions):
    base = "/apis/" + RBAC + "/v1/namespaces/" + NS
    metadata = {"name": "lab-" + user}
    rules = []
    for (group, kind, verbs), names in permissions.items():
        rules.append({"apiGroups": [group], "resources": [kind], "verbs": verbs.split(),
                      "resourceNames": sorted(names)})
    if user == "capacity":
        rules.append({"apiGroups": ["autoscaling"], "resources": ["horizontalpodautoscalers"],
                      "verbs": ["list"]})
    api.request(base + "/roles", "POST", {
        "kind": "Role", "apiVersion": RBAC + "/v1", "metadata": metadata, "rules": rules})
    api.request(base + "/rolebindings", "POST", {
        "kind": "RoleBinding", "apiVersion": RBAC + "/v1", "metadata": metadata,
        "roleRef": {"apiGroup": RBAC, "kind": "Role", "name": metadata["name"]},
        "subjects": [{"apiGroup": RBAC, "kind": "User", "name": user}]})


def authorize(api, objects):
    by_user = {user: {} for user in USERS if user != "outsider"}

    def add(user, group, resource, verbs, key):
        by_user[user].setdefault((group, resource, verbs), set()).add(key)

    for obj in objects:
        version, resource = APIS[obj.kind]
        group = version.partition("/")[0] if "/" in version else ""
        if obj.user is not None:
            add(obj.user, group, resource, "get patch", obj.name)
        add("review", group, resource, "get", obj.name)
        if obj.kind in ("Deployment", "HTTPRoute"):
            add("monitor", group, resource + "/status", "update", obj.name)
    for user, rules in by_user.items():
        grant(api, user, rules)


def identity(obj):
    return obj["metadata"]["uid"], obj["metadata"]["resourceVersion"]


def effect(obj):
    # Compare admitted data and spec, including defaults, independently of revision metadata.
    return (obj.get("data", {}), obj.get("spec"), obj["metadata"].get("annotations", {}))


class Object:
    """One enrolled UID and field manager. No runtime create, forced takeover or implicit rebind."""

    def __init__(self, api, user, kind, name, **fields):
        self.api, self.user, self.kind, self.name = api, user, kind, name
        self.manager = {"handler": "apsides-handler-shop-reactive",
                        "rollout": "apsides-shop-reactive"}.get(user, "lab-" + (user or "bootstrap"))
        version, resource = APIS[kind]
        base = "/api/v1" if version == "v1" else "/apis/" + version
        self.path = f"{base}/namespaces/{NS}/{resource}/{name}"
        self.apply = self.path + "?fieldValidation=Strict&fieldManager=" + self.manager
        self.desired = {"kind": kind, "apiVersion": version,
                        "metadata": {"name": name, "namespace": NS}, **fields}
        # Bootstrap before granting any user access. Keep a single manager across enrollment.
        api.request(self.path, expect=(404,))
        self.live = api.request(self.apply, "PATCH", self.desired, content_type=APPLY, expect=(201,))
        self.writes = 0

    def read(self):
        obj = self.api.request(self.path, user="review", expect=(200, 403))
        check(obj.get("code") != 403, "reader unavailable")
        check(identity(obj) == identity(self.live) and not obj["metadata"].get("deletionTimestamp"),
              "identity or version changed")
        return obj

    def attest(self, status):
        # A synthetic controller owns only the status subresource.
        obj = self.read()
        obj["status"] = status
        updated = self.api.request(self.path + "/status", "PUT", obj, user="monitor")
        check(effect(updated) == effect(obj) and identity(updated)[0] == identity(obj)[0], "status changed spec")
        self.live = updated

    def payload(self, desired):
        uid, version = identity(self.live)
        return bridge("apply", name=self.name, manager=self.manager, desired=desired, uid=uid, version=version)

    def commit(self, desired, guard, *, after_preview=None, lose_reply=False):
        check(self.user is not None, "read-only reference")
        before = self.read()
        guard()
        if desired == self.desired:
            return False
        payload = self.payload(desired)
        dry = self.api.request(self.apply + "&dryRun=All", "PATCH", payload,
                               user=self.user, content_type=APPLY, expect=(200,))
        check(identity(self.read()) == identity(before), "dry run persisted")
        if after_preview:
            after_preview()
        guard()
        reply = self.api.request(self.apply, "PATCH", payload, user=self.user, content_type=APPLY, expect=(200,))
        if lose_reply:
            reply = None
        # A lost reply requires independent read-back. Never issue a second mutation to discover success.
        observed = self.api.request(self.path, user="review")
        fields, = (e["fieldsV1"] for e in observed["metadata"]["managedFields"]
                   if e["manager"] == self.manager and e["operation"] == "Apply")
        if self.kind == "ConfigMap":
            check({"f:" + key for key in desired["data"]} <= fields.get("f:data", {}).keys(),
                  "missing ConfigMap field ownership")
        else:
            check("f:spec" in fields, "missing specification owner")
        check(identity(observed)[0] == identity(before)[0] and identity(observed) != identity(before)
              and effect(observed) == effect(dry) and (reply is None or identity(reply) == identity(observed)),
              "ambiguous commit")
        self.live, self.desired = observed, deepcopy(desired)
        self.writes += 1
        return True


def races(slot):
    """Fault injection after the normal fixture checks. Use real apply conflicts."""
    api = slot.api
    desired = deepcopy(slot.desired)
    desired["data"]["decision"] = "rejected-probe"
    stale = slot.payload(desired)
    # A disjoint owner adds its own key and advances resourceVersion.
    peer = {"kind": "ConfigMap", "apiVersion": "v1", "metadata": {"name": slot.name, "namespace": NS},
            "data": {"external": "retain"}}
    updated = api.request(slot.path + "?fieldManager=foreign", "PATCH", peer, content_type=APPLY)
    api.request(slot.apply, "PATCH", stale, content_type=APPLY, user=slot.user, expect=(409,))
    fresh = identity(updated)
    payload = bridge("apply", name=slot.name, desired=desired, uid=fresh[0],
                     version=fresh[1], manager=slot.manager)
    payload["data"]["external"] = "takeover"
    conflict = api.request(slot.apply, "PATCH", payload, content_type=APPLY, user=slot.user, expect=(409,))
    check("foreign" in conflict["message"], "unrelated field conflict")
    check(identity(api.request(slot.path)) == fresh, "conflict mutated object")

    # Replace the ConfigMap and isolate the UID check by supplying a current resourceVersion.
    api.request(slot.path, "DELETE", {"apiVersion": "v1", "kind": "DeleteOptions",
                                     "preconditions": {"uid": fresh[0], "resourceVersion": fresh[1]}})
    replacement = api.request(NAMESPACE + "/configmaps", "POST", peer)
    payload = bridge("apply", name=slot.name, desired=desired, uid=fresh[0],
                     version=identity(replacement)[1], manager=slot.manager)
    api.request(slot.apply, "PATCH", payload, content_type=APPLY, user=slot.user, expect=(409, 422))
    refused(slot.read, "identity or version changed")
    check(identity(api.request(slot.path)) == identity(replacement), "replacement mutated")
    return {"version": "rejected", "competingField": "rejected", "replacement": "rejected"}
