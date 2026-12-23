"""Rehearse two actual Tartan GitOps builds and the generated config rotation."""

import json

from control_plane import control_plane
from flux_local.controllers import rule

from . import academy, api, native, reconcile, sources
from .consumer import GROUP, NAMESPACE

APP = "tartan"
USER = "lab-kustomize-controller"
TARGET = academy.NAMESPACE
# Fixed, reviewed identities for the stateful engine, collector and gateway.
RESOURCES = {
    ("", "serviceaccounts"): ["tartan-collector"],
    ("", "services"): [APP, "tartan-collector", "tartan-engine", "tartan-engine-metrics", "tartan-metrics"],
    ("apps", "deployments"): [APP, "tartan-collector"],
    ("apps", "statefulsets"): ["tartan-engine"],
    ("policy", "poddisruptionbudgets"): ["tartan-engine"],
    ("external-secrets.io", "externalsecrets"): [APP],
    ("gateway.networking.k8s.io", "httproutes"): [APP, "tartan-old-address"],
    ("networking.k8s.io", "networkpolicies"): ["tartan-collector", "tartan-engine"],
}


def config_name(objects):
    [config] = [obj for obj in objects if obj["kind"] == "ConfigMap"
                and obj["metadata"]["name"].startswith("tartan-config-")]
    name = config["metadata"]["name"]
    if set(config["data"]) != {"forge.cue"}:
        raise ValueError("unexpected Tartan configuration")
    [deploy] = [obj for obj in objects if native.identity(obj) == ("apps/v1", "Deployment", TARGET, APP)]
    pod = deploy["spec"]["template"]["spec"]
    if [v["configMap"]["name"] for v in pod["volumes"] if "configMap" in v] != [name]:
        raise ValueError("Deployment does not use the published configuration")
    return name


def access(server, configs, stable):
    # Pre-enrol the namespace so the Role can exist before the first apply.
    # Only these two generated ConfigMaps may be deleted by the controller.
    api.apply(server, "/api/v1/namespaces/" + TARGET, {
        "apiVersion": "v1", "kind": "Namespace", "metadata": {"name": TARGET}})
    api.grant(server, USER, [{**rule("", ["namespaces"], ["get", "patch"]), "resourceNames": [TARGET]}],
              namespace=None)
    # When a named apply creates an object Kubernetes authorizes both the
    # patch and the create. A normal collection POST has no resource name.
    verbs = ["get", "patch", "create"]
    rules = [{**rule("", ["configmaps"], [*verbs, "delete"]), "resourceNames": sorted(configs)}]
    for (group, resource), names in {**RESOURCES, ("", "configmaps"): sorted(stable)}.items():
        rules.append({**rule(group, [resource], verbs), "resourceNames": names})
    api.grant(server, USER, rules, namespace=TARGET)
    base = f"/api/v1/namespaces/{TARGET}/"
    other = {"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"namespace": TARGET, "name": "other"}}
    api.apply(server, base + "configmaps/other", other, USER, denied=True)
    server.request(base + "configmaps?dryRun=All", "POST", other, user=USER, expect=(403,))
    for name in ("other", *stable):
        server.request(base + "configmaps/" + name + "?dryRun=All", "DELETE", user=USER, expect=(403,))
    server.request(f"/apis/apps/v1/namespaces/{TARGET}/statefulsets/tartan-engine?dryRun=All",
                   "DELETE", user=USER, expect=(403,))
    server.request(base + "secrets/tartan", user=USER, expect=(403,))


def readback(server, objects, sync, resources, configs):
    observed = reconcile.inventory(server, objects, sync, resources, APP)
    if observed is None:
        return None
    name = config_name(objects)
    [retired] = configs - {name}
    old = server.request(f"/api/v1/namespaces/{TARGET}/configmaps/{retired}", expect=(200, 404))
    if old.get("code") != 404 or old.get("reason") != "NotFound":
        return None
    config = observed.pop(("v1", "ConfigMap", TARGET, name))["uid"]
    generation = observed[("apps/v1", "Deployment", TARGET, APP)]["generation"]
    for kind, companion in (("StatefulSet", "tartan-engine"), ("Deployment", "tartan-collector")):
        if observed[("apps/v1", kind, TARGET, companion)]["generation"] != 1:
            raise ValueError("unexpected rollout of a companion workload")
    return {key: value["uid"] for key, value in observed.items()}, generation, config


def exercise(cache, directory, address, repo, definitions, published):
    """Local Flux owner for the published root. No simulated rollout or PVC status."""
    base, head, rotation = published
    initial, current, rotated = (config_name(release.objects) for release in published)
    if initial != current or current == rotated:
        raise ValueError("only the configuration fixture may rotate the ConfigMap")
    configs = {current, rotated}
    stable = set()
    commit = sources.PROJECTS["academy"][1]
    for release, sha in ((base, sources.TARTAN_BASE), (head, commit), (rotation, commit)):
        [app] = [o for o in release.objects if native.identity(o) == ("apps/v1", "Deployment", TARGET, APP)]
        academy.check_release(app, academy.IMAGE + ":" + sha, sha)
        stable.update(o["metadata"]["name"] for o in release.objects if o["kind"] == "ConfigMap")
        if len(release.objects) != academy.TARTAN_OBJECTS:
            raise ValueError("incomplete Tartan release")
    stable -= configs
    if len(stable) != 5:
        raise ValueError("expected five stable ConfigMaps")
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
        access(server, configs, stable)
        resources = api.discovery(server, published[0].objects)

        def observe(server, objects, revision):
            applied = reconcile.current(server, revision, APP, APP)
            return readback(server, objects, applied, resources, configs) if applied else None

        prior, generation, last_config, seen = None, 0, None, set()
        for step, release, result in reconcile.revisions(
                server, directory / "tartan-controllers", address, repo, source, sync, (base, head), observe,
                rotation=rotation):
            uids, observed, config = result
            if (prior is not None and uids != prior) or observed != generation + 1:
                raise ValueError("Tartan replaced a stable object or lost a rollout")
            if step in ("rotate", "restore"):
                if config in seen:
                    raise ValueError("configuration rotation must create a new ConfigMap")
            elif last_config is not None and config != last_config:
                raise ValueError("image promotion or rollback replaced the ConfigMap")
            prior, generation, last_config = uids, observed, config
            seen.add(config)
            print(json.dumps({"tartanReconcile": step, "digest": release.digest,
                              "objects": len(release.objects), "deploymentGeneration": generation}), flush=True)
