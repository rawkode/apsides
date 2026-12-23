"""Rehearse two actual Tartan GitOps builds and the generated config rotation."""

import json

from control_plane import control_plane
from flux_local.controllers import rule

from . import api, reconcile
from .consumer import GROUP, NAMESPACE, grant

APP = "tartan"
USER = "lab-kustomize-controller"
KINDS = {"Namespace", "ConfigMap", "PersistentVolumeClaim", "Service", "Deployment", "ExternalSecret", "HTTPRoute"}


def config_name(objects):
    [config] = [obj for obj in objects if obj["kind"] == "ConfigMap"]
    name = config["metadata"]["name"]
    if not name.startswith("tartan-config-") or set(config["data"]) != {"forge.cue"}:
        raise ValueError("unexpected Tartan configuration")
    [deploy] = [obj for obj in objects if obj["kind"] == "Deployment"]
    pod = deploy["spec"]["template"]["spec"]
    if [v["configMap"]["name"] for v in pod["volumes"] if "configMap" in v] != [name]:
        raise ValueError("Deployment does not use the published configuration")
    return name


def access(server, configs):
    # Pre-enrol the namespace so the Role can exist before the first apply.
    # Only these two generated ConfigMaps may be deleted by the controller.
    api.apply(server, "/api/v1/namespaces/" + APP, {
        "apiVersion": "v1", "kind": "Namespace", "metadata": {"name": APP}})
    grant(server, USER, [{**rule("", ["namespaces"], ["get", "patch"]), "resourceNames": [APP]}],
          namespace=None)
    rules = [{**rule("", ["configmaps"], ["get", "create", "patch", "delete"]),
              "resourceNames": sorted(configs)}]
    for group, resource, name in (("", "services", APP), ("", "persistentvolumeclaims", "tartan-data"),
                                  ("apps", "deployments", APP), ("external-secrets.io", "externalsecrets", APP),
                                  ("gateway.networking.k8s.io", "httproutes", APP)):
        rules.append({**rule(group, [resource], ["get", "create", "patch"]), "resourceNames": [name]})
    grant(server, USER, rules, namespace=APP)
    base = f"/api/v1/namespaces/{APP}/"
    for resource in ("configmaps/other", "persistentvolumeclaims/tartan-data"):
        server.request(base + resource + "?dryRun=All", "DELETE", user=USER, expect=(403,))
    server.request(base + "secrets/tartan", user=USER, expect=(403,))


def includes(actual, desired):
    """Allow server-defaulted fields. Never drop a declared field or reorder a list."""
    if isinstance(desired, dict):
        return isinstance(actual, dict) and all(
            k in actual and includes(actual[k], value) for k, value in desired.items())
    if isinstance(desired, list):
        return isinstance(actual, list) and len(actual) == len(desired) and all(
            includes(a, b) for a, b in zip(actual, desired))
    return type(actual) is type(desired) and actual == desired


def readback(server, objects, sync, resources, configs):
    expected = []
    uids = {}
    for obj in objects:
        group, _, version = obj["apiVersion"].rpartition("/")
        meta, kind = obj["metadata"], obj["kind"]
        name, namespace = meta["name"], meta.get("namespace", "")
        expected.append((f"{namespace}_{name}_{group}_{kind}", version))
        target = api.path(obj, resources[(obj["apiVersion"], kind)])
        live = server.request(target, expect=(200, 404))
        if not isinstance(live, dict) or "metadata" not in live:
            return None
        current = live["metadata"]
        owner = {GROUP + "/name": APP, GROUP + "/namespace": NAMESPACE}
        if (current.get("deletionTimestamp") or not includes(current.get("labels"), owner)
                or not includes(live, obj)):
            raise ValueError(f"Flux readback mismatch for {kind}/{name}")
        uids[kind] = current["uid"]
        if kind == "Deployment":
            generation = current["generation"]
    if set(uids) != KINDS or len(objects) != len(KINDS):
        raise ValueError("incomplete Tartan release")
    entries = sync["status"].get("inventory", {}).get("entries", [])
    if sorted((e["id"], e["v"]) for e in entries) != sorted(expected):
        raise ValueError("unexpected Tartan inventory")
    [retired] = configs - {config_name(objects)}
    old = server.request(f"/api/v1/namespaces/{APP}/configmaps/{retired}", expect=(200, 404))
    if old.get("code") != 404 or old.get("reason") != "NotFound":
        return None
    return uids, generation


def exercise(cache, directory, address, repo, definitions, published):
    """Local Flux owner for the published root. No simulated rollout or PVC status."""
    configs = {config_name(release.objects) for release in published}
    if len(configs) != 2:
        raise ValueError("expected two distinct generated config names")
    source = {"apiVersion": reconcile.SOURCE + "/v1", "kind": "OCIRepository",
              "metadata": {"namespace": NAMESPACE, "name": APP},
              "spec": {"interval": "5m", "ref": {"tag": "latest"}}}
    sync = {"apiVersion": GROUP + "/v1", "kind": "Kustomization",
            "metadata": {"namespace": NAMESPACE, "name": APP},
            "spec": {"interval": "5m", "path": "./", "prune": True, "wait": False,
                     "sourceRef": {"kind": "OCIRepository", "name": APP}}}
    users = ["lab-" + name for name in reconcile.NAMES]
    with control_plane(users=users, request_timeout=30) as server:
        reconcile.prepare(server, cache, APP, APP)
        api.establish(server, [d for d in definitions if d["metadata"]["name"] in {
            "externalsecrets.external-secrets.io", "httproutes.gateway.networking.k8s.io"}])
        access(server, configs)
        resources = api.discovery(server, published[0].objects)

        def observe(server, objects, revision):
            applied = reconcile.current(server, revision, APP, APP)
            return readback(server, objects, applied, resources, configs) if applied else None

        stable, generation, seen = None, 0, set()
        for step, release, result in reconcile.revisions(
                server, directory / "tartan-controllers", address, repo, source, sync, published, observe):
            uids, observed = result
            config = uids.pop("ConfigMap")
            if (stable is not None and uids != stable) or observed != generation + 1 or config in seen:
                raise ValueError("Tartan replaced a stable object, retained old config or lost a rollout")
            stable, generation = uids, observed
            seen.add(config)
            print(json.dumps({"tartanReconcile": step, "digest": release.digest,
                              "objects": len(release.objects), "deploymentGeneration": generation}), flush=True)
