"""Reviewed inputs for the operator and standalone application tracks."""
from lab import canonical, documents, require, select

CHARTS = ("cert-manager", "external-secrets", "prometheus", "grafana")
PEER = "apsides-peer"
ANNOTATION = "compat.apsides.dev/revision"
CLUSTER_SCOPED = {"ClusterRole", "ClusterRoleBinding", "CustomResourceDefinition",
                  "ValidatingWebhookConfiguration", "MutatingWebhookConfiguration"}
REVIEWED = CLUSTER_SCOPED | {"Deployment", "Job", "Secret", "ConfigMap", "Service",
                             "ServiceAccount", "Role", "RoleBinding"}

# Anonymous OCI manifest digests for the versions in pins.OFFLINE. The ESO
# release uses the project's public GHCR mirror. No resolution in the lab.
CERT = {
    "controller": "81316365dc0b713eddddfbf9b8907b2939676e6c0e12beec0f9625f202a36d16",
    "cainjector": "af59e01ad9756a1034fbf948330e75702e5d79b3577f323f6a9947707ba262fc",
    "webhook": "9431f0d8b5103b06cc6138564f471ac02c6b2638c2fa399d81e28a01d817ae73",
    "acmesolver": "1c81a771e3e3a210466aa25f5fc05ce5c286e0eb90d96563cc0275aaa50788c2",
    "startupapicheck": "1075e097415167caa584b203292dfb57e46866df0adb76fe769ef5cb0297ccc4",
}
ESO = "c5617d6e8044dad923f66ff8b7f6736905fd0bb71657b40ad39b62f672ff69ea"
PROM = "63805ebb8d2b3920190daf1cb14a60871b16fd38bed42b857a3182bc621f4996"
RELOAD = "f9e2a3b8550b0b643c285fc45132fde845910012db6d850d3e04dd462db037b4"
GRAFANA = "b5b59bfc7561634c2d7b136c4543d702ebcc94a3da477f21ff26f89ffd4214fa"
ESO_REPO = "ghcr.io/external-secrets/external-secrets"
IMAGES = {
    "cert-manager": {f"quay.io/jetstack/cert-manager-{key}@sha256:{pin}" for key, pin in CERT.items()},
    "external-secrets": {f"{ESO_REPO}:v0.19.2@sha256:{ESO}"},
    "prometheus": {f"quay.io/prometheus/prometheus@sha256:{PROM}",
                   f"quay.io/prometheus-operator/prometheus-config-reloader@sha256:{RELOAD}"},
    "grafana": {f"docker.io/grafana/grafana:12.0.2@sha256:{GRAFANA}"},
}


def overlay(chart, revision):
    annotation = {ANNOTATION: revision}
    if chart == "cert-manager":
        images = {k: {"image": {"digest": "sha256:" + v}} for k, v in CERT.items()}
        return {**images.pop("controller"), **images, "podAnnotations": annotation,
                "crds": {"enabled": True, "keep": False}, "enableCertificateOwnerRef": True}
    if chart == "external-secrets":
        pin = {"image": {"repository": ESO_REPO, "tag": f"v0.19.2@sha256:{ESO}"}}
        return {**pin, "webhook": pin, "certController": pin, "podAnnotations": annotation}
    if chart == "prometheus":
        return {
            **{name: {"enabled": False} for name in ("alertmanager", "kube-state-metrics",
                                                      "prometheus-node-exporter", "prometheus-pushgateway")},
            "configmapReload": {"prometheus": {"image": {"digest": "sha256:" + RELOAD}}},
            "server": {"persistentVolume": {"enabled": False}, "podAnnotations": annotation,
                       "image": {"digest": "sha256:" + PROM},
                       "global": {"scrape_interval": "5s", "scrape_timeout": "3s"}},
            "serverFiles": {"prometheus.yml": {"scrape_configs": [
                {"job_name": revision, "static_configs": [{"targets": ["localhost:9090"]}]}]}},
        }
    require(chart == "grafana", "unknown chart")
    return {
        "image": {"sha": GRAFANA}, "testFramework": {"enabled": False},
        "admin": {"existingSecret": "lab-admin"}, "podAnnotations": annotation,
        "grafana.ini": {"analytics": {"check_for_updates": False, "reporting_enabled": False}},
        "dashboardProviders": {"dashboardproviders.yaml": {"apiVersion": 1, "providers": [
            {"name": "default", "type": "file", "options": {"path": "/var/lib/grafana/dashboards/default"}}]}},
        "dashboardsConfigMaps": {"default": "lab-dashboard"},
        "extraObjects": [{"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "lab-dashboard"},
                          "data": {"probe.json": canonical(
                              {"uid": "lab-probe", "title": revision, "schemaVersion": 39, "panels": []})}}],
    }


def custom(chart, revision):
    def obj(version, kind, spec):
        return {"kind": kind, "apiVersion": version, "metadata": {"name": "sample", "namespace": chart},
                "spec": spec}

    if chart == "cert-manager":
        return [
            obj("cert-manager.io/v1", "Issuer", {"selfSigned": {}}),
            obj("cert-manager.io/v1", "Certificate", {
                "secretName": "sample", "dnsNames": [revision + ".example.test"],
                "issuerRef": {"name": "sample", "kind": "Issuer"}}),
        ]
    if chart == "external-secrets":
        return [
            obj("external-secrets.io/v1", "SecretStore", {"provider": {"fake": {
                "data": [{"key": revision, "value": "public-" + revision}]}}}),
            obj("external-secrets.io/v1", "ExternalSecret", {
                "refreshInterval": "5s", "secretStoreRef": {"name": "sample", "kind": "SecretStore"},
                "target": {"name": "sample", "creationPolicy": "Owner"},
                "data": [{"secretKey": "version", "remoteRef": {"key": revision}}]}),
        ]
    return []


def target(chart):
    return "prometheus-server" if chart == "prometheus" else chart


def validate(chart, docs, revision):
    identities, images = set(), set()
    for doc in docs:
        md, kind = doc["metadata"], doc["kind"]
        require(kind in REVIEWED, "unreviewed resource kind")
        key = (kind, md.get("namespace", chart), md["name"])
        require(key not in identities and key != ("ConfigMap", chart, PEER), "duplicate or peer collision")
        identities.add(key)
        if kind in ("Deployment", "Job"):
            pod = doc["spec"]["template"]["spec"]
            for container in pod["containers"] + pod.get("initContainers", []):
                images.add(container["image"])
                for arg in container.get("args", []):
                    if arg.startswith("--acme-http01-solver-image="):
                        images.add(arg.split("=", 1)[1])
    require(images == IMAGES[chart], "unlocked or missing image")
    deploy = select(docs, "Deployment", target(chart))
    require(deploy["spec"]["template"]["metadata"]["annotations"][ANNOTATION] == revision,
            "missing application revision")
    if chart == "prometheus":
        config, = documents(select(docs, "ConfigMap")["data"]["prometheus.yml"])
        require(config["scrape_configs"] == [{"job_name": revision,
                 "static_configs": [{"targets": ["localhost:9090"]}]}], "wrong scrape target")
    elif chart == "grafana":
        data = select(docs, "ConfigMap", "lab-dashboard")["data"]
        require(data == overlay(chart, revision)["extraObjects"][0]["data"], "wrong dashboard")
    else:
        for sample in custom(chart, revision):
            matches = [d for d in docs if d["kind"] == "CustomResourceDefinition"
                       and d["spec"]["names"]["kind"] == sample["kind"]]
            require(len(matches) == 1 and any(v["served"] and v["name"] == "v1"
                    for v in matches[0]["spec"]["versions"]), "missing served v1 CRD")
    return deploy
