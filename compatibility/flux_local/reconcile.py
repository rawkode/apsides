"""Drive a reviewed, local-only Podinfo overlay through all three Flux controllers."""
from copy import copy, deepcopy
from pathlib import PurePosixPath
import json
import shutil
import tarfile
import time

from contracts import flux_synced
from lab import require, select
from pins import PODINFO
from git_owner import IMAGE, MAIN
from demo import canonical, digest
from readback import admitted_spec
from .review import APP, owners, source_spec, sync_spec, verify_chain, verify_workload
from .controllers import HELM, KUSTOMIZE, SOURCE, controllers, git_server, prepare

BASE = "namespaces/" + APP + "/"
SOURCE_URL = f"/apis/{SOURCE}/v1/" + BASE + "gitrepositories"
SYNC = f"/apis/{KUSTOMIZE}/v1/" + BASE + "kustomizations"
CHART = f"/apis/{SOURCE}/v1/" + BASE + "helmcharts/podinfo-podinfo"
RELEASE = f"/apis/{HELM}/v2/" + BASE + "helmreleases/podinfo"
DEPLOYMENT = "/apis/apps/v1/" + BASE + "deployments/podinfo"
SERVICE = "/api/v1/" + BASE + "services/podinfo"
ROUTE = "/apis/gateway.networking.k8s.io/v1/" + BASE + "httproutes/podinfo"
MARKER = "/api/v1/" + BASE + "configmaps/retired-marker"
REVIEW = SOURCE_URL + "/review"
APPS = SYNC + "/apps"


def chart_files(archive):
    files = {}
    with tarfile.open(archive) as tar:
        for item in tar:
            if item.isfile():
                rel = PurePosixPath(item.name).relative_to("podinfo")
                path = "chart/" + str(rel)
                require(".." not in rel.parts and path not in files, "unknown chart layout")
                files[path] = tar.extractfile(item).read()
    return files


def adapted(repo, proposal, root):
    """The operator owns a separate branch copy. Never advance the handler receipt."""
    require(repo.head() == proposal.commit and repo.render(proposal.commit) == proposal.render,
            "unapproved upstream promotion")
    release = select(repo.resources(proposal.commit), "HelmRelease", APP)
    spec = release["spec"]
    values = spec["values"]
    require(spec["chart"]["spec"]["version"] == PODINFO and spec["test"]["enable"] is False
            and values["replicaCount"] == 3 and not values["redis"]["enabled"],
            "unexpected reviewed release")
    localize(spec)
    local = copy(repo)
    local.path = root / "flux.git"
    shutil.copytree(repo.path, local.path)
    local.env = {**repo.env, "HOME": str(local.path)}
    return local, release


def localize(spec):
    """Pin the local chart in the same Git revision. This lab has no kubelet."""
    spec.update({"chart": {"spec": {"chart": "./chart", "reconcileStrategy": "Revision",
                                    "interval": "5s", "sourceRef": {"kind": "GitRepository",
                                                                     "name": "review"}}},
                 "interval": "5s", "timeout": "30s", "driftDetection": {"mode": "enabled"}})
    for stage in ("install", "upgrade"):
        spec[stage] = {"disableWait": True, "disableWaitForJobs": True}


def commit(repo, release, replicas, marker, message):
    parent = repo.head()
    wanted = deepcopy(release)
    values = wanted["spec"]["values"]
    values["replicaCount"] = replicas
    directory = "reviewed/"
    files = chart_files(repo.tools.root / "podinfo.tgz")
    files[directory + "release.yaml"] = canonical(wanted)
    listing = ["release.yaml"]
    if marker:
        files[directory + "marker.yaml"] = canonical({
            "apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "retired-marker",
                                                                     "namespace": APP},
            "data": {"fixture": "prune-control"}})
        listing.append("marker.yaml")
    files[directory + "kustomization.yaml"] = canonical({
        "apiVersion": "kustomize.config.k8s.io/v1beta1", "kind": "Kustomization", "resources": listing})
    revision = repo.commit(parent, files, message)
    repo.git("update-ref", MAIN, revision, parent)
    require(repo.head() == revision and repo.head(revision + "^") == parent, "unexpected Git parent")
    return revision, values


def point(api, url, revision, *, site=None, prior=None, authorize=None):
    """Enroll once in this single-writer lab, then require the exact pair we created."""
    spec = source_spec(url, revision)
    overlay = sync_spec(site)
    def write(path, method, body):
        if site is not None:
            require(authorize is not None, "staging approval required")
            authorize()
        return api.request(path, method, body)

    current, sync = get(api, REVIEW), get(api, APPS)
    if prior is None:
        require(not current and not sync, "refusing to adopt an existing Flux source or overlay")
        current = write(SOURCE_URL, "POST", {
            "kind": "GitRepository", "apiVersion": SOURCE + "/v1",
            "metadata": {"name": "review", "namespace": APP}, "spec": spec})
        require(current["spec"] == spec, "unexpected source admission")
        sync = write(SYNC, "POST", {
            "kind": "Kustomization", "apiVersion": KUSTOMIZE + "/v1",
            "metadata": {"name": "apps", "namespace": APP}, "spec": overlay})
    else:
        commit_id, source_id, sync_id = prior
        require(current and sync and current["spec"] == source_spec(url, commit_id)
                and sync["spec"] == overlay and current["metadata"]["uid"] == source_id
                and sync["metadata"]["uid"] == sync_id
                and not any(obj["metadata"].get("deletionTimestamp") for obj in (current, sync)),
                "source or overlay changed")
        current["spec"] = spec
        current = write(REVIEW, "PUT", current)
    require(current["spec"] == spec and sync["spec"] == overlay, "unexpected Flux admission")
    return revision, current["metadata"]["uid"], sync["metadata"]["uid"]


def get(api, path):
    obj = api.request(path, expect=(200, 404))
    return {} if obj.get("kind") == "Status" else obj


def until(alive, ready, label, timeout=55):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        alive()
        result = ready()
        if result and time.monotonic() < deadline:
            alive()
            return result
        time.sleep(.35)
    raise TimeoutError(label)


def observe(api, repo, url, revision, values, marker, *, site=None):
    paths = (REVIEW, APPS, RELEASE, CHART, MARKER, DEPLOYMENT, SERVICE, ROUTE)
    first = [get(api, path) for path in paths]
    src, sync, release, chart, retired, deployment, service, route = first
    if not flux_synced(src, sync, release, revision, values, chart, namespace=APP):
        return None
    if bool(retired) != marker or not all([deployment, service, route]):
        return None
    if any(obj.get("metadata", {}).get("deletionTimestamp") for obj in first):
        return None
    path = sync_spec(site)["path"].removeprefix("./")
    approved = json.loads(repo.git("show", revision + ":" + path + "/release.yaml"))["spec"]
    verify_chain(url, revision, approved, src, sync, release, chart, retired, site=site)
    expected = repo.tools.render(repo.tools.root / "podinfo.tgz", APP, values, skip_tests=True)
    desired = select(expected, "Deployment", APP)["spec"]
    require(len(expected) == 3 and repo.head() == revision and approved["values"] == values
            and desired["template"]["spec"]["containers"][0]["image"] == IMAGE, "wrong review")
    replicas = desired["replicas"]
    if deployment["spec"]["replicas"] != replicas:
        return None
    for path, obj in ((DEPLOYMENT, deployment), (SERVICE, service), (ROUTE, route)):
        reference = admitted_spec(api, path, select(expected, obj["kind"], APP), APP)
        verify_workload(obj, reference, revision)
    # Reject mixed reads while controller status and live resources converge.
    # resourceVersion is opaque. Compare for equality only, never by ordering.
    if any(get(api, path) != obj for path, obj in zip(paths, first)) or repo.head() != revision:
        return None
    return {"commit": revision, "replicas": replicas, "values": digest(values),
            "configDigest": release["status"]["lastAttemptedConfigDigest"],
            "sourceArtifact": src["status"]["artifact"]["digest"],
            "chartArtifact": chart["status"]["artifact"]["digest"],
            "uids": [obj["metadata"]["uid"] for obj in (deployment, service, route)],
            "generation": deployment["metadata"]["generation"],
            "chart": chart["status"]["artifact"]["revision"],
            "version": max(h["version"] for h in release["status"]["history"]), "marker": marker}


def conflict(api, approved):
    # Conflict with an existing manager must be visible without mutating the object.
    prior = get(api, DEPLOYMENT)
    meta = prior["metadata"]
    obj = {"apiVersion": "apps/v1", "kind": "Deployment",
           "metadata": {"name": APP, "namespace": APP, "uid": meta["uid"],
                        "resourceVersion": meta["resourceVersion"]},
           "spec": {"replicas": approved["replicas"] + 1}}
    result = api.request(DEPLOYMENT + "?fieldManager=other-owner&dryRun=All", "PATCH", obj, expect=(409,),
                         content_type="application/apply-patch+yaml")
    require("replicas" in result["message"] and "helm-controller" in result["message"]
            and owners(prior, "spec", "replicas") == {"helm-controller"}
            and prior["metadata"]["uid"] == approved["uids"][0] and get(api, DEPLOYMENT) == prior,
            "unverified replica conflict")


def repair(api, repo, url, promoted, values, alive):
    # Block old status until the source AND the chart have observed the new revision.
    current = get(api, REVIEW)
    require(current["spec"]["url"] == url, "foreign source")
    changed = get(api, DEPLOYMENT)
    meta = changed["metadata"]
    require(meta["uid"] == promoted["uids"][0], "replaced workload")
    mutation = {"metadata": {"uid": meta["uid"], "resourceVersion": meta["resourceVersion"]},
                "spec": {"replicas": 1}}
    down = api.request(DEPLOYMENT + "?fieldManager=drift-probe", "PATCH", mutation,
                       content_type="application/merge-patch+json")
    require(down["spec"]["replicas"] == 1 and down["metadata"]["generation"] == promoted["generation"] + 1,
            "failed to induce drift")

    def recovered():
        live = get(api, DEPLOYMENT)
        if live["spec"]["replicas"] != promoted["replicas"]:
            return False
        return observe(api, repo, url, promoted["commit"], values, False)

    fresh = until(alive, recovered, "Helm drift not repaired")
    require(fresh["uids"] == promoted["uids"] and fresh["generation"] == promoted["generation"] + 2,
            "controller replaced workload or repeated writes")
    return fresh


def exercise(api, original, proposal, root):
    prepare(api, original.tools)
    repo, release = adapted(original, proposal, root)
    with git_server(repo) as url:
        pair = None

        def reconcile(alive, replicas, marker, message):
            nonlocal pair
            revision, values = commit(repo, release, replicas, marker, message)
            require(not flux_synced(get(api, REVIEW), get(api, APPS), get(api, RELEASE), revision,
                                    values, get(api, CHART), namespace=APP), "old green status accepted")
            pair = point(api, url, revision, prior=pair)
            return until(alive, lambda: observe(api, repo, url, revision, values, marker), "Flux " + message)

        with controllers(api, root / "controllers") as running:
            initial = reconcile(running, 2, True, "Initial fixture")
            promoted = reconcile(running, 3, False, "Apply approved promotion")
            conflict(api, promoted)
        with controllers(api, root / "restarted") as running:
            repaired = repair(api, repo, url, promoted, release["spec"]["values"], running)
            rollback = reconcile(running, 2, False, "Rollback by new commit")
    require(original.head() == proposal.commit and initial["uids"] == promoted["uids"] == rollback["uids"],
            "receipt moved or lifecycle replaced")
    return {"sourceCommit": proposal.commit, "render": proposal.render,
            "steps": [initial, promoted, rollback], "scope": "loopback", "applicationReadiness": "untested",
            "conflict": 409, "pruned": True, "restart": True, "driftRecovered": repaired["generation"],
            "staleRevision": "held"}
