"""Reviewed boundaries for the pinned Rawkode Academy publication jobs."""
import json

from . import sources

# This is a fixed public filesystem path, not the token mounted at the path.
# Keep even this non-sensitive stringData outside plans and release values.
PATH_SECRET = {
    "apiVersion": "v1", "kind": "Secret",
    "metadata": {"namespace": "external-secrets", "name": "infisical-token-path"},
    "stringData": {"path": "/var/run/secrets/infisical/token"},
}
NAMESPACE = "tartan"
TARTAN_OBJECTS = 22
IMAGE = "ghcr.io/rawkode-academy/tartan"
IMAGE_PATHS = {"/spec/template/spec/" + path + "/image"
               for path in ("initContainers/0", "initContainers/1", "containers/0")}
REVISION_PATH = "/spec/template/spec/containers/0/env/0/value"


def platform(text):
    """Require the exact reviewed Secret and retain its metadata for SSA."""
    objects = sources.documents(text)
    matched = 0
    for obj in objects:
        if (obj["apiVersion"], obj["kind"]) != ("v1", "Secret"):
            continue
        if obj == PATH_SECRET:
            del obj["stringData"]
            matched += 1
        elif "stringData" in obj or "data" in obj:
            raise ValueError("unexpected Secret payload in the Academy input")
    if matched != 1:
        raise ValueError("expected the reviewed Academy path Secret exactly once")
    return "\n---\n".join(json.dumps(obj, ensure_ascii=False) for obj in objects)


def check_release(app, image, revision):
    pod = app["spec"]["template"]["spec"]
    if (app["metadata"]["namespace"] != NAMESPACE or len(pod["initContainers"]) != 2
            or pod["containers"][0]["env"][0] != {"name": "TARTAN_REVISION", "value": revision}
            or any(c["image"] != image for c in (pod["containers"][0], *pod["initContainers"]))):
        raise ValueError("unexpected Tartan workload, revision or image")
