"""Adapt the locked Flux staging release to the two approved Podinfo targets."""
import json

from contracts import flux_config_digest
from demo import canonical, digest
from endpoint import PODINFO as IMAGE, PODINFO_CHART_COMMAND, expected, workload
from git_owner import IMAGE as CHART_IMAGE
from lab import require, select
from pins import FLUX, OFFLINE, PODINFO
from staging import EU, US, objects
from .reconcile import chart_files, localize
from .review import APP, sync_spec

SOURCE = {"repository": "fluxcd/flux2-kustomize-helm-example", "revision": FLUX, "path": "apps/staging",
          "lockDigest": "sha256:" + OFFLINE["flux.tar.gz"][1]}
SITES = {EU: ("nginx-internal", "europe"), US: ("gateway-us", "america")}


def gateway(site, entry):
    required, gateway_name = SITES[site]
    target, route = entry["input"], entry["route"]
    require(entry["stage"] == "staging" and target["clusterBinding"] == target["id"] == site
            and route["namespace"] == target["namespace"] == "shop-staging"
            and route["service"] == target["application"] == "shop" and route["port"] == 80
            and target["ingressClass"] == route["ingressClass"] == required
            and target["tlsProfile"] == route["tlsProfile"] == "staging"
            and target["hostname"] == route["hostname"] and target["image"] == IMAGE, "wrong staging binding")
    expected(site, route["hostname"])
    # Explicit test mapping. IngressClass names are not Gateway identities.
    return {"name": gateway_name, "namespace": "network-system", "sectionName": "https"}


def build(tools, site, entry, approved):
    parent = gateway(site, entry)
    host = entry["route"]["hostname"]
    replicas, settings, _ = workload(approved["Deployment"], site, host)
    require(entry["input"]["replicas"] == replicas
            and approved["Service"]["spec"]["ports"] == [{"port": 80, "targetPort": 8080}],
            "compiled service or scale mismatch")
    release = tools.flux_release("staging")
    spec = release["spec"]
    require(spec["chart"]["spec"]["version"] == PODINFO and spec["test"]["enable"] is False
            and CHART_IMAGE.replace(":" + PODINFO + "@", "@") == IMAGE, "unreviewed Podinfo version")
    localize(spec)
    values = spec["values"]
    values.update(replicaCount=replicas, service={"httpPort": 8080, "externalPort": 80},
                  image={"repository": CHART_IMAGE.split(":", 1)[0], "tag": CHART_IMAGE.split(":", 1)[1]},
                  redis={"enabled": False}, ui={"message": settings["PODINFO_UI_MESSAGE"], "color": ""},
                  extraEnvs=[{"name": "PUBLIC_URL", "value": settings["PUBLIC_URL"]}])
    values["httpRoute"].update(hostnames=[host], parentRefs=[parent])
    return release


def check_workload(site, entry, resources):
    """Verify the network and process contract on both Helm output and live objects."""
    route = resources["HTTPRoute"]["spec"]
    rule, = route["rules"]
    service = resources["Service"]["spec"]
    spec = resources["Deployment"]["spec"]
    template = spec["template"]
    container, = template["spec"]["containers"]
    identity = expected(site, entry["route"]["hostname"])
    env = {pair["name"]: pair["value"] for pair in container["env"]}
    # The API defaults group and kind. Preserve every other field and match
    # the complete admitted objects against a separate server dry-run too.
    parent, = route["parentRefs"]
    backend, = rule["backendRefs"]
    gateway_type = {"group": "gateway.networking.k8s.io", "kind": "Gateway"}
    require({**gateway_type, **parent} == {**gateway_type, **gateway(site, entry)}
            and route["hostnames"] == [entry["route"]["hostname"]], "wrong Gateway or hostname")
    require({"group": "", "kind": "Service", **backend} ==
            {"group": "", "kind": "Service", "name": APP, "port": 80, "weight": 1},
            "wrong HTTPRoute backend")
    require([p["targetPort"] for p in service["ports"] if p["port"] == 80] == ["http"]
            and service["selector"] == spec["selector"]["matchLabels"]
            and all(template["metadata"]["labels"].get(k) == v for k, v in service["selector"].items())
            and [p["containerPort"] for p in container["ports"] if p["name"] == "http"] == [8080],
            "Helm routing contract changed")
    require(spec["replicas"] == entry["input"]["replicas"] and container["image"] == CHART_IMAGE
            and tuple(container["command"]) == PODINFO_CHART_COMMAND and not container.get("args")
            and len(container["env"]) == 2 and not container.get("envFrom")
            and env == {"PUBLIC_URL": identity["url"], "PODINFO_UI_MESSAGE": json.dumps(identity, separators=(",", ":"))},
            "Helm process contract changed")
    return env, identity


def proposal(repo, folder, plan, reviews):
    files = chart_files(repo.tools.root / "podinfo.tgz")
    require(plan["sources"]["flux"] == SOURCE, "unapproved Flux source")
    for site in SITES:
        approved = objects(folder / site, reviews[site]["irDigest"])
        release = build(repo.tools, site, plan["targets"][site], approved)
        path = sync_spec(site)["path"].removeprefix("./")
        files[path + "/release.yaml"] = canonical(release)
        files[path + "/kustomization.yaml"] = canonical({
            "apiVersion": "kustomize.config.k8s.io/v1beta1", "kind": "Kustomization",
            "resources": ["release.yaml"]})
    # Stage one unreferenced object. The reviewed branch moves only after both permits.
    commit = repo.commit(repo.base, files, "Review both fleet staging overlays")
    require(repo.head() == repo.base and repo.head(commit + "^") == repo.base, "unexpected Git parent")
    return commit


def review(repo, revision, site, entry, approved):
    path = sync_spec(site)["path"].removeprefix("./") + "/release.yaml"
    release = build(repo.tools, site, entry, approved)
    require(repo.git("show", revision + ":" + path) == canonical(release), "Git overlay differs from approved IR")
    values = release["spec"]["values"]
    def render():
        return repo.tools.render(repo.tools.root / "podinfo.tgz", APP, values, skip_tests=True)
    rendered = render()
    require(len(rendered) == 3 and canonical(rendered) == canonical(render()), "unstable chart output")
    resources = {kind: select(rendered, kind, APP) for kind in ("Deployment", "Service", "HTTPRoute")}
    check_workload(site, entry, resources)
    proof = {"upstream": FLUX, "commit": revision, "path": path, "values": digest(values),
             "configDigest": flux_config_digest(values), "render": digest(rendered),
             "chartDigest": "sha256:" + OFFLINE["podinfo.tgz"][1]}
    return proof, values
