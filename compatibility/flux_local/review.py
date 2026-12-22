"""Attest the exact controller chain and the single Helm owner's object set."""
from copy import deepcopy
import re

from lab import canonical, require
from pins import PODINFO
from readback import matches_spec

APP = "podinfo"
REF = {"kind": "GitRepository", "name": "review"}
SYNC_SPEC = {"interval": "5s", "path": "./reviewed", "prune": True, "wait": False,
             "sourceRef": REF, "force": False}
KUSTOMIZE_LABELS = {"kustomize.toolkit.fluxcd.io/name": "apps",
                    "kustomize.toolkit.fluxcd.io/namespace": APP}
HELM_LABELS = {"helm.toolkit.fluxcd.io/name": APP, "helm.toolkit.fluxcd.io/namespace": APP}


def sync_spec(site=None):
    if site is None:
        return deepcopy(SYNC_SPEC)
    require(site in ("stg-eu", "stg-us"), "unexpected staging overlay")
    return {**deepcopy(SYNC_SPEC), "path": "./reviewed/" + site}


def source_spec(url, revision):
    require(re.fullmatch(r"http://127\.0\.0\.1:[1-9][0-9]{0,4}/review\.git", url), "foreign Git endpoint")
    return {"url": url, "interval": "5s", "ref": {"branch": "main", "commit": revision}, "timeout": "60s"}


def owners(obj, *path):
    result = set()
    for change in obj["metadata"].get("managedFields", []):
        current = change.get("fieldsV1", {})
        for field in path:
            if current is not None:
                current = current.get("f:" + field)
        if current is not None and not change.get("subresource"):
            result.add(change["manager"])
    return result


def verify_chain(url, revision, approved, src, sync, release, chart, retired, *, site=None):
    expected = deepcopy(approved)
    chart_spec = expected["chart"]["spec"]
    chart_spec.setdefault("version", "*")
    require(src["spec"] == source_spec(url, revision) and sync["spec"] == sync_spec(site)
            and canonical(release["spec"]) == canonical(expected) and chart["spec"] == chart_spec
            and chart_spec["sourceRef"] == REF and chart_spec["chart"] == "./chart"
            and chart_spec["reconcileStrategy"] == "Revision"
            and all(re.fullmatch(r"sha256:[0-9a-f]{64}", obj["status"]["artifact"]["digest"])
                    for obj in (src, chart)), "unexpected Flux source or artifact")
    require(release["metadata"].get("labels") == KUSTOMIZE_LABELS
            and owners(release, "spec") == {"kustomize-controller"}
            and chart["metadata"].get("labels") == HELM_LABELS
            and owners(chart, "spec") == {"helm-controller"}, "foreign release owner")
    if retired:
        require(retired["metadata"].get("labels") == KUSTOMIZE_LABELS
                and owners(retired, "data") == {"kustomize-controller"}
                and retired.get("data") == {"fixture": "prune-control"}, "unexpected prune marker")
    latest = max(release["status"]["history"], key=lambda h: h["version"])
    require(all(latest.get(k) == APP for k in ("name", "namespace", "chartName")), "foreign Helm history")


def verify_workload(obj, reference, revision):
    metadata = obj["metadata"]
    labels = metadata.get("labels", {})
    tracking = {**HELM_LABELS, "app.kubernetes.io/managed-by": "Helm",
                "helm.sh/chart": f"podinfo-{PODINFO}_{revision[:12]}"}
    require(metadata["name"] == APP and metadata["namespace"] == APP
            and metadata.get("annotations") == {"meta.helm.sh/release-name": APP,
                                                "meta.helm.sh/release-namespace": APP}
            and all(labels.get(k) == value for k, value in tracking.items())
            and owners(obj, "spec") == {"helm-controller"}
            and (obj["kind"] != "Deployment" or owners(obj, "spec", "replicas") == {"helm-controller"}),
            "foreign Helm workload owner")
    require(matches_spec(obj, reference), "live spec differs from approved dry-run")
