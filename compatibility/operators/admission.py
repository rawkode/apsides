"""Real API-only checks, without nodes or running partner controllers."""

from cluster import until
from control_plane import control_plane
from fixtures import CLUSTER_SCOPED, PEER, custom, target
from lab import Hold, digest, require, select, verified
from pins import KUBE

API_TOOLS = {
    "etcd": "030b4b2efd1bcc9ab043080c35f7bb68551e962b23efe62e2f2713429bd9e0f2",
    "kube-apiserver": "3f676e71f2c933bc7cabb771f7c8d1c07803fcf1475affc9844587d780baee24",
}
APPLY = "application/apply-patch+yaml"
REQUEST_TIMEOUT = 30


def collection(doc, namespace):
    kind, version = doc["kind"], doc["apiVersion"]
    prefix = "/api/v1" if version == "v1" else "/apis/" + version
    if kind not in CLUSTER_SCOPED:
        prefix += "/namespaces/" + doc["metadata"].get("namespace", namespace)
    return prefix + "/" + kind.lower() + "s"


def apply(api, doc, owner, *, dry=False, expect=(200, 201)):
    md = doc["metadata"]
    path = collection(doc, md["namespace"]) + "/" + md["name"]
    preview = "&dryRun=All" if dry else ""
    return api.request(f"{path}?fieldManager={owner}&fieldValidation=Strict{preview}", "PATCH",
                       doc, expect=expect, content_type=APPLY)


def conflict(api, doc, manager, field):
    reply = apply(api, doc, manager, dry=True, expect=(409,))
    require(any(cause["reason"] == "FieldManagerConflict" and cause["field"] == field
                for cause in reply["details"]["causes"]), "wrong dry-run conflict")


def chart_checks(api, chart, case):
    api.request("/api/v1/namespaces", "POST", {"apiVersion": "v1", "kind": "Namespace",
                                              "metadata": {"name": chart}})
    # Check every rendered document. Do not register validating/mutating webhooks
    # whose Pods cannot start on this API-only cluster.
    crds = []
    for plan in case["plans"]:
        for doc in plan:
            path = collection(doc, chart)
            api.request(path + "?dryRun=All&fieldValidation=Strict", "POST", doc)
    for doc in case["plans"][0]:
        if doc["kind"] == "CustomResourceDefinition":
            path = collection(doc, chart)
            api.request(path, "POST", doc)
            crds.append(path + "/" + doc["metadata"]["name"])
    until(lambda: all(any(c["type"] == "Established" and c["status"] == "True"
                          for c in api.request(path)["status"]["conditions"]) for path in crds),
          "CRDs not established", 60)

    peer = case["peer"]
    admitted = apply(api, peer, PEER, dry=True)
    installed = apply(api, peer, PEER)
    require(admitted["data"] == installed["data"] == peer["data"], "peer mutation")
    conflict(api, {**peer, "data": {"profile": "rogue"}}, "helm", ".data.profile")
    generations = []
    for index in (0, 1, 0):
        plan = select(case["plans"][index], "Deployment", target(chart))
        deploy = {**plan, "metadata": {**plan["metadata"], "namespace": chart}}
        preview = apply(api, deploy, "helm", dry=True)
        observed = apply(api, deploy, "helm")
        require(preview["spec"] == observed["spec"], "dry-run and persisted Deployment differ")
        generations.append(observed["metadata"]["generation"])
        samples = custom(chart, case["revisions"][index])
        for sample in samples:
            requested = apply(api, sample, "samples", dry=True)
            require(requested["spec"] == apply(api, sample, "samples")["spec"], "CR admission mismatch")
    require(generations == [1, 2, 3], "stale generation or unintended extra write")
    conflict(api, {**deploy, "spec": {"replicas": 99}}, PEER, ".spec.replicas")
    invalid = samples[-1] if samples else deploy
    bad_field = {"cert-manager": "secretName", "external-secrets": "data"}.get(chart, "replicas")
    invalid = {**invalid, "spec": {**invalid["spec"], bad_field: {"unexpected": True}}}
    error = api.request(collection(invalid, chart) + "?dryRun=All&fieldValidation=Strict", "POST",
                        {**invalid, "metadata": {"name": "invalid", "namespace": chart}}, expect=(400, 422))
    require(bad_field in error["message"], "unexpected invalid schema failure")
    check = api.request(collection(peer, chart) + "/" + PEER)
    require(check == installed, "unintended peer change")
    require(api.request(collection(deploy, chart) + "/" + target(chart)) == observed,
            "conflict or invalid request changed Deployment")
    return {"status": "passed", "validatedObjects": sum(map(len, case["plans"])), "generations": generations,
            "customResources": [s["kind"] for s in samples], "invalidSchemaRejected": bad_field,
            "conflicts": [".data.profile", ".spec.replicas"], "admittedSpec": digest(preview["spec"])}


def check_api(cases):
    for command, sha in API_TOOLS.items():
        verified(command, sha)
    # Installing large CRDs can take seconds even after readyz succeeds.
    # Use the same per-request budget as the GitOps admission checks.
    with control_plane(request_timeout=REQUEST_TIMEOUT) as api:
        require(api.request("/version")["gitVersion"] == "v" + KUBE, "wrong API version")
        for chart, case in cases.items():
            case["row"]["api"] = {"status": "failed"}
            try:
                case["row"]["api"] = chart_checks(api, chart, case)
            except TimeoutError:
                # A timed-out write may already have committed. Never replay it
                # or expose the response body in the portable report.
                raise Hold(f"{chart} API request timed out after {REQUEST_TIMEOUT}s") from None
