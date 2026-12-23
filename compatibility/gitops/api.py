"""Exercise the exact rendered objects against an isolated Kubernetes API."""

import base64
import copy
import time
from typing import NamedTuple
from urllib.parse import quote

from . import academy, native


class Release(NamedTuple):
    name: str
    objects: list
    plan: native.Plan
    roles: list
    updated: list
    revision: native.Plan | None = None


def group_path(version):
    return ("/apis/" if "/" in version else "/api/") + version


def path(obj, mapping):
    meta = obj["metadata"]
    prefix = group_path(obj["apiVersion"])
    if mapping["namespaced"]:
        prefix += "/namespaces/" + quote(meta["namespace"], safe="")
    return f'{prefix}/{mapping["name"]}/{quote(meta["name"], safe="")}'


def discovery(api, objects):
    return discover_versions(api, {obj["apiVersion"] for obj in objects})


def discover_versions(api, versions):
    result = {}
    for version in sorted(versions):
        for resource in api.request(group_path(version))["resources"]:
            if "/" not in resource["name"] and "patch" in resource["verbs"]:
                result[(version, resource["kind"])] = resource
    return result


def apply(api, target, obj, user="lab-admin", *, denied=False):
    query = "?fieldManager=apsides-gitops-test&fieldValidation=Strict"
    return api.request(target + query + ("&dryRun=All" if denied else ""),
                       "PATCH", obj, user=user, expect=(403,) if denied else (200, 201),
                       content_type="application/apply-patch+yaml")


def establish(api, definitions, *, installed=False):
    for obj in definitions:
        name = obj["metadata"]["name"]
        target = "/apis/apiextensions.k8s.io/v1/customresourcedefinitions/" + name
        if not installed:
            apply(api, target, obj)
        deadline = time.monotonic() + 30
        while not any(c["type"] == "Established" and c["status"] == "True"
                      for c in (api.request(target).get("status", {}).get("conditions") or [])):
            if time.monotonic() > deadline:
                raise RuntimeError(f"CRD did not become ready: {name}")
            time.sleep(.1)
        # Discovery and the Established condition can precede readiness
        # of the storage backing LIST. Wait without retrying any writes.
        spec = obj["spec"]
        for version in spec["versions"]:
            if not version["served"]:
                continue
            endpoint = f'/apis/{spec["group"]}/{version["name"]}/{spec["names"]["plural"]}'
            while True:
                result = api.request(endpoint + "?limit=1", expect=(200, 404, 429, 503))
                if isinstance(result, dict) and "items" in result:
                    break
                if time.monotonic() > deadline:
                    raise RuntimeError(f"CRD storage did not become ready: {endpoint}")
                time.sleep(.1)


def wait_access(api, user, namespace, rule):
    """Wait for RBAC propagation without retrying writes as another identity."""
    attrs = {"namespace": namespace or "", "group": rule["apiGroups"][0],
             "resource": rule["resources"][0], "name": rule.get("resourceNames", [""])[0],
             "verb": "list" if "list" in rule["verbs"] else rule["verbs"][0]}
    probe = {"apiVersion": "authorization.k8s.io/v1", "kind": "SelfSubjectAccessReview",
             "spec": {"resourceAttributes": attrs}}
    deadline = time.monotonic() + 30
    while not api.request("/apis/authorization.k8s.io/v1/selfsubjectaccessreviews", "POST",
                          probe, user=user)["status"]["allowed"]:
        if time.monotonic() >= deadline:
            raise RuntimeError(f"{user} RBAC did not become ready for {attrs}")
        time.sleep(.1)


def grant(server, name, rules, *, namespace):
    group = "rbac.authorization.k8s.io"
    prefix = f"/apis/{group}/v1/"
    role = "Role" if namespace else "ClusterRole"
    base = {"apiVersion": f"{group}/v1", "metadata": {"name": name}}
    if namespace:
        prefix += f"namespaces/{namespace}/"
        base["metadata"]["namespace"] = namespace
    apply(server, prefix + role.lower() + "s/" + name, {**base, "kind": role, "rules": rules})
    apply(server, prefix + role.lower() + "bindings/" + name, {
        **base, "kind": role + "Binding",
        "roleRef": {"apiGroup": group, "kind": role, "name": name},
        "subjects": [{"apiGroup": group, "kind": "User", "name": name}],
    })
    wait_access(server, name, namespace, rules[0])


def bind_controller(api, project, *, bootstrap):
    """Install the compiler output verbatim and bind only this lab principal."""
    rbac = "rbac.authorization.k8s.io"
    ns = project.plan.ir["domain"]["controlNamespace"]
    for role in project.roles:
        name = role["metadata"]["name"]
        namespace = role["metadata"].get("namespace")
        if (namespace in (None, ns)) != bootstrap:
            continue
        base = f"/apis/{rbac}/v1"
        metadata = {"name": name}
        if namespace:
            base += "/namespaces/" + namespace
            metadata["namespace"] = namespace
        kind = role["kind"]
        if kind != ("Role" if namespace else "ClusterRole") or name != "apsides-" + project.name:
            raise ValueError("unexpected controller RBAC scope")
        apply(api, f"{base}/{kind.lower()}s/{name}", role)
        binding = {"apiVersion": rbac + "/v1", "kind": kind + "Binding", "metadata": metadata,
                   "roleRef": {"kind": kind, "name": name, "apiGroup": rbac},
                   "subjects": [{"kind": "User", "name": project.name, "apiGroup": rbac}]}
        apply(api, f"{base}/{kind.lower()}bindings/{name}", binding)
        wait_access(api, project.name, namespace, role["rules"][0])
    if not bootstrap:
        outsider = {"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": "unowned"}}
        apply(api, "/api/v1/namespaces/unowned", outsider, project.name, denied=True)


def exercise_updates(api, projects, resources, binary):
    """Use synthetic revisions to verify API effects. No images are fetched."""
    def target(obj):
        return path(obj, resources[(obj["apiVersion"], obj["kind"])])

    def revision(obj, user, desired, plan):
        key = "data" if obj["kind"] == "ConfigMap" else "spec"
        current = api.request(target(obj))
        native.apply(binary, api, user, plan, [desired])
        observed = api.request(target(obj))
        if (observed["metadata"]["uid"] != current["metadata"]["uid"] or
                observed[key] == current[key]):
            raise ValueError(f"revision was lost or replaced {target(obj)}")
        if key == "spec" and observed["metadata"]["generation"] != current["metadata"]["generation"] + 1:
            raise ValueError("expected one new generation")

    # Reconcile only the changed objects selected by the verified plan diff.
    # The Waddle release ConfigMap must precede the consuming custom resource
    # on upgrade and on rollback.
    for project in projects:
        previous = {target(o): o for o in project.objects}
        ordered = sorted(project.updated, key=lambda o: o["kind"] != "ConfigMap")
        originals = {target(o): api.request(target(o)) for o in ordered}
        for obj in ordered:
            revision(previous[target(obj)], project.name, obj, project.revision)
        if project.name == "waddle":
            record, cr = (api.request(target(o)) for o in ordered)
            check_coordinates(record, cr)
        for obj in ordered:
            prior = previous[target(obj)]
            revision(prior, project.name, prior, project.plan)
            key = "data" if prior["kind"] == "ConfigMap" else "spec"
            if api.request(target(obj))[key] != originals[target(obj)][key]:
                raise ValueError(f"rollback lost fields in {target(obj)}")


EXTENSIONS = ("AI_CHATBOT", "GITHUB", "JEV_JUDGMENTS")


def check_coordinates(release, server):
    modules = server["spec"]["extensions"]["modules"]
    if ([m["name"] for m in modules] != [key.lower().replace("_", "-") for key in EXTENSIONS] or
            [m["digest"] for m in modules] != [release["data"][f"WADDLE_NEXT_EXT_{key}_DIGEST"] for key in EXTENSIONS] or
            server["spec"]["image"]["digest"] != release["data"]["WADDLE_NEXT_SERVER_IMAGE_DIGEST"]):
        raise ValueError("Waddle release substitutions changed")


def restricted_pod(api, objects):
    """Exercise admission on a Pod, where restricted enforcement takes effect."""
    app = next(o for o in objects if o["kind"] == "Deployment" and
               o["metadata"].get("namespace") == "guardrails")
    prefix = "/api/v1/namespaces/guardrails"
    apply(api, prefix + "/serviceaccounts/default", {"apiVersion": "v1", "kind": "ServiceAccount",
          "metadata": {"name": "default", "namespace": "guardrails"}})
    pod = copy.deepcopy(app["spec"]["template"])
    pod.update({"apiVersion": "v1", "kind": "Pod"})
    pod["metadata"].update({"name": "site-check", "namespace": "guardrails"})
    url = prefix + "/pods?dryRun=All&fieldValidation=Strict"
    api.request(url, "POST", pod)
    pod["spec"]["containers"][0]["securityContext"].update(privileged=True, allowPrivilegeEscalation=True)
    rejection = api.request(url, "POST", pod, expect=(403,))
    if "violates PodSecurity" not in rejection["message"] or "privileged" not in rejection["message"]:
        raise ValueError("expected restricted admission to reject privilege")


def verify_waddle(api, objects, resources):
    release = next(obj for obj in objects if obj["kind"] == "ConfigMap"
                   and obj["metadata"]["name"] == "waddle-next-server-image")
    # This inventory also installs the operator's ClusterRole. Kubernetes
    # requires its installer to hold the delegated rights. Demonstrate the
    # extra authority with an unrelated dry-run only. The separate release
    # identity in consumer.verify must fail both attempted writes.
    endpoint = path(release, resources[("v1", "ConfigMap")])
    collection, _ = endpoint.rsplit("/", 1)
    outsider = copy.deepcopy(release)
    outsider["metadata"]["name"] = "unowned"
    api.request(collection + "?dryRun=All", "POST", outsider, user="waddle", expect=(201,))
    api.request(collection + "/unowned", expect=(404,))
    server = next(obj for obj in objects if obj["kind"] == "WaddleServer")
    check_coordinates(release, server)
    invalid = copy.deepcopy(server)
    invalid["spec"]["extensions"]["modules"][0]["digest"] = "sha256:" + "0" * 64
    rejected = api.request(path(server, resources[(server["apiVersion"], server["kind"])])
                           + "?fieldManager=apsides-gitops-test&dryRun=All", "PATCH", invalid,
                           user="waddle", expect=(422,), content_type="application/apply-patch+yaml")
    if "spec.extensions.modules[0].digest" not in rejected["message"]:
        raise ValueError("expected rejection of Waddle's placeholder digest")


def supply_path(api):
    """Exercise the sole field kept outside the Academy plan under separate RBAC."""
    secret = academy.PATH_SECRET
    name = secret["metadata"]["name"]
    namespace = secret["metadata"]["namespace"]
    user = "path-provider"
    grant(api, user, [{"apiGroups": [""], "resources": ["secrets"], "verbs": ["patch"],
                       "resourceNames": [name]}], namespace=namespace)
    base = f"/api/v1/namespaces/{namespace}/secrets/"
    other = {**secret, "metadata": {"namespace": namespace, "name": "infisical-token"}}
    apply(api, base + "infisical-token", other, user, denied=True)
    api.request(base + name, user=user, expect=(403,))
    before = api.request(base + name)
    if before.get("data"):
        raise ValueError("unexpected Secret data before path injection")
    apply(api, base + name, secret, user)
    current = api.request(base + name)
    expected = base64.b64encode(secret["stringData"]["path"].encode()).decode()
    if current["metadata"]["uid"] != before["metadata"]["uid"] or current["data"] != {"path": expected}:
        raise ValueError("external path injection failed")


def verify(api, projects, crds, binary):
    """Caller must supply the private lab server, never an ambient kubeconfig."""
    if api.request("/api/v1/nodes")["items"]:
        raise RuntimeError("network bootstrap lab requires a node-free API")
    users = [p.name for p in projects]
    objects = [obj for project in projects for obj in project.objects]
    used = {(obj["apiVersion"].split("/")[0], obj["kind"]) for obj in objects}
    crds = [d for d in crds if (d["spec"]["group"], d["spec"]["names"]["kind"]) in used]
    # No Flux controller runs here. It cannot prune a production inventory,
    # reach an external source or install a Helm chart.
    owned = {obj["metadata"]["name"] for obj in objects if obj["kind"] == "Namespace"}
    wanted = {obj["metadata"]["namespace"] for obj in objects if "namespace" in obj["metadata"]}
    wanted.update(p.plan.ir["domain"]["controlNamespace"] for p in projects)
    for name in sorted(wanted - owned - {"default", "kube-system", "kube-public"}):
        apply(api, "/api/v1/namespaces/" + name,
              {"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": name}})
    establish(api, crds)
    # A controller must create its own namespaces before an administrator
    # can bind the namespaced grants. Seeding them as admin masks ownership
    # bugs and can cause a real preflight to reject the first release.
    foundations = {"Namespace", "CustomResourceDefinition"}
    for project in projects:
        bind_controller(api, project, bootstrap=True)
        initial = [obj for obj in project.objects if obj["kind"] in foundations]
        native.apply(binary, api, project.name, project.plan, initial)
        establish(api, [o for o in initial if o["kind"] == "CustomResourceDefinition"], installed=True)
    for project in projects:
        bind_controller(api, project, bootstrap=False)
    resources = discovery(api, objects)
    evidence = {}
    if "waddle" in users:
        verify_waddle(api, objects, resources)
        evidence.update(placeholderDigest="rejected", diskPoolSchema="mayastor-operator-diskpool:v2.10.0",
                        operatorInstallerCanCreateOtherConfigMaps=True)
    targets = set()
    for project in projects:
        for resource in project.plan.ir["resources"]:
            identity = (resource["apiVersion"], resource["kind"])
            descriptor = resource.get("apiResource")
            mapping = resources[identity]
            if descriptor and (descriptor["plural"] != mapping["name"] or
                               (descriptor["scope"] == "Namespaced") != mapping["namespaced"]):
                raise ValueError(f"incorrect API mapping for {identity}")
        ordered = sorted(project.objects, key=lambda o: o["kind"] in ("RoleBinding", "ClusterRoleBinding"))
        paths = [path(obj, resources[(obj["apiVersion"], obj["kind"])]) for obj in ordered]
        if len(set(paths)) != len(paths) or targets.intersection(paths):
            raise ValueError(f"duplicate ownership in {project.name}")
        targets.update(paths)
        native.apply(binary, api, project.name, project.plan,
                     [o for o in ordered if o["kind"] not in foundations])
        if project.name == "academy":
            supply_path(api)
            evidence.update(pathProvider="named-patch-only")
        first = {target: api.request(target) for target in paths}
        native.apply(binary, api, project.name, project.plan, ordered)
        for target, prior in first.items():
            observed = api.request(target)
            for key in ("uid", "generation", "resourceVersion"):
                if observed["metadata"].get(key) != prior["metadata"].get(key):
                    raise ValueError(f"unexpected {key} change on reapply of {target}")
            if any(observed.get(key) != prior.get(key) for key in ("spec", "data")):
                raise ValueError(f"unstable API readback for {target}")
    if "guardrails" in users:
        restricted_pod(api, objects)
        evidence.update(restrictedPod="accepted", privilegedVariant="rejected")
    exercise_updates(api, projects, resources, binary)
    return {"server": api.request("/version")["gitVersion"], "strictApplyAndReadback": len(targets),
            "nativeOwnershipAndNoOp": len(targets),
            "apiUpdateAndRollback": [p.name for p in projects if p.updated],
            "controllerIdentities": users, "unownedNamespacesDenied": len(projects),
            "operatorSchemas": len(crds),
            **evidence}
