"""A6 and D3 on a disposable local API and a synthetic route controller."""
from base64 import b64encode
from copy import deepcopy
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import ssl
import sys
from tempfile import TemporaryDirectory
import time
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(ROOT / "examples/fleet/traffic"), str(ROOT / "examples/reactive/kubernetes")]
from objects import GROUP, LIVE, NAMESPACE, NS, control_plane, grant, identity, install_route
from pins import KUBE
from loopback import Edge, HOST, RECORD, RELEASES, require

sys.path.insert(0, str(ROOT / "compatibility/operators"))
from operators.admission import API_TOOLS, verified

NETWORK = "networking.k8s.io"
CLASSES = f"/apis/{NETWORK}/v1/ingressclasses"
INGRESS = f"/apis/{NETWORK}/v1/namespaces/{NS}/ingresses"
ROUTES = f"/apis/{GROUP}/v1/namespaces/{NS}/httproutes"
ADMISSION = "/apis/admissionregistration.k8s.io/v1"
ZONE = NAMESPACE + "/configmaps/shop-zone"
TLS = NAMESPACE + "/secrets/shop-tls"
APPROVED = "lab-approved"
CONTROLLER = "routing.apsides.test/local"
PARENT = {"group": GROUP, "kind": "Gateway", "name": "shop-edge"}
DEFAULT = "ingressclass.kubernetes.io/is-default-class"
BLUE, GREEN = "shop-blue", "shop-green"


def create_class(api, name, default=False):
    return api.request(CLASSES, "POST", {
        "apiVersion": NETWORK + "/v1", "kind": "IngressClass",
        "metadata": {"name": name, "annotations": {DEFAULT: "true"} if default else {}},
        "spec": {"controller": CONTROLLER if not default else "other.apsides.test/" + name}})


def ingress(name, explicit=True):
    spec = {"tls": [{"hosts": [HOST], "secretName": "shop-tls"}],
            "rules": [{"host": HOST, "http": {"paths": [{"path": "/", "pathType": "Exact",
                      "backend": {"service": {"name": "shop-edge", "port": {"number": 80}}}}]}}]}
    if explicit:
        spec["ingressClassName"] = APPROVED
    return {"apiVersion": NETWORK + "/v1", "kind": "Ingress", "metadata": {"name": name}, "spec": spec}


def route_spec(name):
    return {"hostnames": [HOST], "parentRefs": [PARENT], "rules": [{
        "matches": [{"path": {"type": "PathPrefix", "value": "/"}}],
        "backendRefs": [{"kind": "Service", "group": "", "name": name, "port": 80, "weight": 1}]}]}


def policy(api):
    # Class omission is also checked on the caller's original plan. Admission
    # alone only sees the value after Kubernetes has applied its defaults.
    metadata = {"name": "require-approved-class"}
    api.request(ADMISSION + "/validatingadmissionpolicies", "POST", {
        "kind": "ValidatingAdmissionPolicy", "apiVersion": "admissionregistration.k8s.io/v1",
        "metadata": metadata, "spec": {"failurePolicy": "Fail",
            "matchConstraints": {"resourceRules": [{"apiGroups": [NETWORK], "apiVersions": ["v1"],
                                  "resources": ["ingresses"], "operations": ["CREATE", "UPDATE"]}]},
            "matchConditions": [{"name": "owner", "expression": "request.userInfo.username == 'writer'"}],
            "validations": [{"expression": "has(object.spec.ingressClassName) && "
                             f"object.spec.ingressClassName == '{APPROVED}'",
                             "reason": "Forbidden", "message": "explicit approved class required"}]}})
    api.request(ADMISSION + "/validatingadmissionpolicybindings", "POST", {
        "kind": "ValidatingAdmissionPolicyBinding", "apiVersion": "admissionregistration.k8s.io/v1",
        "metadata": metadata, "spec": {"policyName": metadata["name"], "validationActions": ["Deny"]}})


def bootstrap(api, edge, cache):
    api.request("/api/v1/namespaces", "POST", {"kind": "Namespace", "apiVersion": "v1",
                                               "metadata": {"name": NS}})
    install_route(api, cache / "envoy.yaml")
    approved = create_class(api, APPROVED)
    zone = api.request(NAMESPACE + "/configmaps", "POST", {
        "apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "shop-zone"},
        "immutable": True, "data": RECORD})
    certificate = api.request(NAMESPACE + "/secrets", "POST", {
        "apiVersion": "v1", "kind": "Secret", "metadata": {"name": "shop-tls"},
        "type": "kubernetes.io/tls", "immutable": True,
        "data": {"tls." + suffix: b64encode((edge.folder / (HOST + "." + suffix)).read_bytes()).decode()
                 for suffix in ("crt", "key")}})
    services = {}
    for name in ("shop-edge", BLUE, GREEN):
        services[name] = api.request(NAMESPACE + "/services", "POST", {
            "kind": "Service", "apiVersion": "v1", "metadata": {"name": name},
            "spec": {"selector": {"revision": RELEASES.get(name, "edge")},
                     "ports": [{"port": 80, "targetPort": 8080}]}})
    route = api.request(ROUTES, "POST", {"kind": "HTTPRoute", "apiVersion": GROUP + "/v1",
        "metadata": {"name": "shop"}, "spec": route_spec(BLUE)})
    grant(api, "writer", {(NETWORK, "ingresses", "update"): {"shop"},
                          (GROUP, "httproutes", "update"): {"shop"}})
    grant(api, "monitor", {(GROUP, "httproutes/status", "update"): {"shop"}})
    grant(api, "review", {(NETWORK, "ingresses", "get"): {"shop"},
                          (GROUP, "httproutes", "get"): {"shop"}, ("", "services", "get"): services})
    policy(api)
    return approved, zone, certificate, services, route


def default_probe(api, expected):
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        result = api.request(INGRESS + "?dryRun=All", "POST", ingress("implicit", False))
        if result["spec"].get("ingressClassName") == expected:
            return expected
        time.sleep(.05)
    raise ValueError("unexpected defaulting behavior")


def verify_ingress(obj, approved, pinned_uid):
    require(not obj["metadata"].get("deletionTimestamp") and obj["spec"] == ingress("shop")["spec"]
            and "kubernetes.io/ingress.class" not in obj["metadata"].get("annotations", {}),
            "unapproved ingress")
    require(approved["metadata"]["name"] == APPROVED and approved["metadata"]["uid"] == pinned_uid
            and not approved["metadata"].get("deletionTimestamp")
            and approved["spec"] == {"controller": CONTROLLER}, "unapproved class owner")


def acknowledge(api, route, accepted):
    obj = deepcopy(route)
    now = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    conditions = [{"type": name, "status": str(ok), "observedGeneration": obj["metadata"]["generation"],
                   "lastTransitionTime": now, "reason": name if ok else "NotAllowedByListeners",
                   "message": "local gateway fixture"}
                  for name, ok in (("Accepted", accepted), ("ResolvedRefs", True))]
    obj["status"] = {"parents": [{"parentRef": PARENT, "controllerName": CONTROLLER,
                                  "conditions": conditions}]}
    return api.request(ROUTES + "/shop/status", "PUT", obj, user="monitor")


def accepted_backend(route, expected):
    require(expected in RELEASES and route["spec"] == route_spec(expected), "wrong route plan")
    owner, = route["status"]["parents"]
    require(owner["parentRef"] == PARENT and owner["controllerName"] == CONTROLLER,
            "unexpected route controller")
    conditions = owner["conditions"]
    generation = route["metadata"]["generation"]
    require(len(conditions) == 2 and {c["type"] for c in conditions} == {"Accepted", "ResolvedRefs"}
            and all(c.get("observedGeneration") == generation for c in conditions), "stale acknowledgement")
    require(all(c["status"] == "True" for c in conditions), "route rejected")
    return route["spec"]["rules"][0]["backendRefs"][0]["name"]


def exercise(api, edge, cache):
    approved, zone, cert, services, route = bootstrap(api, edge, cache)
    defaults, probes = [], []

    def check_route(expected):
        current = api.request(INGRESS + "/shop", user="review")
        require(identity(current) == identity(live), "unexpected ingress edit")
        verify_ingress(current, api.request(CLASSES + "/" + APPROVED), approved["metadata"]["uid"])
        obj = api.request(ROUTES + "/shop", user="review")
        require(identity(obj) == identity(route) and not obj["metadata"].get("deletionTimestamp"),
                "unexpected route edit")
        name = accepted_backend(obj, expected)
        for key in ("shop-edge", name):
            service = api.request(NAMESPACE + "/services/" + key, user="review")
            require(identity(service) == identity(services[key])
                    and service["spec"]["selector"] == {"revision": RELEASES.get(key, "edge")},
                    "unapproved service")
        require(identity(api.request(TLS)) == identity(cert), "certificate changed")
        edge.select(name)

    def observe(step, desired, serving, refusal=None):
        require(identity(api.request(ZONE)) == identity(zone), "zone changed")
        try:
            check_route(desired)
        except ValueError as error:
            if not refusal or str(error) != refusal:
                raise
        else:
            require(not refusal, "unacknowledged route activated")
        probes.append({"step": step, "generation": route["metadata"]["generation"], "desired": desired,
                       "decision": refusal or "accepted", **edge.probe(serving)})

    with edge.listen(zone["data"]):
        edge.negative_controls()
        route = acknowledge(api, route, True)
        for count, expected in enumerate((None, "default-a", "default-z")):
            if expected:
                if count == 2:
                    # Avoid the equal-creation-time tie breaker in the defaulting plugin.
                    time.sleep(1.05)
                create_class(api, expected, default=True)
            actual = [c for c in api.request(CLASSES)["items"]
                      if c["metadata"].get("annotations", {}).get(DEFAULT) == "true"]
            require(len(actual) == count, "wrong number of default classes")
            if count == 2:
                stamps = {c["metadata"]["name"]: c["metadata"]["creationTimestamp"] for c in actual}
                require(stamps["default-z"] > stamps["default-a"], "ambiguous default timestamps")
            observed = default_probe(api, expected)
            plan = ingress("shop")
            verify_ingress(plan, approved, approved["metadata"]["uid"])
            # The defaulting plugin runs on CREATE. Repeat that path with each set of defaults.
            admitted = api.request(INGRESS + "?dryRun=All", "POST", ingress("explicit-probe"))
            verify_ingress(admitted, approved, approved["metadata"]["uid"])
            if not count:
                live = api.request(INGRESS, "POST", plan)
            else:
                want = deepcopy(live)
                want["metadata"]["annotations"] = {"routing.apsides.test/defaults": str(count)}
                live = api.request(INGRESS + "/shop", "PUT", want, user="writer")
            defaults.append({"defaults": count, "implicit": observed, "explicit": live["spec"]["ingressClassName"]})
            observe(f"defaults-{count}", BLUE, BLUE)

        wrong = deepcopy(live)
        wrong["spec"]["ingressClassName"] = "default-z"
        refused = api.request(INGRESS + "/shop", "PUT", wrong, user="writer", expect=(403,))
        require("explicit approved class required" in refused["message"], "wrong admission refusal")
        observe("class-rejected", BLUE, BLUE)
        for path, user, method in [(ZONE, "writer", "DELETE"), (ZONE, "monitor", "DELETE"),
                                   (TLS, "writer", "GET"), (ROUTES + "/shop/status", "writer", "PUT")]:
            api.request(path, method, route if method == "PUT" else None, user=user, expect=(403,))

        for step, desired, accepted, serving in [
            ("candidate-rejected", GREEN, False, BLUE),
            ("restore-stable", BLUE, True, BLUE),
            ("cutover", GREEN, True, GREEN),
            ("rollback-rejected", BLUE, False, GREEN),
        ]:
            proposal = deepcopy(route)
            proposal["spec"] = route_spec(desired)
            updated = api.request(ROUTES + "/shop", "PUT", proposal, user="writer")
            require(updated["metadata"]["generation"] == route["metadata"]["generation"] + 1
                    and identity(updated)[0] == identity(route)[0], "unexpected route generation")
            previous, route = edge.active, updated
            observe(step + "-pending", desired, previous, "stale acknowledgement")
            route = acknowledge(api, route, accepted)
            observe(step, desired, serving, None if accepted else "route rejected")
        route = acknowledge(api, route, True)
        observe("rollback", BLUE, BLUE)
        require(edge.hits == [BLUE] * 9 + [GREEN] * 3 + [BLUE], "unexpected backend traffic")
    return {"D3": defaults, "A6": probes, "denials": {"class": 403, "rbac": 4, "wrongHost": 421,
            "wrongSan": "rejected", "unapproved": 503}, "dns": {**RECORD, "authoritative": True,
            "unchangedUidVersion": True}, "tls": {"san": HOST, "leafSha256": edge.fingerprint},
            "httpRouteUid": identity(route)[0], "requests": len(edge.hits)}


def run():
    for tool, sha in API_TOOLS.items():
        verified(tool, sha)
    cache = Path(os.environ.get("APSIDES_COMPAT_CACHE", ROOT / "work/compatibility/cache")).resolve()
    with TemporaryDirectory(prefix="aps-routing-") as folder:
        env = {"PATH": os.environ["PATH"], "HOME": folder, "KUBECONFIG": os.devnull}
        with patch.dict(os.environ, env, clear=True), control_plane(("writer", "review", "monitor")) as api:
            require(api.request("/version")["gitVersion"] == "v" + KUBE, "unreviewed Kubernetes version")
            observed = exercise(api, Edge(Path(folder)), cache)
    return {"schemaVersion": "apsides.dev/routing-lab/v1", "result": "passed", "kubernetes": KUBE,
            "etcd": "3.6.5", "gatewaySchemaSourceSha256": LIVE["envoy.yaml"][1],
            "tlsLibrary": ssl.OPENSSL_VERSION, "scope": "loopback", "productionTouched": False,
            "simulated": ["gateway-controller", "ingress-controller", "service-network", "DNS-provider"],
            **observed}


if __name__ == "__main__":
    try:
        print(json.dumps(run(), separators=(",", ":")))
    except Exception as error:
        print(json.dumps({"result": "failed", "reason": type(error).__name__}))
        raise SystemExit(1) from None
