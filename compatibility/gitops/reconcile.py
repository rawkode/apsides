"""Exercise release, promotion and rollback with real, isolated Flux controllers."""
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
REPOSITORIES = f"/apis/{SOURCE}/v1/namespaces/{NAMESPACE}/ocirepositories/"
SYNCS = f"/apis/{GROUP}/v1/namespaces/{NAMESPACE}/kustomizations/"
REQUEST = "reconcile.fluxcd.io/requestedAt"


def prepare(server, cache, release, owner, *, config_write=False):
    path = sources.verify_file(cache / "flux.yaml", LIVE["flux.yaml"][1])
    wanted = {kind + "." + group for group, kinds in KINDS.items() for kind in kinds}
    crds = [obj for obj in sources.documents(path.read_bytes())
            if obj["kind"] == "CustomResourceDefinition" and obj["metadata"]["name"] in wanted]
    if {obj["metadata"]["name"] for obj in crds} != wanted:
        raise ValueError("missing controller CRDs")
    api.establish(server, crds)
    api.apply(server, "/api/v1/namespaces/" + NAMESPACE, {
        "apiVersion": "v1", "kind": "Namespace", "metadata": {"name": NAMESPACE}})
    # Flux watches this empty namespace. Only Waddle's kustomize-controller
    # may write the one release ConfigMap here.
    for user, group, kind, name in (("lab-source-controller", SOURCE, "ocirepositories", release),
                                    ("lab-kustomize-controller", GROUP, "kustomizations", owner)):
        rules = [rule(g, kinds, READ) for g, kinds in KINDS.items()]
        rules.extend([rule("", ["configmaps", "secrets"], READ),
                      rule("", ["events"], ["create", "patch"]),
                      rule("events.k8s.io", ["events"], ["create", "patch"]),
                      {**rule(group, [kind, kind + "/status", kind + "/finalizers"], ["patch", "update"]),
                       "resourceNames": [name]}])
        if group == GROUP and config_write:
            rules.append({**rule("", ["configmaps"], ["create", "patch", "update", "delete"]),
                          "resourceNames": [release]})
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


def current(server, revision, release, owner):
    source = server.request(REPOSITORIES + release)
    sync = server.request(SYNCS + owner)
    if not ready(source) or not ready(sync):
        return None
    if (source["status"].get("artifact", {}).get("revision") != revision
            or sync["status"].get("lastAppliedRevision") != revision):
        return None
    return sync


def converged(server, expected, revision):
    sync = current(server, revision, RELEASE, OWNER)
    if sync is None:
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


def revisions(server, directory, address, repo, source, sync, published, observe):
    """Accelerate just the source poll. Kustomize must notice the artifact."""
    if not address.startswith("127.0.0.1:"):
        raise ValueError("loopback registry required")
    source["spec"].update(url=f"oci://{address}/{repo}", insecure=True)
    first, second = published
    with controller_directory(NAMES) as binaries, controllers(
            server, directory, namespace=NAMESPACE, names=NAMES, directory=binaries) as alive:
        for step, release in (("initial", first), ("promote", second), ("rollback", first)):
            tag(address, repo, release.digest)
            source["metadata"].setdefault("annotations", {})[REQUEST] = step
            api.apply(server, REPOSITORIES + source["metadata"]["name"], source)
            if step == "initial":
                api.apply(server, SYNCS + sync["metadata"]["name"], sync)
            deadline = time.monotonic() + 180
            while time.monotonic() < deadline:
                alive()
                observed = observe(server, release.objects, "latest@" + release.digest)
                if observed is not None:
                    yield step, release, observed
                    break
                time.sleep(.5)
            else:
                raise TimeoutError(f"Flux did not apply {repo} {step} release")


def exercise(cache, directory, address, repo, project, published):
    objects = {native.identity(obj): obj for obj in project.objects}
    source = deepcopy(objects[(SOURCE + "/v1", "OCIRepository", NAMESPACE, RELEASE)])
    sync = objects[(GROUP + "/v1", "Kustomization", NAMESPACE, OWNER)]
    if (source["spec"] != {"url": "oci://ghcr.io/" + repo, "interval": "5m", "ref": {"tag": "latest"}}
            or sync["spec"]["sourceRef"] != {"kind": "OCIRepository", "name": RELEASE}
            or sync["spec"]["path"] != "./" or not sync["spec"]["prune"] or not sync["spec"]["wait"]):
        raise ValueError("Waddle's image release chain changed")

    def observe(server, objects, revision):
        [expected] = objects
        if native.identity(expected) != ("v1", "ConfigMap", NAMESPACE, RELEASE):
            raise ValueError("unexpected published object")
        return converged(server, expected, revision)

    users = ["lab-" + name for name in NAMES]
    with control_plane(users=users, request_timeout=30) as server:
        prepare(server, cache, RELEASE, OWNER, config_write=True)
        uid = None
        for step, release, observed in revisions(server, directory / "controllers", address, repo,
                                                  source, sync, published, observe):
            if uid is not None and observed != uid:
                raise ValueError("Flux replaced the release ConfigMap")
            uid = observed
            print(json.dumps({"fluxReconcile": step, "digest": release.digest, "objects": 1}), flush=True)
