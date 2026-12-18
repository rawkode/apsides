"""Test-only bootstrap. All admin calls target the disposable API server."""
import json
from pathlib import Path
import time

from .resources import ENROLLER, NS

RBAC = "rbac.authorization.k8s.io"
API = "/apis/" + RBAC + "/v1/"
NETWORK = "networking.k8s.io"
CERT = "cert-manager.io"
DNS = "externaldns.k8s.io"
ROUTES = [(NETWORK, "ingresses"), (CERT, "certificates"), (DNS, "dnsendpoints")]


def identities(names):
    return ["author", "provision", ENROLLER, "observer",
            *(purpose + ":" + ns for purpose in ("router", "retire") for ns in names)]


def rule(group, resource, verbs, names=None):
    values = {"apiGroups": [group], "resources": [resource], "verbs": verbs.split()}
    if names:
        values["resourceNames"] = names
    return values


def roles(api, key, rules, user=None):
    metadata = {"name": "preview-" + key}
    api.request(API + "clusterroles", "POST", {
        "kind": "ClusterRole", "apiVersion": RBAC + "/v1", "metadata": metadata, "rules": rules})
    if user:
        bind(api, user, key)


def bind(api, user, key, ns=None):
    role = "preview-" + key
    collection = API + (f"namespaces/{ns}/rolebindings" if ns else "clusterrolebindings")
    api.request(collection, "POST", {
        "kind": "RoleBinding" if ns else "ClusterRoleBinding", "apiVersion": RBAC + "/v1",
        "metadata": {"name": role},
        "roleRef": {"apiGroup": RBAC, "kind": "ClusterRole", "name": role},
        "subjects": [{"apiGroup": RBAC, "kind": "User", "name": user}]})


def crd(api, group, version, kind, plural):
    url = "/apis/apiextensions.k8s.io/v1/customresourcedefinitions"
    key = plural + "." + group
    # Only exercise storage, authorization and optimistic concurrency for the requests.
    schema = {"type": "object", "properties": {
        "spec": {"type": "object", "x-kubernetes-preserve-unknown-fields": True}}}
    metadata = {"name": key, "annotations": {"api-approved.kubernetes.io": "unapproved, experimental-only"}}
    api.request(url, "POST", {
        "kind": "CustomResourceDefinition", "apiVersion": "apiextensions.k8s.io/v1",
        "metadata": metadata, "spec": {
            "scope": "Namespaced", "group": group,
            "names": {"plural": plural, "kind": kind},
            "versions": [{"name": version, "served": True, "storage": True,
                          "schema": {"openAPIV3Schema": schema}}]}})
    for _ in range(100):
        status = api.request(url + "/" + key)["status"]
        if any(c["type"] == "Established" and c["status"] == "True" for c in status.get("conditions") or []):
            return
        time.sleep(.1)
    raise AssertionError("CRD never established")


def admission(api, key, actor, group, resource, condition):
    prefix = "/apis/admissionregistration.k8s.io/v1/"
    metadata = {"name": key}
    api.request(prefix + "validatingadmissionpolicies", "POST", {
        "kind": "ValidatingAdmissionPolicy", "apiVersion": "admissionregistration.k8s.io/v1",
        "metadata": metadata, "spec": {
            "failurePolicy": "Fail", "matchConditions": [{"name": "creator", "expression": actor}],
            "matchConstraints": {"resourceRules": [{"apiGroups": [group], "apiVersions": ["*"],
                "operations": ["CREATE"], "resources": [resource]}]},
            "validations": [{"expression": condition}]}})
    api.request(prefix + "validatingadmissionpolicybindings", "POST", {
        "kind": "ValidatingAdmissionPolicyBinding", "apiVersion": "admissionregistration.k8s.io/v1",
        "metadata": metadata, "spec": {"policyName": key, "validationActions": ["Deny"]}})


def routing_policy(api):
    # Namespace-scoped create RBAC alone could claim another host in the same zone.
    actor = "request.userInfo.username.startsWith('router:')"
    host = "(request.namespace + '.preview.example.com')"
    owned = ("request.userInfo.username == 'router:' + request.namespace && object.metadata.name == 'shop'"
             " && !has(object.metadata.annotations) && !has(object.metadata.ownerReferences) && ")
    admission(api, "preview-route", actor, NETWORK, "ingresses", owned +
        "object.spec.ingressClassName == 'preview' && !has(object.spec.defaultBackend)"
        " && size(object.spec.rules) == 1 && object.spec.rules[0].host == " + host +
        " && size(object.spec.tls) == 1 && object.spec.tls[0].hosts == [" + host + "]"
        " && object.spec.tls[0].secretName == 'shop-tls'"
        " && object.spec.rules[0].http.paths.all(p, p.backend.service.name == 'shop')")
    admission(api, "preview-certificate", actor, CERT, "certificates", owned +
        "object.spec.secretName == 'shop-tls' && object.spec.dnsNames == [" + host + "]"
        " && object.spec.issuerRef.name == 'preview' && object.spec.issuerRef.kind == 'ClusterIssuer'"
        " && !has(object.spec.commonName) && !has(object.spec.otherNames)")
    admission(api, "preview-dns", actor, DNS, "dnsendpoints", owned +
        "size(object.spec.endpoints) == 1 && object.spec.endpoints[0].dnsName == " + host +
        " && object.spec.endpoints[0].recordType == 'CNAME'"
        " && object.spec.endpoints[0].targets == ['preview-gateway.example.com']")


def bootstrap(api, names):
    crd(api, CERT, "v1", "Certificate", "certificates")
    crd(api, DNS, "v1alpha1", "DNSEndpoint", "dnsendpoints")
    api.apply(Path(__file__).resolve().parents[1] / "platform/profiles.yaml")
    roles(api, "namespace", [rule("", "namespaces", "create")], "provision")
    roles(api, "identity", [rule("", "namespaces", "get", ["kube-system", *names])], "observer")
    roles(api, "observer", [rule("", "persistentvolumeclaims", "list"),
                            rule("", "resourcequotas", "get", ["budget"]),
                            rule("", "configmaps", "get", ["apsides-environment"]),
                            rule(NETWORK, "networkpolicies", "get list"),
                            *(rule(g, r, "get list") for g, r in ROUTES)])
    roles(api, "provision", [rule("", "resourcequotas", "create"),
                             rule(NETWORK, "networkpolicies", "create")])
    roles(api, "enroller", [rule("", "configmaps", "create")])
    roles(api, "router", [rule(g, r, "create") for g, r in ROUTES])
    roles(api, "retire", [rule(g, r, "delete", ["shop"]) for g, r in ROUTES])
    # Namespace creation cannot be restricted by resourceNames. Require admission too.
    key = "preview-bootstrap"
    routing_policy(api)
    admission(api, "preview-isolate", "request.userInfo.username == 'provision'", NETWORK, "networkpolicies",
        "object.metadata.name == 'isolate' && object.spec.policyTypes == ['Ingress', 'Egress']"
        " && !has(object.spec.egress) && !has(object.spec.podSelector.matchLabels)"
        " && !has(object.spec.podSelector.matchExpressions) && size(object.spec.ingress) == 1"
        " && size(object.spec.ingress[0].ports) == 1 && object.spec.ingress[0].ports[0].port == 8080"
        " && !has(object.spec.ingress[0].ports[0].endPort) && object.spec.ingress[0].ports[0].protocol == 'TCP'"
        " && size(object.spec.ingress[0].from) == 1"
        " && object.spec.ingress[0].from[0].namespaceSelector.matchLabels['kubernetes.io/metadata.name']"
        " == 'preview-gateway'")
    admission(api, key, "request.userInfo.username == 'provision'", "", "namespaces",
        "object.metadata.name in " + json.dumps(sorted(names)) +
        " && object.metadata.labels['apsides.dev/preview'] == object.metadata.name"
        " && object.metadata.labels['apsides.dev/profile-role'] == 'projection'"
        " && object.metadata.labels['pod-security.kubernetes.io/enforce'] == 'restricted'")
    for _ in range(100):
        response = api.request(NS + "?dryRun=All", "POST", {
            "kind": "Namespace", "apiVersion": "v1", "metadata": {"name": "outside"}},
            user="provision", expect=(201, 403, 422))
        if response.get("kind") == "Status" and key in response["message"]:
            return
        time.sleep(.1)
    raise AssertionError("namespace admission policy never activated")


class Gateway:
    """Lab-only admin installs per-namespace bindings after eligible namespace creation."""

    def __init__(self, api, names):
        self.api, self.names = api, names
        self.before = self.after = None

    def request(self, path, method, data, *, user, expect):
        if self.before:
            self.before(path, method, data)
        if user in ("router", "retire"):
            ns = path.split("/namespaces/")[1].split("/")[0]
            user += ":" + ns
        result = self.api.request(path, method, data, user=user, expect=expect)
        if method == "POST" and path == NS:
            ns = result["metadata"]["name"]
            if ns not in self.names:
                raise AssertionError("unregistered namespace")
            for key in ("observer", "provision", "router", "retire", "enroller"):
                principal = ENROLLER if key == "enroller" else key
                if key in ("router", "retire"):
                    principal += ":" + ns
                bind(self.api, principal, key, ns)
            roles(self.api, "retire-" + ns, [rule("", "namespaces", "delete", [ns])], "retire:" + ns)
        if self.after:
            self.after(path, method, result)
        return result
