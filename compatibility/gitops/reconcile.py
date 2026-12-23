"""Exercise release, promotion and rollback with real, isolated Flux controllers."""
import hashlib
import http.client
import json
import time

from contracts import ready
from flux_local.binaries import controller_directory
from flux_local.controllers import KINDS, READ, SOURCE, controllers, rule
from pins import LIVE

from . import api, native, oci, sources
from .consumer import CONFIG, GROUP, NAMESPACE, RELEASE

NAMES = ("source-controller", "kustomize-controller")
OWNER = "infra-" + RELEASE
REPOSITORIES = f"/apis/{SOURCE}/v1/namespaces/{NAMESPACE}/ocirepositories/"
SYNCS = f"/apis/{GROUP}/v1/namespaces/{NAMESPACE}/kustomizations/"
REQUEST = "reconcile.fluxcd.io/requestedAt"


def prepare(server, cache, release, owner, *, config_write=False, extra_sources=(), extra_syncs=()):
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
        names = [name, *(extra_sources if group == SOURCE else extra_syncs)]
        rules = [rule(g, kinds, READ) for g, kinds in KINDS.items()]
        rules.extend([rule("", ["configmaps", "secrets"], READ),
                      rule("", ["events"], ["create", "patch"]),
                      rule("events.k8s.io", ["events"], ["create", "patch"]),
                      {**rule(group, [kind, kind + "/status", kind + "/finalizers"], ["patch", "update"]),
                       "resourceNames": names}])
        if group == GROUP and config_write:
            rules.append({**rule("", ["configmaps"], ["create", "patch", "update", "delete"]),
                          "resourceNames": [release]})
        api.grant(server, user, rules, namespace=NAMESPACE)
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


def revisions(server, directory, address, repo, source, sync, published, observe, *, rotation=None):
    """Accelerate just the source poll. Kustomize must notice the artifact."""
    if not address.startswith("127.0.0.1:"):
        raise ValueError("loopback registry required")
    source["spec"].update(url=f"oci://{address}/{repo}", insecure=True)
    first, second = published
    steps = [("initial", first), ("promote", second)]
    if rotation is not None:
        steps.extend([("rotate", rotation), ("restore", second)])
    steps.append(("rollback", first))
    with controller_directory(NAMES) as binaries, controllers(
            server, directory, namespace=NAMESPACE, names=NAMES, directory=binaries) as alive:
        for step, release in steps:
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


def includes(actual, desired):
    """Allow server-defaulted fields. Never drop a declared field or reorder a list."""
    if isinstance(desired, dict):
        return isinstance(actual, dict) and all(
            k in actual and includes(actual[k], value) for k, value in desired.items())
    if isinstance(desired, list):
        return isinstance(actual, list) and len(actual) == len(desired) and all(
            includes(a, b) for a, b in zip(actual, desired))
    return type(actual) is type(desired) and actual == desired


def inventory(server, objects, sync, resources, owner):
    """Match the complete Flux inventory, ownership labels and every declared field."""
    expected = []
    result = {}
    labels = {GROUP + "/name": owner, GROUP + "/namespace": NAMESPACE}
    for obj in objects:
        group, _, version = obj["apiVersion"].rpartition("/")
        meta, kind = obj["metadata"], obj["kind"]
        name, namespace = meta["name"], meta.get("namespace", "")
        expected.append((f"{namespace}_{name}_{group}_{kind}", version))
        target = api.path(obj, resources[(obj["apiVersion"], kind)])
        live = server.request(target, expect=(200, 404))
        if not isinstance(live, dict) or "metadata" not in live:
            return None
        current = live["metadata"]
        if (current.get("deletionTimestamp") or not includes(current.get("labels"), labels)
                or not includes(live, obj)):
            raise ValueError(f"Flux readback mismatch for {kind}/{name}")
        result[native.identity(obj)] = current
    entries = sync["status"].get("inventory", {}).get("entries", [])
    if (not result or len(result) != len(objects) or
            sorted((e["id"], e["v"]) for e in entries) != sorted(expected)):
        raise ValueError(f"unexpected {owner} inventory")
    return result
