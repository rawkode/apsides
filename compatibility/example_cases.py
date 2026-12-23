"""Drive the API layer of the generated plans on the example control planes."""

import copy
import time
from contextlib import contextmanager

from gitops import api, native


def input_path(item):
    if item["kind"] not in ("ConfigMap", "Secret"):
        raise ValueError("unsupported example input")
    return f"/api/v1/namespaces/{item['namespace']}/{item['kind'].lower()}s/{item['name']}"


def delete_input(server, endpoint):
    metadata = server.request(endpoint)["metadata"]
    server.request(endpoint, "DELETE", {"apiVersion": "v1", "kind": "DeleteOptions",
                   "preconditions": {"uid": metadata["uid"], "resourceVersion": metadata["resourceVersion"]}})


@contextmanager
def deny(server, project, item, *, creation):
    """Remove only privileges from a generated Role and wait for authorization."""
    namespace = item["namespace"]
    [role] = [r for r in project.roles if r["metadata"].get("namespace") == namespace]
    url = f'/apis/rbac.authorization.k8s.io/v1/namespaces/{namespace}/roles/{role["metadata"]["name"]}'
    plural = item["kind"].lower() + "s"
    remove = {"create"} if creation else {"get", "list", "watch"}
    rules = []
    for rule in role["rules"]:
        if (rule["apiGroups"] != [""] or rule["resources"] != [plural] or
                item["name"] not in rule.get("resourceNames", [])):
            rules.append(rule)
            continue
        rest = [name for name in rule["resourceNames"] if name != item["name"]]
        if rest:
            rules.append({**rule, "resourceNames": rest})
        kept = [verb for verb in rule["verbs"] if verb not in remove]
        if kept:
            rules.append({**rule, "resourceNames": [item["name"]], "verbs": kept})

    def set_rules(value, allowed):
        api.apply(server, url, {**role, "rules": value})
        attrs = {"namespace": namespace, "group": "", "resource": plural, "name": item["name"],
                 "verb": "create" if creation else "list"}
        probe = {"apiVersion": "authorization.k8s.io/v1", "kind": "SelfSubjectAccessReview",
                 "spec": {"resourceAttributes": attrs}}
        deadline = time.monotonic() + 30
        while server.request("/apis/authorization.k8s.io/v1/selfsubjectaccessreviews", "POST",
                             probe, user=project.name)["status"]["allowed"] != allowed:
            if time.monotonic() > deadline:
                raise RuntimeError(f"authorization did not reach {allowed} for {attrs}")
            time.sleep(.1)

    try:
        set_rules(rules, False)
        yield
    finally:
        set_rules(role["rules"], True)


def conflict(server, project, resource, path, run):
    # The test administrator takes a single field to model another writer.
    # Restore the complete original intent, including the reconciler's
    # other fields, before testing the next scenario.
    key = "apsides.dev/revision"
    desired = resource["desired"]
    revision = server.request(path)["spec"]["template"]["metadata"]["annotations"][key]

    def write(manager, patch):
        live = server.request(path)
        metadata = patch["metadata"]
        for field in ("uid", "resourceVersion"):
            metadata[field] = live["metadata"][field]
        return server.request(path + "?fieldValidation=Strict&force=true&fieldManager=" + manager,
                              "PATCH", patch, content_type="application/apply-patch+yaml")

    metadata = {k: desired["metadata"][k] for k in ("name", "namespace")}
    foreign = {"apiVersion": "apps/v1", "kind": "Deployment", "metadata": metadata,
               "spec": {"template": {"metadata": {"annotations": {key: "foreign"}}}}}
    held = write("foreign", foreign)
    try:
        run({"ownership-conflict", "field-or-version-conflict"})
        owners = [entry["manager"] for entry in held["metadata"]["managedFields"]
                  if ("f:" + key) in entry.get("fieldsV1", {}).get("f:spec", {}).get("f:template", {})
                  .get("f:metadata", {}).get("f:annotations", {})]
        if owners != ["foreign"] or server.request(path) != held:
            raise ValueError("the controller changed a competing writer's field")
    finally:
        restored = copy.deepcopy(desired)
        restored["spec"]["template"].setdefault("metadata", {}).setdefault("annotations", {})[key] = revision
        write("apsides-" + project.name, restored)


def run_cases(server, binary, project, paths, cases):
    plan = project.plan
    inputs = {item["id"]: item for item in plan.ir["inputs"]}
    reactions = {r["id"]: r for r in plan.ir["reactions"]}
    resources = {r["id"]: r for r in plan.ir["resources"]}
    passed = []
    for case in cases:
        if case["layer"] != "api":
            continue
        reaction = reactions[case["reactionId"]]
        if case["inputIds"] != reaction["inputs"]:
            raise ValueError("unexpected API test inputs")
        scenario = case["scenario"]
        target = reaction["target"]
        path = paths[target]
        before = server.request(path)

        def blocked(reasons, *, unavailable=False):
            report = native.reconcile(binary, server, project.name, plan, unavailable=unavailable)
            seen = {b["target"]: b["reason"] for b in report["blocked"]}
            if target in report["applied"] or seen.get(target) not in reasons:
                raise ValueError(f"{scenario} expected {target} to block with {reasons}, got {report}")

        if scenario == "field-conflict":
            conflict(server, project, resources[target], path, blocked)
        elif scenario == "out-of-scope-change":
            ns = before["metadata"]["namespace"]
            foreign = {"apiVersion": "v1", "kind": "ConfigMap",
                       "metadata": {"name": "outside", "namespace": ns}, "data": {"value": "unowned"}}
            api.apply(server, f"/api/v1/namespaces/{ns}/configmaps/outside", foreign, project.name, denied=True)
        elif scenario in ("credential-read-denial", "managed-read-denial", "managed-missing", "managed-unavailable"):
            managed = scenario.startswith("managed-")
            selected = [inputs[key] for key in reaction["inputs"]
                        if inputs[key]["mode"] == ("managed" if managed else "observed")]
            if not selected:
                raise ValueError(f"no applicable input for {scenario}")
            for item in selected:
                endpoint = input_path(item)
                reasons = {item["id"] + (":unavailable" if managed else ":unauthorized")}
                if scenario == "managed-unavailable":
                    blocked(reasons, unavailable=True)
                    continue
                missing = scenario == "managed-missing"
                with deny(server, project, item, creation=missing):
                    if missing:
                        delete_input(server, endpoint)
                    else:
                        server.request(endpoint, user=project.name, expect=(403,))
                    blocked(reasons)
                    if missing:
                        server.request(endpoint, expect=(404,))
        else:
            raise ValueError(f"unhandled generated API scenario: {scenario}")

        after = server.request(path)
        if scenario != "field-conflict" and after != before:
            raise ValueError(f"target changed during {scenario}")
        recovered = native.reconcile(binary, server, project.name, plan)
        if (recovered["blocked"] or sorted(recovered["applied"]) != sorted(paths) or
                server.request(path)["spec"] != before["spec"]):
            raise ValueError(f"failed to recover from {scenario}")
        passed.append({"reactionId": reaction["id"], "scenario": scenario})
    return passed
