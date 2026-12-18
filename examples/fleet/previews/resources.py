"""Platform-owned resources for one isolated shop lifecycle."""
from dataclasses import dataclass
from hashlib import sha256
import json

NS = "/api/v1/namespaces"
ENROLLER = "system:serviceaccount:apsides-system:profile-enroller"
REPO = "example/shop"


class Hold(Exception):
    """Operator intervention or a fresh observation is required."""


def require(condition, reason):
    if not condition:
        raise Hold(reason)


def digest(obj):
    data = json.dumps(obj, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
    return "sha256:" + sha256(data.encode()).hexdigest()


def name(number, lifecycle):
    # Same tuple, canonical bytes and truncation as fleet::catalog::Preview::name.
    suffix = digest([REPO, number, lifecycle])[7:19]
    return f"shop-pr-{number}-{suffix}"


def hostname(ns):
    return ns + ".preview.example.com"


@dataclass(frozen=True)
class Resource:
    user: str
    collection: str
    body: dict

    @property
    def path(self):
        return self.collection + "/" + self.body["metadata"]["name"]

    @property
    def kind(self):
        return self.body["kind"]


def resources(ns):
    host = hostname(ns)
    core = NS + "/" + ns + "/"
    network = "/apis/networking.k8s.io/v1/namespaces/" + ns + "/"
    labels = {"apsides.dev/preview": ns}

    def resource(owner, collection, kind, key, spec=None, extra=None):
        version = collection.split("/namespaces")[0].split("/", 2)[2]
        body = {"apiVersion": version, "kind": kind,
                "metadata": {"name": key, "labels": {**labels, **(extra or {})}}}
        if kind != "Namespace":
            body["metadata"]["namespace"] = ns
        if spec is not None:
            body["spec"] = spec
        return Resource(owner, collection, body)

    return [
        resource("provision", NS, "Namespace", ns, extra={
            "apsides.dev/profile-role": "projection",
            "pod-security.kubernetes.io/enforce": "restricted"}),
        resource("provision", core + "resourcequotas", "ResourceQuota", "budget", {"hard": {
            "pods": "4", "requests.cpu": "1", "requests.memory": "1Gi",
            "limits.cpu": "2", "limits.memory": "2Gi", "persistentvolumeclaims": "0"}}),
        resource("provision", network + "networkpolicies", "NetworkPolicy", "isolate", {
            "podSelector": {}, "policyTypes": ["Ingress", "Egress"],
            "ingress": [{"from": [{"namespaceSelector": {"matchLabels": {
                "kubernetes.io/metadata.name": "preview-gateway"}}}],
                "ports": [{"port": 8080, "protocol": "TCP"}]}]}),
        resource(ENROLLER, core + "configmaps", "ConfigMap", "apsides-environment"),
        resource("router", "/apis/cert-manager.io/v1/namespaces/" + ns + "/certificates",
                 "Certificate", "shop", {
                     "secretName": "shop-tls", "dnsNames": [host],
                     "issuerRef": {"kind": "ClusterIssuer", "name": "preview"}}),
        resource("router", network + "ingresses", "Ingress", "shop", {
            "ingressClassName": "preview",
            "tls": [{"hosts": [host], "secretName": "shop-tls"}],
            "rules": [{"host": host, "http": {"paths": [{"path": "/", "pathType": "Prefix",
                "backend": {"service": {"name": "shop", "port": {"number": 80}}}}]}}]}),
        resource("router", "/apis/externaldns.k8s.io/v1alpha1/namespaces/" + ns + "/dnsendpoints",
                 "DNSEndpoint", "shop", {"endpoints": [{
                     "dnsName": host, "recordType": "CNAME", "recordTTL": 60,
                     "targets": ["preview-gateway.example.com"]}]}),
    ]


def check(resource, obj, uid):
    meta = obj["metadata"]
    expected = resource.body
    require(meta["uid"] == uid and meta["name"] == expected["metadata"]["name"]
            and meta.get("namespace") == expected["metadata"].get("namespace")
            and obj["kind"] == resource.kind and not meta.get("ownerReferences")
            and expected["metadata"]["labels"].items() <= meta.get("labels", {}).items(),
            "replaced or unowned " + resource.kind)
    if "spec" in expected:
        require(obj.get("spec") == expected["spec"] and not meta.get("annotations"),
                "changed " + resource.kind)


class Platform:
    """Use a trusted API client and independently pinned cluster identity."""

    def __init__(self, api, system_uid):
        self.api = api
        self.system_uid = system_uid

    def call(self, path, method="GET", data=None, user="observer", expect=(200, 201, 202)):
        try:
            return self.api.request(path, method, data, user=user, expect=expect)
        except (AssertionError, OSError, ValueError):
            raise Hold("API denied or outcome unknown during " + method) from None

    def identify(self):
        cluster = self.call(NS + "/kube-system")
        require(cluster["metadata"]["uid"] == self.system_uid, "wrong cluster")

    def observe(self, resource, uids):
        obj = self.call(resource.path, expect=(200, 404))
        if obj.get("kind") == "Status" and obj.get("code") == 404:
            require(obj.get("reason") == "NotFound" and
                    obj.get("details", {}).get("name") == resource.body["metadata"]["name"],
                    "ambiguous object absence")
            return None
        check(resource, obj, uids.get(resource.kind))
        return obj["metadata"]

    def ensure(self, resource, uids, before_create):
        if resource.kind in uids:
            meta = self.observe(resource, uids)
            require(meta and not meta.get("deletionTimestamp"), "lost " + resource.kind)
            return
        if resource.kind != "Namespace":
            ns = resources(resource.body["metadata"]["namespace"])[0]
            meta = self.observe(ns, uids)
            require(meta and not meta.get("deletionTimestamp"), "lost namespace")
        # No GET-and-adopt path, even after a lost POST response.
        before_create()
        obj = self.call(resource.collection, "POST", resource.body, resource.user)
        uid = obj["metadata"]["uid"]
        check(resource, obj, uid)
        uids[resource.kind] = uid

    def inspect(self, ns, uids):
        """Block replacements and foreign storage or routes before any destructive action."""
        snapshot = {}
        for resource in resources(ns):
            meta = self.observe(resource, uids)
            if resource.kind == "Namespace" and not meta:
                return {}
            snapshot[resource.kind] = meta
            if resource.user == "router" or resource.kind == "NetworkPolicy":
                self.no_extra(resource.collection, uids.get(resource.kind))
        self.no_extra(NS + "/" + ns + "/persistentvolumeclaims", None)
        return snapshot

    def no_extra(self, collection, permitted):
        response = self.call(collection + "?limit=2")
        require(not response["metadata"].get("continue") and all(
            obj["metadata"]["uid"] == permitted for obj in response["items"]),
            "foreign claim, route or network policy")

    def delete(self, resource, meta):
        opts = {"apiVersion": "v1", "kind": "DeleteOptions", "preconditions": {
            "uid": meta["uid"], "resourceVersion": meta["resourceVersion"]}}
        self.call(resource.path, "DELETE", opts, "retire")
