"""Generate fail-closed admission registration for explicitly enrolled namespaces."""
import argparse
import base64
import json
from pathlib import Path
from urllib.parse import urlsplit

from access import CONTROL, PROFILE, identity, resources


def registration(endpoint, ca, namespaces):
    url = urlsplit(endpoint)
    if (url.scheme != "https" or url.path != "/validate" or not url.hostname or
            url.username or url.password or url.query or url.fragment or not ca):
        raise ValueError("use the exact protected HTTPS endpoint and CA file")
    resources(namespaces)  # Same namespace rules as profile read access.
    if len(namespaces) > 128:
        raise ValueError("one profile cohort per installation")
    client = {"url": endpoint, "caBundle": base64.b64encode(ca).decode("ascii")}

    def webhook(name, subjects, rules, condition):
        return {"name": name + ".profiles.apsides.dev", "admissionReviewVersions": ["v1"],
                "sideEffects": "None", "failurePolicy": "Fail", "matchPolicy": "Exact",
                "clientConfig": client, "timeoutSeconds": 6, "rules": rules,
                "namespaceSelector": {"matchExpressions": [{
                    "key": "kubernetes.io/metadata.name", "operator": "In", "values": sorted(subjects)}]},
                "matchConditions": [{"name": "protected-operation", "expression": condition}]}

    def rule(group, kinds):
        return {"apiGroups": [group], "apiVersions": ["v1"], "resources": kinds,
                "operations": ["CREATE", "UPDATE", "DELETE"], "scope": "Namespaced"}

    return {"apiVersion": "admissionregistration.k8s.io/v1", "kind": "ValidatingWebhookConfiguration",
            "metadata": {"name": "apsides-profile-epoch"}, "webhooks": [
                webhook("writer", namespaces, [rule("", ["configmaps", "services"]),
                        rule("apps", ["deployments", "deployments/scale"])],
                        "request.resource.resource != 'configmaps' || "
                        f"(request.name != '{PROFILE}' && !(request.name == 'kube-root-ca.crt' && "
                        "request.userInfo.username == 'system:serviceaccount:kube-system:root-ca-cert-publisher'))"),
                webhook("publication", [CONTROL], [rule("", ["configmaps"])],
                        f"request.userInfo.username == '{identity('cutover')}'") ]}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--url", required=True)
    parser.add_argument("--ca", required=True, type=Path)
    parser.add_argument("namespaces", nargs="+")
    args = parser.parse_args()
    print(json.dumps(registration(args.url, args.ca.read_bytes(), args.namespaces), indent=2))
