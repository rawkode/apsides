"""Disposable Argo CD / Flux integration. Launched exclusively by partners.rs."""
import argparse
import json
import subprocess
import tarfile
from pathlib import Path

from cluster import Cluster, GIT_URL, ReviewGit, request, until
from config_delivery import config_delivery
from contracts import argo_synced, flux_hold
from lab import Hold, canonical, digest, documents, guestbook_values, lab, podinfo_values, require, select
from pins import KUBE, LIVE, PODINFO, pinned

PROFILES = {"stg-eu": 2, "stg-us": 3}
GATEWAY = "envoy-gateway-system"


def document(obj):
    return canonical(obj).encode()


def install_gateway(c):
    c.install("envoy")
    gateway_class, gateway = documents((c.lab.flux / "infrastructure/configs/gateway.yaml").read_bytes())
    # kind has no external load balancer. Probe via port-forward on the actual Envoy service.
    gateway_class["spec"]["parametersRef"] = {
        "group": "gateway.envoyproxy.io", "kind": "EnvoyProxy", "name": "lab", "namespace": GATEWAY,
    }
    proxy = {"apiVersion": "gateway.envoyproxy.io/v1alpha1", "kind": "EnvoyProxy",
             "metadata": {"name": "lab", "namespace": GATEWAY},
             "spec": {"provider": {"type": "Kubernetes", "kubernetes": {
                 "envoyService": {"type": "ClusterIP"}, "envoyDeployment": {"container": {
                     "image": pinned("docker.io/envoyproxy/envoy:distroless-v1.38.2")}}}}}}
    c.apply(proxy, gateway_class, gateway)


def handler_value(c, profile, expected, previous):
    """Allow only the predeclared profile and replica count from the fixture's signed handler."""
    target = {"profile": profile, "replicas": str(expected)}
    if previous:
        c.patch("default", "cm/handler-source", {"data": target})

    def check():
        src = c.get("default", "cm/handler-source")
        out = c.get("default", "cm/handler-derived")
        if src.get("data") != target or out.get("data") != target:
            return False
        md = out["metadata"]
        revision = md.get("annotations", {}).get("apsides.dev/handler-input-revision")
        if not revision or previous.get("revision") == revision:
            return False
        require(not previous or (previous["uid"] == md["uid"] and
                                 previous["source"] == src["metadata"]["uid"]), "handler object replaced")
        require(any(field["manager"] == "apsides-handler-handler-output"
                    and "f:data" in field.get("fieldsV1", {}) for field in md["managedFields"]),
                "missing handler writer")
        return {"source": src["metadata"]["uid"], "uid": md["uid"], "revision": revision,
                "count": int(out["data"]["replicas"])}

    return until(check, "handler output did not converge", 180)


def approved(profile, observation):
    return observation["count"] in (1, PROFILES[profile])


def prepare(l, partner, profile, replicas, prune_marker):
    """Assemble only a review-specific overlay. Never modify or publish upstream repositories."""
    files = {}
    if partner == "argo":
        chart = l.argo / "helm-guestbook"
        values = guestbook_values(replicas)
        for path in chart.rglob("*"):
            if path.is_file():
                files[path.relative_to(l.argo).as_posix()] = path.read_bytes()
        files["helm-guestbook/fixture-values.json"] = document(values)
        docs = l.render(chart, "helm-guestbook", values)
        marker_path = "helm-guestbook/templates/marker.yaml"
    else:
        chart = l.root / "podinfo.tgz"
        release = l.flux_release("staging")
        values = podinfo_values(release, profile, replicas)
        # The pinned chart uses RetryOnFailure. Both Helm's action timeout
        # and its default retry delay are as long as the entire sync check.
        # Leave room for a second attempt without disabling readiness waits.
        for action in ("install", "upgrade"):
            strategy = release["spec"][action]["strategy"]
            require(strategy["name"] == "RetryOnFailure", "unexpected Helm retry strategy")
            strategy["retryInterval"] = "15s"
        release["spec"].update({
            "values": values, "interval": "15s", "timeout": "2m", "driftDetection": {"mode": "enabled"},
            "chart": {"spec": {"chart": "./chart", "reconcileStrategy": "Revision",
                               "sourceRef": {"kind": "GitRepository", "namespace": "flux-system",
                                             "name": "review"}}},
            "test": {"enable": False},
        })
        # Serve the pinned chart from this commit. A live HelmRepository range
        # resolution could change the chart behind a reviewed values digest.
        with tarfile.open(chart) as archive:
            for member in archive:
                if member.isfile():
                    files["chart/" + member.name.removeprefix("podinfo/")] = archive.extractfile(member).read()
        files["apps/release.yaml"] = document(release)
        docs = l.render(chart, "podinfo", values, skip_tests=True)
        marker_path = "apps/marker.yaml"
    if prune_marker:
        files[marker_path] = document({"apiVersion": "v1", "kind": "ConfigMap", "metadata": {
            "name": "retired-marker", "namespace": "helm-guestbook" if partner == "argo" else "podinfo"}})
    return files, values, docs


def podinfo_status(c):
    """Report bounded, allowlisted states, even if a container echoes a Secret."""
    try:
        pods = c.get("podinfo", "pods").get("items", [])
    except Hold:
        return "Pod readback unavailable"
    states = set()
    for pod in pods:
        status = pod.get("status", {})
        if any(row.get("type") == "PodScheduled" and row.get("status") == "False"
               for row in status.get("conditions", [])):
            states.add("unscheduled Pod")
        for container in status.get("containerStatuses", []):
            name = container.get("name")
            if name not in ("podinfo", "redis"):
                continue
            waiting = container.get("state", {}).get("waiting", {}).get("reason")
            if waiting in ("ErrImagePull", "ImagePullBackOff", "CrashLoopBackOff", "CreateContainerConfigError"):
                states.add(f"{name} {waiting}")
            else:
                states.add(name + (" ready" if container.get("ready") else " not ready"))
    return ", ".join(sorted(states)) or "no Podinfo or Redis status"


def wait_for_flux(c, commit, values):
    pending = "no readback"

    def check():
        nonlocal pending
        pending = flux_hold(c.get("flux-system", "gitrepository/review"),
                            c.get("flux-system", "kustomization/apps"),
                            c.get("podinfo", "helmrelease/podinfo"), commit, values,
                            c.get("flux-system", "helmchart/podinfo-podinfo"))
        return pending is None

    until(check, lambda: f"Flux sync timed out ({pending}, {podinfo_status(c)})")


def sync(c, partner, commit, values):
    if partner == "argo":
        app = c.lab.argo_application()
        source = app["spec"]["source"]
        source.update(repoURL=GIT_URL, targetRevision=commit)
        source["helm"]["valueFiles"] = ["fixture-values.json"]
        c.apply(app)
        until(lambda: argo_synced(c.get("argocd", "application/example.helm-guestbook"), commit),
              "Argo revision or health mismatch")
    else:
        c.apply({
            "apiVersion": "source.toolkit.fluxcd.io/v1", "kind": "GitRepository",
            "metadata": {"namespace": "flux-system", "name": "review"},
            "spec": {"url": GIT_URL, "interval": "15s", "ref": {"branch": "main", "commit": commit}},
        }, {
            "apiVersion": "kustomize.toolkit.fluxcd.io/v1", "kind": "Kustomization",
            "metadata": {"namespace": "flux-system", "name": "apps"},
            "spec": {"interval": "15s", "path": "./apps", "prune": True, "wait": True,
                     "sourceRef": {"kind": "GitRepository", "name": "review"}},
        })
        wait_for_flux(c, commit, values)


def route_ready(route):
    generation = route.get("metadata", {}).get("generation")
    for parent in route.get("status", {}).get("parents", []):
        if parent["parentRef"].get("name") == "envoy" and parent["parentRef"].get("namespace") == GATEWAY:
            acknowledged = {c["type"] for c in parent.get("conditions", []) if c.get("status") == "True"
                            and generation and c.get("observedGeneration") == generation}
            return {"Accepted", "ResolvedRefs"} <= acknowledged
    return False


def probe(c, app, values, replicas):
    if app == "helm-guestbook":
        with c.forward(app, "svc/" + app, 80) as local:
            require(b"guestbook" in request(local, "guestbook.test", "/").lower(), "wrong guestbook response")
        return {"podHTTPViaPortForward": True, "serviceDataplane": "untested", "applicationConfig": "untested"}
    c.rollout(app, "deploy/podinfo-redis")
    until(lambda: route_ready(c.get(app, "httproute/podinfo")), "HTTPRoute parent stale")
    services = json.loads(c.k("-n", GATEWAY, "get", "svc", "-l",
                              "gateway.envoyproxy.io/owning-gateway-name=envoy", "-ojson"))
    service, = services["items"]
    host, = values["httpRoute"]["hostnames"]

    def check(port):
        data = json.loads(request(port, host, "/api/info"))
        require(data["version"] == PODINFO and data["message"] == values["ui"]["message"],
                "stale application response")
        return data["hostname"]

    with c.forward(GATEWAY, "svc/" + service["metadata"]["name"], 80) as local:
        via_gateway = check(local)
        request(local, host, "/cache/compatibility", b"fixture")
        require(request(local, host, "/cache/compatibility") == b"fixture", "Redis cache mismatch")
    pods = json.loads(c.k("-n", app, "get", "pods", "-l", "app.kubernetes.io/name=podinfo", "-ojson"))
    names = [p["metadata"]["name"] for p in pods["items"] if not p["metadata"].get("deletionTimestamp")]
    require(len(names) == replicas and via_gateway in names, "unexpected backend")
    for name in names:
        with c.forward(app, "pod/" + name, 9898) as local:
            require(check(local) == name, "wrong Pod answered")
    return {"httpRoute": host, "redisReadBack": True, "verifiedReplicas": len(names),
            "messageDigest": digest(values["ui"]["message"])}


def footprint(deployment):
    spec = deployment["spec"]
    return {"replicas": spec["replicas"], "selector": spec["selector"],
            "containers": [{"name": c["name"], "image": c["image"], "env": c.get("env", [])}
                           for c in spec["template"]["spec"]["containers"]]}


def exercise(c, evidence, partner, profile):
    app = "helm-guestbook" if partner == "argo" else "podinfo"
    c.k("create", "namespace", app)
    repo = ReviewGit(c)
    if partner == "argo":
        c.install("argocd")
    else:
        c.install("flux")
        install_gateway(c)
    evidence["install"] = "passed"
    handler = {}
    deployment_uid = None
    for phase, target in [("sync", 1), ("reject", 99), ("upgrade", PROFILES[profile]), ("rollback", 1)]:
        evidence["phase"] = phase
        handler = handler_value(c, profile, target, handler)
        if phase == "reject":
            require(not approved(profile, handler) and repo.head() == repo.commit, "rejected Git update")
            evidence["reject"] = "passed"
            continue
        require(approved(profile, handler), "unapproved profile")
        replicas = handler["count"]
        files, values, docs = prepare(c.lab, partner, profile, replicas, phase == "sync")
        plan = select(docs, "Deployment", app)
        # Dry-run the candidate via a private equivalent name so a review
        # neither conflicts with nor takes ownership from the real controller.
        preview = {**plan, "metadata": {**plan["metadata"], "name": "admission-probe"}}
        admitted = json.loads(c.k("-n", app, "create", "--dry-run=server", "-ojson", "-f", "-",
                                  data=document(preview)))
        require(footprint(admitted) == footprint(plan), "admission changed approved fields")
        commit = repo.publish(files)
        sync(c, partner, commit, values)
        c.rollout(app, "deploy/" + app)
        deployment = c.get(app, "deploy/" + app)
        require(footprint(deployment) == footprint(admitted), "stale or unreviewed workload")
        require(not any(f["manager"].startswith("apsides-") for f in deployment["metadata"]["managedFields"]),
                "overlapping field managers")
        uid = deployment["metadata"]["uid"]
        require(not deployment_uid or uid == deployment_uid, "unexpected replacement")
        deployment_uid = uid
        require(bool(c.get(app, "cm/retired-marker")) == (phase == "sync"), "unexpected prune result")
        checks = probe(c, app, values, replicas)
        evidence[phase] = {"result": "passed", "commit": commit, "valuesDigest": digest(values),
                           "generation": deployment["metadata"]["generation"], "manifestDigest": digest(docs),
                           "admissionSpec": digest(admitted["spec"]), "renderedSpec": digest(plan["spec"]),
                           "observedSpec": digest(deployment["spec"]), "handlerRevision": handler["revision"],
                           **checks}
        if phase == "upgrade":
            evidence["phase"] = "conflict"
            attempted = {"apiVersion": "apps/v1", "kind": "Deployment",
                         "metadata": {"name": app, "namespace": app}, "spec": {"replicas": 999}}
            conflict = subprocess.run([*c.prefix, "apply", "--dry-run=server", "--server-side",
                                       "--field-manager=foreign-writer", "-f", "-"],
                                      input=document(attempted), capture_output=True, timeout=60, env=c.lab.env)
            require(conflict.returncode and b"conflict" in conflict.stderr.lower() and
                    b"replicas" in conflict.stderr, "unprotected replica field")
            evidence.update(conflict="passed", phase="restart")
            ns, resource = (("argocd", "statefulset/argocd-application-controller") if partner == "argo"
                            else ("flux-system", "deploy/helm-controller"))
            c.k("-n", ns, "rollout", "restart", resource)
            c.rollout(ns, resource)
            evidence.update(restart="passed", phase="drift")
            c.patch(app, "deploy/" + app, {"spec": {"replicas": replicas + 1}})
            until(lambda: c.get(app, "deploy/" + app)["spec"]["replicas"] == replicas, "drift not repaired")
            c.rollout(app, "deploy/" + app)
            evidence.update(drift="passed", prune="passed")
    evidence["phase"] = "config delivery"
    evidence["config"] = config_delivery(c)
    evidence.update(phase="completed", passed=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cache", required=True, type=Path)
    parser.add_argument("--kubeconfig", required=True, type=Path)
    parser.add_argument("--cluster", required=True)
    parser.add_argument("--partner", choices=["argo", "flux"], required=True)
    parser.add_argument("--profile", choices=list(PROFILES), required=True)
    args = parser.parse_args()
    evidence = {"passed": False, "phase": "prepare", "partner": args.partner, "profile": args.profile,
                "kubernetes": KUBE, "controllers": LIVE, "restart": "untested", "conflict": "untested"}
    try:
        with lab(args.cache, live=True) as l:
            exercise(Cluster(l, args.kubeconfig, args.cluster), evidence, args.partner, args.profile)
    except Hold as error:
        evidence["hold"] = str(error)
    except Exception:
        evidence["hold"] = "unexpected integration error"
    print(canonical(evidence))
    return 0 if evidence["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
