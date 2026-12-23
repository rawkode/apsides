"""Reconcile the exact Waddle Next image release through a private Flux installation."""
from copy import deepcopy
import hashlib
import http.client
import json
import time

from contracts import ready
from control_plane import control_plane
from flux_local.binaries import controller_directory
from flux_local.controllers import KINDS, READ, SOURCE, controllers, rule
from pins import LIVE

from . import api, native, oci, sources
from .consumer import CONFIG, GROUP, NAMESPACE, RELEASE, grant

NAMES = ("source-controller", "kustomize-controller")
OWNER = "infra-" + RELEASE
REPOSITORY = f"/apis/{SOURCE}/v1/namespaces/{NAMESPACE}/ocirepositories/{RELEASE}"
SYNC = f"/apis/{GROUP}/v1/namespaces/{NAMESPACE}/kustomizations/{OWNER}"
REQUEST = "reconcile.fluxcd.io/requestedAt"


def prepare(server, cache):
    path = sources.verify_file(cache / "flux.yaml", LIVE["flux.yaml"][1])
    wanted = {kind + "." + group for group, kinds in KINDS.items() for kind in kinds}
    crds = [obj for obj in sources.documents(path.read_bytes())
            if obj["kind"] == "CustomResourceDefinition" and obj["metadata"]["name"] in wanted]
    if {obj["metadata"]["name"] for obj in crds} != wanted:
        raise ValueError("missing controller CRDs")
    api.establish(server, crds)
    api.apply(server, "/api/v1/namespaces/" + NAMESPACE, {
        "apiVersion": "v1", "kind": "Namespace", "metadata": {"name": NAMESPACE}})
    # Flux watches metadata in this empty namespace. Only kustomize-controller
    # may write the one release object. No controller gets a cluster role.
    for user, group, kind, name in (("lab-source-controller", SOURCE, "ocirepositories", RELEASE),
                                    ("lab-kustomize-controller", GROUP, "kustomizations", OWNER)):
        rules = [rule(g, kinds, READ) for g, kinds in KINDS.items()]
        rules.extend([rule("", ["configmaps", "secrets"], READ),
                      rule("", ["events"], ["create", "patch"]),
                      rule("events.k8s.io", ["events"], ["create", "patch"]),
                      {**rule(group, [kind, kind + "/status", kind + "/finalizers"], ["patch", "update"]),
                       "resourceNames": [name]}])
        if group == GROUP:
            rules.append({**rule("", ["configmaps"], ["create", "patch", "update", "delete"]),
                          "resourceNames": [RELEASE]})
        grant(server, user, rules)
        server.request("/api/v1/secrets", user=user, expect=(403,))
        other = {"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "other", "namespace": NAMESPACE}}
        api.apply(server, CONFIG.replace(RELEASE, "other"), other, user, denied=True)


def tag(address, repo, digest):
    """Move only the local tag, preserving the exact published manifest."""
    path = f"/v2/{repo}/manifests/"
    manifest = oci.get(address, path + digest)
    if digest != "sha256:" + hashlib.sha256(manifest).hexdigest():
        raise ValueError("registry returned the wrong release manifest")
    client = http.client.HTTPConnection(address, timeout=10)
    try:
        client.request("PUT", path + "latest", manifest, {
            "Content-Type": "application/vnd.oci.image.manifest.v1+json"})
        response = client.getresponse()
        if response.status != 201 or response.getheader("Docker-Content-Digest") != digest:
            raise ValueError("registry failed to move the release tag")
        response.read()
    finally:
        client.close()
    if oci.get(address, path + "latest") != manifest:
        raise ValueError("release tag changed before reconciliation")


def converged(server, expected, revision):
    source = server.request(REPOSITORY)
    sync = server.request(SYNC)
    if not ready(source) or not ready(sync):
        return None
    if (source["status"].get("artifact", {}).get("revision") != revision
            or sync["status"].get("lastAppliedRevision") != revision):
        return None
    inventory = [{"id": f"{NAMESPACE}_{RELEASE}__ConfigMap", "v": "v1"}]
    if sync["status"].get("inventory", {}).get("entries") != inventory:
        raise ValueError("unexpected Flux inventory")
    config = server.request(CONFIG, expect=(200, 404))
    labels = {**expected["metadata"].get("labels", {}),
              GROUP + "/name": OWNER, GROUP + "/namespace": NAMESPACE}
    if (config.get("data") != expected["data"] or config.get("binaryData")
            or config.get("metadata", {}).get("deletionTimestamp")
            or config.get("metadata", {}).get("labels") != labels):
        return None
    return config["metadata"]["uid"]


def exercise(cache, directory, address, repo, project, published):
    if not address.startswith("127.0.0.1:"):
        raise ValueError("loopback registry required")
    objects = {native.identity(obj): obj for obj in project.objects}
    source = deepcopy(objects[(SOURCE + "/v1", "OCIRepository", NAMESPACE, RELEASE)])
    sync = objects[(GROUP + "/v1", "Kustomization", NAMESPACE, OWNER)]
    if (source["spec"] != {"url": "oci://ghcr.io/" + repo, "interval": "5m", "ref": {"tag": "latest"}}
            or sync["spec"]["sourceRef"] != {"kind": "OCIRepository", "name": RELEASE}
            or sync["spec"]["path"] != "./" or not sync["spec"]["prune"] or not sync["spec"]["wait"]):
        raise ValueError("Waddle's image release chain changed")
    source["spec"].update(url=f"oci://{address}/{repo}", insecure=True)
    first, second = published
    users = ["lab-" + name for name in NAMES]
    with controller_directory(NAMES) as binaries, control_plane(users=users, request_timeout=30) as server:
        prepare(server, cache)
        with controllers(server, directory / "controllers", namespace=NAMESPACE,
                         names=NAMES, directory=binaries) as alive:
            uid = None
            for step, release in (("initial", first), ("promote", second), ("rollback", first)):
                digest = release.digest
                [expected] = release.objects
                if native.identity(expected) != ("v1", "ConfigMap", NAMESPACE, RELEASE):
                    raise ValueError("unexpected published object")
                tag(address, repo, digest)
                # Accelerate only the source poll. The real Kustomization
                # must notice its new artifact and apply it without help.
                source["metadata"].setdefault("annotations", {})[REQUEST] = step
                api.apply(server, REPOSITORY, source)
                if step == "initial":
                    api.apply(server, SYNC, sync)
                deadline = time.monotonic() + 180
                while time.monotonic() < deadline:
                    alive()
                    observed = converged(server, expected, "latest@" + digest)
                    if observed:
                        if uid is not None and observed != uid:
                            raise ValueError("Flux replaced the release ConfigMap")
                        uid = observed
                        print(json.dumps({"fluxReconcile": step, "digest": digest, "objects": 1}), flush=True)
                        break
                    time.sleep(.5)
                else:
                    raise TimeoutError("Flux did not apply the expected " + step + " release")
