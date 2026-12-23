"""Exercise the exact rendered objects against an isolated Kubernetes API."""

import copy
import time
from urllib.parse import quote


def group_path(version):
    return ("/apis/" if "/" in version else "/api/") + version


def path(obj, mapping):
    meta = obj["metadata"]
    prefix = group_path(obj["apiVersion"])
    if mapping["namespaced"]:
        prefix += "/namespaces/" + quote(meta["namespace"], safe="")
    return f'{prefix}/{mapping["name"]}/{quote(meta["name"], safe="")}'


def discovery(api, objects):
    result = {}
    for version in sorted({obj["apiVersion"] for obj in objects}):
        for resource in api.request(group_path(version))["resources"]:
            if "/" not in resource["name"] and "patch" in resource["verbs"]:
                result[(version, resource["kind"])] = resource
    return result


def apply(api, target, obj):
    return api.request(target + "?fieldManager=apsides-gitops-test&fieldValidation=Strict",
                       "PATCH", obj, content_type="application/apply-patch+yaml")


def establish(api, definitions):
    for obj in definitions:
        name = obj["metadata"]["name"]
        target = "/apis/apiextensions.k8s.io/v1/customresourcedefinitions/" + name
        apply(api, target, obj)
        deadline = time.monotonic() + 30
        while not any(c["type"] == "Established" and c["status"] == "True"
                      for c in (api.request(target).get("status", {}).get("conditions") or [])):
            if time.monotonic() > deadline:
                raise RuntimeError(f"CRD did not become ready: {name}")
            time.sleep(.1)


def verify(api, projects, crds):
    """Caller must supply the private lab server, never an ambient kubeconfig."""
    objects = [obj for items, _ in projects for obj in items]
    # No Flux controller runs here. It cannot prune a production inventory,
    # reach an external source or install a Helm chart.
    namespaces = [obj for obj in objects if obj["kind"] == "Namespace"]
    declared = {obj["metadata"]["name"] for obj in namespaces}
    wanted = {obj["metadata"]["namespace"] for obj in objects if "namespace" in obj["metadata"]}
    for name in sorted(wanted - declared - {"default", "kube-system", "kube-public"}):
        apply(api, "/api/v1/namespaces/" + name,
              {"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": name}})
    for obj in namespaces:
        apply(api, "/api/v1/namespaces/" + obj["metadata"]["name"], obj)
    establish(api, crds + [obj for obj in objects if obj["kind"] == "CustomResourceDefinition"])
    resources = discovery(api, objects)
    release = next(obj["data"] for obj in objects if obj["kind"] == "ConfigMap"
                   and obj["metadata"]["name"] == "waddle-next-server-image")
    server = next(obj for obj in objects if obj["kind"] == "WaddleServer")
    modules = server["spec"]["extensions"]["modules"]
    if ([m["digest"] for m in modules] != [release[f"WADDLE_NEXT_EXT_{key}_DIGEST"] for key in
                                          ("AI_CHATBOT", "GITHUB", "JEV_JUDGMENTS")] or
            server["spec"]["image"]["digest"] != release["WADDLE_NEXT_SERVER_IMAGE_DIGEST"]):
        raise ValueError("Waddle release substitutions changed")
    invalid = copy.deepcopy(server)
    invalid["spec"]["extensions"]["modules"][0]["digest"] = "sha256:" + "0" * 64
    rejected = api.request(path(server, resources[(server["apiVersion"], server["kind"])])
                           + "?fieldManager=apsides-gitops-test&dryRun=All", "PATCH", invalid,
                           expect=(422,), content_type="application/apply-patch+yaml")
    if "spec.extensions.modules[0].digest" not in rejected["message"]:
        raise ValueError("expected rejection of Waddle's placeholder digest")
    targets = set()
    for items, ir in projects:
        for resource in ir["resources"]:
            identity = (resource["apiVersion"], resource["kind"])
            descriptor = resource.get("apiResource")
            mapping = resources[identity]
            if descriptor and (descriptor["plural"] != mapping["name"] or
                               (descriptor["scope"] == "Namespaced") != mapping["namespaced"]):
                raise ValueError(f"incorrect API mapping for {identity}")
        for obj in items:
            mapping = resources[(obj["apiVersion"], obj["kind"])]
            target = path(obj, mapping)
            if target in targets:
                raise ValueError(f"two owners at {target}")
            targets.add(target)
            first = apply(api, target, obj)
            again = apply(api, target, obj)
            observed = api.request(target)
            if any(v["metadata"]["uid"] != first["metadata"]["uid"] or
                   v["metadata"].get("generation") != first["metadata"].get("generation") or
                   v.get("spec") != first.get("spec") or v.get("data") != first.get("data")
                   for v in [again, observed]):
                raise ValueError(f"unstable API readback for {target}")
    return {"server": api.request("/version")["gitVersion"], "strictApplyAndReadback": len(targets),
            "operatorSchemas": len(crds) - 1, "diskPoolContract": "node and disks",
            "placeholderDigest": "rejected"}
