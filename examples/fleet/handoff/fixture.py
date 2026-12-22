"""Namespaced objects, actors and simulated controller status for the loopback lab."""
from time import sleep

NS = "handoff"
APP = "shop"
FLOOR, LIMIT = 4, 8
OLD = "registry.example/shop@sha256:" + "a" * 64
NEW = "registry.example/shop@sha256:" + "b" * 64
TARGET = {"apiVersion": "apps/v1", "kind": "Deployment", "name": APP}
DEPLOY = f"/apis/apps/v1/namespaces/{NS}/deployments/{APP}"
SCALE = DEPLOY + "/scale"
ROUTE = f"/api/v1/namespaces/{NS}/services/{APP}"
HPAS = f"/apis/autoscaling/v2/namespaces/{NS}/horizontalpodautoscalers"
HPA = HPAS + "/" + APP
RBAC = "rbac.authorization.k8s.io"
ROLES = f"/apis/{RBAC}/v1/namespaces/{NS}"
APPLY = "application/apply-patch+yaml"
LABELS = {"app": APP}


def rule(group, resource, verb):
    rule = {"apiGroups": [group], "resources": [resource], "verbs": [verb]}
    if verb != "list":
        rule["resourceNames"] = [APP]
    return rule


ACTORS = {
    "review": [rule("apps", "deployments", "get"), rule("apps", "deployments/scale", "get"),
               rule("", "services", "get"), rule("autoscaling", "horizontalpodautoscalers", "list")],
    "fixed": [rule("apps", "deployments", "patch")],
    "transfer": [rule("apps", "deployments/scale", "patch")],
    "release": [rule("apps", "deployments", "patch")],
    "hpa": [rule("apps", "deployments/scale", "update")],
    "monitor": [rule("apps", "deployments/status", "update"),
                rule("autoscaling", "horizontalpodautoscalers/status", "update")],
}


def enable(api, actor):
    meta = {"name": actor}
    api.request(ROLES + "/roles", "POST", {
        "apiVersion": RBAC + "/v1", "kind": "Role", "metadata": meta, "rules": ACTORS[actor]})
    api.request(ROLES + "/rolebindings", "POST", {
        "apiVersion": RBAC + "/v1", "kind": "RoleBinding", "metadata": meta,
        "roleRef": {"apiGroup": RBAC, "kind": "Role", "name": actor},
        "subjects": [{"kind": "User", "apiGroup": RBAC, "name": actor}]})


def retire(api, actor, path):
    # All previous requests are synchronous in this single-threaded fixture.
    api.request(ROLES + "/rolebindings/" + actor, "DELETE")
    for _ in range(100):
        result = api.request(path + "?dryRun=All", "PATCH", {}, user=actor,
                             content_type="application/merge-patch+json", expect=(200, 403))
        if result.get("code") == 403:
            return
        sleep(.05)
    raise AssertionError("previous actor still authorized")


def meta(obj):
    return {k: obj["metadata"][k] for k in ("uid", "resourceVersion", "name", "namespace")}


def deployment(image, name=APP):
    labels = {"app": name}
    return {"apiVersion": "apps/v1", "kind": "Deployment", "metadata": {"name": name, "namespace": NS},
            "spec": {"selector": {"matchLabels": labels}, "template": {"metadata": {"labels": labels},
                     "spec": {"containers": [{"name": APP, "image": image,
                              "resources": {"requests": {"cpu": "100m"}}}]}}}}


def scale(obj, replicas):
    return {"apiVersion": "autoscaling/v1", "kind": "Scale", "metadata": meta(obj),
            "spec": {"replicas": replicas}}


def apply(api, path, manager, doc, *, user, preview=False, expect=(200,)):
    url = path + "?fieldValidation=Strict&force=false&fieldManager=" + manager
    return api.request(url + ("&dryRun=All" if preview else ""), "PATCH", doc, user=user,
                       content_type=APPLY, expect=expect)


def seed(api, name):
    obj = deployment(OLD, name)
    obj["spec"]["replicas"] = FLOOR
    path = DEPLOY.rsplit("/", 1)[0] + "/" + name
    return apply(api, path, "delivery", obj, user="lab-admin", expect=(201,))


def scaler(api, name):
    return api.request(HPAS, "POST", {"apiVersion": "autoscaling/v2", "kind": "HorizontalPodAutoscaler",
                       "metadata": {"name": name}, "spec": {
                           "scaleTargetRef": TARGET, "minReplicas": FLOOR, "maxReplicas": LIMIT,
                           "metrics": [{"type": "Resource", "resource": {"name": "cpu",
                                        "target": {"type": "Utilization", "averageUtilization": 60}}}]}})


def ready(api, path=DEPLOY, *, user="monitor"):
    obj = api.request(path)
    count = obj["spec"]["replicas"]
    obj["status"] = {"observedGeneration": obj["metadata"]["generation"], "replicas": count,
                     "updatedReplicas": count, "readyReplicas": count, "availableReplicas": count}
    return api.request(path + "/status", "PUT", obj, user=user)


def active(api, count):
    obj = api.request(HPA)
    obj["status"] = {"currentReplicas": count, "desiredReplicas": count,
                     "conditions": [{"type": name, "status": "True", "reason": "Fixture"}
                                    for name in ("AbleToScale", "ScalingActive")]}
    if "generation" in obj["metadata"]:
        obj["status"]["observedGeneration"] = obj["metadata"]["generation"]
    return api.request(HPA + "/status", "PUT", obj, user="monitor")


def setup(api):
    api.request("/api/v1/namespaces", "POST", {"apiVersion": "v1", "kind": "Namespace",
                                               "metadata": {"name": NS}})
    for actor in ("review", "monitor", "fixed"):
        enable(api, actor)
    base = seed(api, APP)
    # The former worker uses the lifecycle manager from enrollment.
    fixed = deployment(OLD)
    fixed["spec"]["replicas"] = FLOOR
    fixed["metadata"] = meta(base)
    apply(api, DEPLOY, "delivery", fixed, user="fixed", preview=True)
    ready(api)
    route = api.request(ROUTE.rsplit("/", 1)[0], "POST", {"apiVersion": "v1", "kind": "Service",
        "metadata": {"name": APP}, "spec": {"selector": LABELS, "ports": [{"port": 80, "targetPort": 8080}]}})
    return base, route, scaler(api, APP)
