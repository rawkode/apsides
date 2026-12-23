"""Narrow review policies used by the partner fixtures. No unbounded Helm or shell evaluator."""
import copy
from hashlib import sha256
import re

import yaml

from lab import canonical, digest, require
from pins import PODINFO


def sources(vector):
    """Identify sources by declared ID. Two paths in the same repo are distinct."""
    resolved = {}
    for row in vector:
        require(set(row) == {"id", "repo", "path", "revision"} and all(row.values()), "incomplete source")
        require(row["id"] not in resolved, "ambiguous source")
        require(re.fullmatch("[0-9a-f]{40}|[0-9a-f]{64}", row["revision"]), "mutable revision")
        resolved[row["id"]] = row
    require(resolved, "empty sources")
    return digest(resolved)


def substitute(template, layers):
    """Only ${NAME} and escaped dollar references. A collision requires separate resolution."""
    values = {}
    for origin, settings in layers:
        for key, value in settings.items():
            require(key not in values, "unspecified substitution precedence")
            values[key] = {"origin": origin, "value": value}

    def replace(match):
        if match[0] == "$$":
            return "$"
        key = match[1]
        require(key in values and values[key]["value"], "missing required substitution")
        return values[key]["value"]

    return re.sub(r"\$\$|\$\{([A-Za-z_][A-Za-z_0-9]*)\}", replace, template), values


def reviewed_values(refs, inputs, inline, permits):
    """Public ConfigMap values only. Reject any override missing an exact origin sequence."""
    history = {}
    targeted = []

    def add(origin, values, prefix=""):
        require(isinstance(values, dict), "values must be a mapping")
        for name, value in values.items():
            require(re.fullmatch("[a-zA-Z_][a-zA-Z_0-9-]*", name), "unsupported path")
            path = f"{prefix}{name}"
            if isinstance(value, dict):
                require(value, "empty object")
                add(origin, value, path + ".")
            else:
                require(value is not None, "null deletion unsupported")
                history.setdefault(path, []).append({"origin": origin, "value": value})

    for ref in refs:
        require(ref.get("kind") == "ConfigMap", "managed secrets unsupported")
        name = ref["name"]
        if name not in inputs:
            require(ref.get("optional") is True, "missing reference")
            continue
        key = ref.get("valuesKey", "values.yaml")
        require(key in inputs[name], "missing valuesKey in existing reference")
        if "targetPath" in ref:
            # The only supported path is a literal scalar field. No --set parsing.
            value = inputs[name][key]
            require(isinstance(value, (str, int, bool)), "non-scalar target")
            targeted.append((name, {ref["targetPath"]: value}))
        else:
            add(name, inputs[name][key])
    add("inline", inline)
    for origin, replacement in targeted:
        add(origin, replacement)

    result = {}
    for path, steps in history.items():
        if len(steps) > 1:
            require(permits.get(path) == [step["origin"] for step in steps], "unreviewed values override")
        *parts, field = path.split(".")
        cursor = result
        for part in parts:
            cursor = cursor.setdefault(part, {})
            require(isinstance(cursor, dict), "ambiguous path")
        require(field not in cursor, "ambiguous path")
        cursor[field] = steps[-1]["value"]
    return result, history


def ready(obj, condition="Ready"):
    if not isinstance(obj, dict) or not isinstance(obj.get("status"), dict):
        return False
    metadata, status = obj.get("metadata", {}), obj["status"]
    generation = metadata.get("generation")
    rows = status.get("conditions", [])
    matching = [c for c in rows if c.get("type") == condition]
    return (type(generation) is int and generation > 0 and not metadata.get("deletionTimestamp")
            and status.get("observedGeneration") == generation and len(matching) == 1
            and matching[0].get("observedGeneration") == generation and matching[0].get("status") == "True"
            and not any(c.get("type") in ("Reconciling", "Stalled") and c.get("status") == "True"
                        for c in rows))


class _ValuesDumper(yaml.SafeDumper):
    def represent_str(self, value):
        # The pinned controller's YAML encoder emits "" for the empty UI colour.
        return self.represent_scalar("tag:yaml.org,2002:str", value, style='"' if value == "" else None)


_ValuesDumper.add_representer(str, _ValuesDumper.represent_str)


def flux_config_digest(values):
    # chartutil v1.22.1 DigestValues uses sorted YAML. Only claim parity for
    # the reviewed Podinfo value shapes, with live v1.5.3 as the oracle.
    encoded = yaml.dump(values, Dumper=_ValuesDumper, sort_keys=True, width=4096).encode()
    return "sha256:" + sha256(encoded).hexdigest()


def argo_synced(app, commit):
    status = app.get("status", {})
    sync = status.get("sync", {})
    operation = status.get("operationState", {})
    return (sync.get("revision") == commit and sync.get("status") == "Synced"
            and status.get("health", {}).get("status") == "Healthy"
            and operation.get("phase") == "Succeeded"
            and operation.get("syncResult", {}).get("revision") == commit)


def flux_synced(source, sync, release, commit, values, chart=None, *, namespace="flux-system"):
    return flux_hold(source, sync, release, commit, values, chart, namespace=namespace) is None


def flux_hold(source, sync, release, commit, values, chart, *, namespace="flux-system"):
    """Return a fixed diagnostic or None. Never surface controller messages or values."""
    resources = (("GitRepository", source), ("Kustomization", sync),
                 ("HelmChart", chart), ("HelmRelease", release))
    waiting = []
    for kind, obj in resources:
        if ready(obj):
            continue
        reason = "not ready" if obj else "missing"
        for row in ((obj or {}).get("status") or {}).get("conditions", []):
            if (row.get("type") == "Ready" and row.get("status") != "True" and row.get("reason") in (
                    "GitOperationFailed", "ArtifactFailed", "SourceUnavailable", "BuildFailed",
                    "DependencyNotReady", "HealthCheckFailed", "InstallFailed", "UpgradeFailed",
                    "ReconciliationFailed", "ProgressingWithRetry")):
                reason = row["reason"]
        waiting.append(f"{kind} {reason}")
    if waiting:
        return ", ".join(waiting)
    # source-controller v1.8.2 with reconcileStrategy Revision adds the
    # 12-character Git suffix. Also require the *full* observed source.
    revision = f"main@sha1:{commit}"
    version = f"{PODINFO}+{commit[:12]}"
    helm, artifact = release["status"], chart["status"]
    identity = f"{chart['metadata'].get('namespace')}/{chart['metadata'].get('name')}"
    ref = chart.get("spec", {}).get("sourceRef", {})
    history = helm.get("history") or []
    latest = max(history, key=lambda h: h.get("version", 0), default={})
    if source["status"].get("artifact", {}).get("revision") != revision:
        return "GitRepository revision mismatch"
    if sync["status"].get("lastAppliedRevision") != revision:
        return "Kustomization applied revision mismatch"
    if not (helm.get("helmChart") == identity == f"{namespace}/podinfo-podinfo"
            and ref.get("kind") == "GitRepository" and ref.get("name") == "review"):
        return "HelmChart identity or source mismatch"
    if (artifact.get("observedSourceArtifactRevision") != revision
            or artifact.get("artifact", {}).get("revision") != version):
        return "HelmChart revision mismatch"
    if (helm.get("lastAttemptedGeneration") != release["metadata"]["generation"]
            or helm.get("lastAttemptedRevision") != version):
        return "HelmRelease attempted generation or revision mismatch"
    if latest.get("status") != "deployed" or latest.get("chartVersion") != version:
        return "HelmRelease deployment history mismatch"
    if not (latest.get("configDigest") == helm.get("lastAttemptedConfigDigest") == flux_config_digest(values)):
        return "HelmRelease config digest mismatch"
    if canonical(release.get("spec", {}).get("values")) != canonical(values):
        return "HelmRelease values mismatch"
    return None


def compare_review(expected, observed, sidecar=None):
    """Closed drift exercise. Normalization is scoped to one reviewed injection and HPA metric order."""
    result = copy.deepcopy(observed)
    if sidecar is not None and result["kind"] == "Deployment":
        containers = result["spec"]["template"]["spec"]["containers"]
        if containers and containers[-1] == sidecar:
            containers.pop()
    a, b = copy.deepcopy(expected), result
    if a["kind"] == b["kind"] == "HorizontalPodAutoscaler":
        for obj in (a, b):
            obj["spec"]["metrics"].sort(key=canonical)
    return canonical(a) == canonical(b)
