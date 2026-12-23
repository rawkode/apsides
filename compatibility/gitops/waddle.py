"""Verify that a release ConfigMap alone triggers the Waddle Next consumer."""
from copy import deepcopy
import json

from control_plane import control_plane
from flux_local.controllers import rule

from . import api, native, reconcile
from .consumer import GROUP, NAMESPACE, OWNER, RELEASE

APP = "waddle-next"
REPO = "apsides-lab/waddle-bootstrap"
SERVER = ("waddle.social/v1alpha1", "WaddleServer", APP, "waddle")
USER = "lab-kustomize-controller"


def consumer(original):
    """Only the external operators and node-dependent health checks are absent."""
    sync = deepcopy(original)
    spec = sync["spec"]
    dependencies = [{"name": reconcile.OWNER}]
    if (spec["sourceRef"] != {"kind": "OCIRepository", "name": "bootstrap"}
            or spec["path"] != "./waddle-next" or not spec["wait"] or not spec["prune"]
            or spec["postBuild"] != {"substituteFrom": [{"kind": "ConfigMap", "name": RELEASE}]}
            or dependencies[0] not in spec["dependsOn"] or not spec["healthChecks"]):
        raise ValueError("unexpected Waddle Next consumer")
    spec.update(wait=False, dependsOn=dependencies)
    del spec["healthChecks"]
    return sync


def access(server, definitions, objects):
    used = {(obj["apiVersion"].partition("/")[0], obj["kind"]) for obj in objects}
    api.establish(server, [d for d in definitions if (d["spec"]["group"], d["spec"]["names"]["kind"]) in used])
    resources = api.discovery(server, objects)
    # Pre-create the one namespace so Flux can use a namespaced Role.
    api.apply(server, "/api/v1/namespaces/" + APP, {
        "apiVersion": "v1", "kind": "Namespace", "metadata": {"name": APP}})
    api.grant(server, USER, [{**rule("", ["namespaces"], ["get", "patch"]), "resourceNames": [APP]}],
          namespace=None)
    rules = []
    for version, kind, namespace, name in map(native.identity, objects):
        if (version, kind, namespace, name) == ("v1", "Namespace", None, APP):
            continue
        resource = resources[(version, kind)]
        if not resource["namespaced"] or namespace != APP or kind == "Secret":
            raise ValueError("unexpected Waddle Next authority")
        group = version.rpartition("/")[0]
        rules.append({**rule(group, [resource["name"]], ["get", "create", "patch"]), "resourceNames": [name]})
    api.grant(server, USER, rules, namespace=APP)
    server.request(f"/api/v1/namespaces/{APP}/secrets", user=USER, expect=(403,))
    server.request(f"/api/v1/namespaces/{APP}/configmaps/other?dryRun=All", "DELETE", user=USER, expect=(403,))
    return resources


def exercise(cache, directory, address, repo, project, published, definitions, bootstrap):
    base = {native.identity(obj): obj for obj in project.objects}
    candidate = base | {native.identity(obj): obj for obj in project.updated}
    source = deepcopy(base[(reconcile.SOURCE + "/v1", "OCIRepository", NAMESPACE, RELEASE)])
    sync = base[(GROUP + "/v1", "Kustomization", NAMESPACE, reconcile.OWNER)]
    if (source["spec"] != {"url": "oci://ghcr.io/" + repo, "interval": "5m", "ref": {"tag": "latest"}}
            or sync["spec"]["sourceRef"] != {"kind": "OCIRepository", "name": RELEASE}
            or sync["spec"]["path"] != "./" or not sync["spec"]["prune"] or not sync["spec"]["wait"]):
        raise ValueError("Waddle's image release chain changed")
    app = consumer(base[(GROUP + "/v1", "Kustomization", NAMESPACE, OWNER)])
    keys = [native.identity(o) for o in bootstrap.objects]
    if (len(keys) != 21 or len(set(keys)) != 21 or
            [key for key in keys if base[key] != candidate[key]] != [SERVER]):
        raise ValueError("Waddle Next promotion must change only the server")
    config = ("v1", "ConfigMap", NAMESPACE, RELEASE)
    revisions = {release.digest: inventory for release, inventory in zip(published, (base, candidate), strict=True)}
    if len(revisions) != 2 or any([revisions[r.digest][config]] != r.objects for r in published):
        raise ValueError("unexpected published release")

    def observe(server, objects, revision):
        [expected] = objects
        uid = reconcile.converged(server, expected, revision)
        if not uid:
            return None
        current = reconcile.current(server, "latest@" + bootstrap.digest, "bootstrap", OWNER)
        if not current:
            return None
        # The bootstrap digest never changes. Require a fresh read of the
        # server spec so a previous Ready condition cannot pass this step.
        desired = revisions[revision.removeprefix("latest@")]
        data = server.request(api.path(desired[SERVER], resources[SERVER[:2]]), expect=(200, 404))
        if not reconcile.includes(data, desired[SERVER]):
            return None
        observed = reconcile.inventory(server, [desired[key] for key in keys], current, resources, OWNER)
        if observed is None:
            return None
        return uid, {key: meta["uid"] for key, meta in observed.items()}, observed[SERVER]["generation"]

    users = ["lab-" + name for name in reconcile.NAMES]
    with control_plane(users=users, request_timeout=30) as server:
        reconcile.prepare(server, cache, RELEASE, reconcile.OWNER, config_write=True,
                          extra_sources=["bootstrap"], extra_syncs=[OWNER])
        # Waddle ships both CRDs in its operator inventory. They are not
        # part of the separately downloaded platform API catalog.
        operator = [obj for obj in project.objects if obj["kind"] == "CustomResourceDefinition"]
        if {d["metadata"]["name"] for d in operator} != {"waddleservers.waddle.social", "waddletenants.waddle.social"}:
            raise ValueError("unexpected Waddle operator CRDs")
        resources = access(server, definitions + operator, [base[key] for key in keys])
        api.apply(server, reconcile.REPOSITORIES + "bootstrap", {
            "apiVersion": reconcile.SOURCE + "/v1", "kind": "OCIRepository",
            "metadata": {"namespace": NAMESPACE, "name": "bootstrap"},
            "spec": {"url": f"oci://{address}/{REPO}", "insecure": True, "interval": "10m",
                     "ref": {"tag": "latest"}}})
        # Submit the consumer once. Do not request a manual reconcile on
        # promotion or rollback. The watched ConfigMap must drive the change.
        api.apply(server, reconcile.SYNCS + OWNER, app)
        previous = None
        for step, release, observed in reconcile.revisions(server, directory / "controllers", address, repo,
                                                           source, sync, published, observe):
            if previous and (observed[:2] != previous[:2] or observed[2] != previous[2] + 1):
                raise ValueError("Flux replaced a Waddle object or missed a server generation")
            previous = observed
            print(json.dumps({"fluxReconcile": step, "digest": release.digest, "objects": 1,
                              "consumerObjects": len(keys), "serverGeneration": observed[2]}), flush=True)
