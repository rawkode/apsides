"""Inject one additive RBAC grant into a disposable API only. Never read a Secret."""
from contextlib import contextmanager
import secrets
import time

RBAC = "rbac.authorization.k8s.io"
REVIEW = "/apis/authorization.k8s.io/v1/selfsubjectaccessreviews"


def wait_grant(api, user, attributes, expected):
    end = time.monotonic() + 15
    while time.monotonic() < end:
        status = api.request(REVIEW, "POST", {
            "kind": "SelfSubjectAccessReview", "apiVersion": "authorization.k8s.io/v1",
            "spec": {"resourceAttributes": attributes}
        }, user=user)["status"]
        if not status.get("evaluationError") and status.get("allowed") is expected:
            return
        time.sleep(.1)
    raise AssertionError("disposable RBAC grant did not converge")


@contextmanager
def overgrant(api, user, namespace, verb, resource, name=None, *, subject=None):
    """Wait for both propagation and withdrawal, including any informer lag."""
    group = RBAC if resource == "rolebindings" else ""
    prefix = f"/apis/{RBAC}/v1/namespaces/{namespace}/"
    base, _, sub = resource.partition("/")
    attrs = {"namespace": namespace, "verb": verb, "group": group, "resource": base}
    rule = {"apiGroups": [group], "resources": [resource], "verbs": [verb]}
    if name:
        rule["resourceNames"] = [name]
        attrs["name"] = name
    if sub:
        attrs["subresource"] = sub
    wait_grant(api, user, attrs, False)
    unique = "lab-access-" + secrets.token_hex(8)
    meta = {"apiVersion": RBAC + "/v1", "metadata": {"name": unique}}
    role = {**meta, "kind": "Role", "rules": [rule]}
    binding = {**meta, "kind": "RoleBinding",
               "subjects": [subject or {"kind": "User", "name": user, "apiGroup": RBAC}],
               "roleRef": {"kind": "Role", "name": unique, "apiGroup": RBAC}}
    owned = []
    try:
        for resource_type, body in (("roles", role), ("rolebindings", binding)):
            reply = api.request(prefix + resource_type, "POST", body)
            owned.append((prefix + resource_type + "/" + unique, reply["metadata"]["uid"]))
        wait_grant(api, user, attrs, True)
        yield
    finally:
        for url, uid in reversed(owned):
            api.request(url, "DELETE", {"apiVersion": "v1", "kind": "DeleteOptions",
                                        "preconditions": {"uid": uid}})
        wait_grant(api, user, attrs, False)
