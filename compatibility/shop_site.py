"""Relist a shop output edited between native controller runs on kind."""
import json
from pathlib import Path

from cluster import request, until
from gitops import native
from lab import require
from managed_site import bind, compile_site

DOMAIN = "shop-reactive"
NAMESPACE = "shop-staging"
REVISION = "apsides.dev/revision"


def prepare(aps, lab, image):
    entry = Path(__file__).resolve().parents[1] / "examples/reactive/program.tsx"
    plan, role = compile_site(aps, entry, lab.root / "shop", DOMAIN, NAMESPACE, "restart-and-relist")
    deployment, = [r for r in plan.ir["resources"] if r["kind"] == "Deployment"]
    spec = deployment["desired"]["spec"]
    pod = spec["template"]["spec"]
    container, = pod["containers"]
    reaction, = plan.ir["reactions"]
    require(deployment["name"] == DOMAIN and spec["replicas"] == 2 and container["image"] == image
            and not pod.get("initContainers") and not pod.get("ephemeralContainers")
            and all(r["namespace"] == NAMESPACE and r["kind"] in ("ConfigMap", "Deployment")
                    for r in plan.ir["resources"])
            and reaction["target"] == deployment["id"] and reaction["inputs"] == ["config-result"],
            "unexpected shop workload or rollout binding")
    return plan, role


def publish(server, checkout):
    # Use the generated Role and the handler's field manager for this
    # synthetic output. Signed acceptance separately runs all V8 handlers.
    data = {"FLAGS_SCHEMA": "1", "FEATURE_CHECKOUT": checkout, "FEATURE_RECOMMENDATIONS": "false"}
    obj = {"apiVersion": "v1", "kind": "ConfigMap", "data": data,
           "metadata": {"namespace": NAMESPACE, "name": "config-result"}}
    path = f"/api/v1/namespaces/{NAMESPACE}/configmaps/config-result"
    applied = server.request(path + f"?fieldManager=apsides-handler-{DOMAIN}&fieldValidation=Strict",
                             "PATCH", obj, user=DOMAIN, content_type="application/apply-patch+yaml")
    require(applied["data"] == data, "shop output edit did not land")


def ready_pods(items, revision):
    live = [p for p in items if not p["metadata"].get("deletionTimestamp")]
    if len(live) != 2:
        return None
    for pod in live:
        if (pod["metadata"].get("annotations", {}).get(REVISION) != revision or
                not any(c["type"] == "Ready" and c["status"] == "True" for c in pod["status"].get("conditions", []))):
            return None
    serving = {p["metadata"]["uid"]: p["metadata"]["name"] for p in live}
    return serving if len(serving) == 2 else None


def observe(cluster, checkout):
    resource = "deployment/" + DOMAIN
    cluster.rollout(NAMESPACE, resource)
    deployment = cluster.get(NAMESPACE, resource)
    meta = deployment["metadata"]
    revision = deployment["spec"]["template"]["metadata"]["annotations"][REVISION]

    def replicas():
        items = json.loads(cluster.k("-n", NAMESPACE, "get", "pods", "-l", "app=" + DOMAIN, "-ojson"))["items"]
        return ready_pods(items, revision)

    serving = until(replicas, "shop replicas did not reach the desired revision")
    for uid, name in serving.items():
        with cluster.forward(NAMESPACE, "pod/" + name, 8080) as port:
            require(request(port, "localhost", "/flags") == f"{uid}\n1\n{checkout}\nfalse\n".encode(),
                    "shop replica served the wrong identity or startup flags")
    require(replicas() == serving, "shop membership changed during readback")
    return meta["uid"], meta["generation"], revision, set(serving)


def exercise(cluster, binary, prepared):
    plan, role = prepared
    cluster.apply({"apiVersion": "v1", "kind": "Namespace", "metadata": {
        "name": NAMESPACE, "labels": {"pod-security.kubernetes.io/enforce": "restricted"}}})
    server = bind(cluster, role, DOMAIN)

    def sync():
        report = native.reconcile(binary, server, DOMAIN, plan)
        require(not report["blocked"] and sorted(report["applied"]) == sorted(r["id"] for r in plan.ir["resources"]),
                f"shop reconciliation did not apply every object: {report}")

    def restart(checkout):
        sync()
        return observe(cluster, checkout)

    # Only the reconciler can claim the output's metadata. As in the
    # signed controller, the producer writes data after that first sync.
    sync()
    publish(server, "true")
    original = restart("true")
    require(restart("true") == original, "restart replaced an accepted shop revision")
    # No runtime process is alive. The new data is in the API, while both
    # existing processes must still serve their original startup flags.
    publish(server, "false")
    require(observe(cluster, "true") == original, "shop rotated before the controller restarted")
    changed = restart("false")
    uid, generation, revision, pods = original
    require(changed[:2] == (uid, generation + 1) and changed[2] != revision and pods.isdisjoint(changed[3]),
            "restart did not relist the edit and replace both shop replicas once")
    require(restart("false") == changed, "replay changed the accepted shop revision")
    publish(server, "true")
    restored = restart("true")
    require(restored[:3] == (uid, generation + 2, revision) and restored[3].isdisjoint(pods | changed[3]),
            "shop rollback did not restore the starting revision on fresh Pods")
    return {"replicas": 2, "relist": "passed", "replay": "stable", "rollback": "restored"}
