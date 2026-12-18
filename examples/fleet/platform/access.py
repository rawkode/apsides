"""Produce narrow role bindings from already enrolled namespace names."""
import argparse
import json
import re

CONTROL = "apsides-system"
PROFILE = "apsides-environment"
RBAC = "rbac.authorization.k8s.io"


def identity(name):
    return "system:serviceaccount:" + CONTROL + ":profile-" + name


def resources(targets):
    if not targets or len(targets) != len(set(targets)) or any(
            ns in {"default", CONTROL} or ns.startswith("kube-") or
            not re.fullmatch(r"[a-z]([a-z0-9-]{0,61}[a-z0-9])?", ns) for ns in targets):
        raise ValueError("expected distinct enrolled workload namespaces")
    items = []

    def grant(name, users, scope, resource, names, verbs):
        prefix = "Role" if scope else "ClusterRole"
        metadata = {"name": "apsides-profile-" + name}
        if scope:
            metadata["namespace"] = scope
        rule = {"apiGroups": [""], "resources": [resource], "resourceNames": names, "verbs": verbs}
        items.append({"apiVersion": RBAC + "/v1", "kind": prefix, "metadata": metadata, "rules": [rule]})
        items.append({"apiVersion": RBAC + "/v1", "kind": prefix + "Binding", "metadata": metadata,
                      "roleRef": {"apiGroup": RBAC, "kind": prefix, "name": metadata["name"]},
                      "subjects": [{"kind": "ServiceAccount", "name": "profile-" + user,
                                    "namespace": CONTROL} for user in users]})

    # No create, delete, patch, Secrets or Nodes. Bootstrap and epoch
    # publication are separate operations with no grants in this set.
    for user in ("reader", "publisher", "telemetry", "verifier"):
        items.append({"kind": "ServiceAccount", "apiVersion": "v1", "automountServiceAccountToken": False,
                      "metadata": {"name": "profile-" + user, "namespace": CONTROL}})
    grant("identity", ["reader", "publisher", "verifier"], None, "namespaces", ["kube-system"], ["get"])
    grant("workloads", ["publisher", "verifier"], None, "namespaces", sorted(targets), ["get"])
    grant("source", ["reader", "publisher", "verifier"], CONTROL, "configmaps", [PROFILE], ["get"])
    grant("telemetry", ["telemetry"], CONTROL, "configmaps", [PROFILE], ["get", "update"])
    for ns in targets:
        grant("publish", ["publisher"], ns, "configmaps", [PROFILE], ["get", "update"])
        grant("verify", ["verifier"], ns, "configmaps", [PROFILE], ["get"])
    return {"apiVersion": "v1", "kind": "List", "items": items}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("namespaces", nargs="+")
    print(json.dumps(resources(parser.parse_args().namespaces), indent=2))
