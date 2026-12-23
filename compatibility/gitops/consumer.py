"""Replay Flux's post-build substitutions using only the recovered OCI payload."""
import copy
import json
from pathlib import Path
import subprocess
import tempfile

from . import api, native, oci, sources
from .publication import canonical

NAMESPACE = "flux-system"
RELEASE = "waddle-next-server-image"
OWNER = "infra-waddle-next"
GROUP = "kustomize.toolkit.fluxcd.io"
CONFIG = f"/api/v1/namespaces/{NAMESPACE}/configmaps/{RELEASE}"


def grant(server, name, rules, *, namespace=NAMESPACE):
    group = "rbac.authorization.k8s.io"
    prefix = f"/apis/{group}/v1/"
    role = "Role" if namespace else "ClusterRole"
    base = {"apiVersion": f"{group}/v1", "metadata": {"name": name}}
    if namespace:
        prefix += f"namespaces/{namespace}/"
        base["metadata"]["namespace"] = namespace
    api.apply(server, prefix + role.lower() + "s/" + name, {**base, "kind": role, "rules": rules})
    api.apply(server, prefix + role.lower() + "bindings/" + name, {
        **base, "kind": role + "Binding",
        "roleRef": {"apiGroup": group, "kind": role, "name": name},
        "subjects": [{"apiGroup": group, "kind": "User", "name": name}],
    })
    api.wait_access(server, name, namespace, rules[0])


def verify(server, cache, root, definitions, project, bundle, releases):
    """Keep the publisher and consumer separate from the native controller lab."""
    [crd] = [d for d in definitions if d["metadata"]["name"] == "kustomizations." + GROUP]
    api.establish(server, [crd])
    api.apply(server, "/api/v1/namespaces/" + NAMESPACE, {
        "apiVersion": "v1", "kind": "Namespace", "metadata": {"name": NAMESPACE}})
    base = {native.identity(obj): obj for obj in project.objects}
    candidate = base | {native.identity(obj): obj for obj in project.updated}
    identity = ("v1", "ConfigMap", NAMESPACE, RELEASE)
    owner = base[(GROUP + "/v1", "Kustomization", NAMESPACE, OWNER)]
    if (owner["spec"]["path"] != "./waddle-next" or
            owner["spec"]["postBuild"]["substituteFrom"] != [{"kind": "ConfigMap", "name": RELEASE}]):
        raise ValueError("unexpected Waddle Flux source")
    api.apply(server, f"/apis/{GROUP}/v1/namespaces/{NAMESPACE}/kustomizations/{OWNER}", owner)
    config = {"apiGroups": [""], "resources": ["configmaps"], "resourceNames": [RELEASE]}
    # Bind just the generated release Role. This principal must not inherit
    # the wider privileges required by the operator's ClusterRole installer.
    for version in (1, 2):
        roles = json.loads((root / f"waddle-next-release-{version}/rbac.json").read_bytes())["items"]
        if any(item["kind"] != "Role" for item in roles):
            raise ValueError("a release publisher cannot require cluster-wide authority")
        [role] = [item for item in roles if item["metadata"]["namespace"] == NAMESPACE]
        if role["rules"] != [{**config, "verbs": ["create", "list", "patch"]}]:
            raise ValueError("unexpected release publisher permissions")
    grant(server, "publisher", role["rules"])
    grant(server, "consumer", [{**config, "verbs": ["get"]}, {
        "apiGroups": [GROUP], "resources": ["kustomizations"], "resourceNames": [OWNER], "verbs": ["get"]}])
    kubeconfig = server.kubeconfig("consumer")
    directory = root / "waddle/infrastructure/waddle.cloud/gitops/waddle-next"
    expected_ids = [native.identity(o) for o in sources.documents(bundle["waddle-next"])]
    if len(set(expected_ids)) != 21:
        raise ValueError("unexpected Waddle Next inventory")
    first, second = releases
    other = {**first, "metadata": {"name": "unrelated", "namespace": NAMESPACE}}
    server.request(CONFIG.rsplit("/", 1)[0] + "?dryRun=All", "POST", first, user="publisher", expect=(403,))
    api.apply(server, CONFIG.replace(RELEASE, "unrelated"), other, "publisher", denied=True)
    with tempfile.TemporaryDirectory(prefix="aps-consumer-") as path:
        flux = oci.tool(cache, Path(path), "flux")
        for step, release, inventory in (("initial", first, base), ("promote", second, candidate),
                                         ("rollback", first, base)):
            if release != inventory[identity]:
                raise ValueError("the pulled release differs from the desired ConfigMap")
            api.apply(server, CONFIG, release, "publisher")
            api.apply(server, CONFIG, release, "consumer", denied=True)
            server.request(CONFIG, user="publisher", expect=(403,))
            result = subprocess.check_output(
                [flux, "build", "kustomization", OWNER, "--namespace", NAMESPACE,
                 "--path", directory, "--strict-substitute", "--kubeconfig", kubeconfig],
                env={"HOME": path, "KUBECONFIG": str(kubeconfig)}, timeout=120, text=True)
            actual = sources.documents(result)
            expected = [copy.deepcopy(inventory[key]) for key in expected_ids]
            for obj in expected:
                # Flux adds exactly this tracking pair. Compare every other
                # label, annotation, spec field and list entry without edits.
                obj["metadata"].setdefault("labels", {}).update({
                    GROUP + "/name": OWNER, GROUP + "/namespace": NAMESPACE})
            if canonical(actual) != canonical(expected):
                raise ValueError(f"Flux and Apsides differ during {step}")
            print(json.dumps({"fluxConsumer": step, "objects": len(actual)}), flush=True)
