"""Run the apps/v1 and batch/v1 fixtures in the same disposable single-node lab."""
import json

from cluster import until
from lab import require

NAMESPACE = "workload-kinds"
MANUAL = "daily-check-manual"


def validate(objects, image):
    job = "config-check-v1-" + image[-16:]
    expected = {
        ("Namespace", NAMESPACE), ("NetworkPolicy", "internal-http"),
        ("Service", "stable-site"), ("StatefulSet", "stable-site"), ("PodDisruptionBudget", "stable-site"),
        ("Service", "node-site"), ("DaemonSet", "node-site"), ("Job", job), ("CronJob", "daily-check"),
    }
    inventory = {(o["kind"], o["metadata"]["name"]): o for o in objects}
    require(len(objects) == len(expected) and set(inventory) == expected, "unexpected workload inventory")
    for (kind, _), obj in inventory.items():
        metadata = obj["metadata"]
        if kind == "Namespace":
            require(metadata["labels"]["pod-security.kubernetes.io/enforce"] == "restricted",
                    "missing Pod Security enforcement")
        else:
            require(metadata["namespace"] == NAMESPACE, "unexpected workload namespace")
        if kind not in ("StatefulSet", "DaemonSet", "CronJob", "Job"):
            continue
        spec = obj["spec"]
        if kind == "CronJob":
            require(spec["suspend"] is True and spec["concurrencyPolicy"] == "Forbid", "unsafe schedule")
            spec = spec["jobTemplate"]["spec"]
            require(spec == inventory[("Job", job)]["spec"], "batch templates differ")
        pod = spec["template"]["spec"]
        [container] = pod["containers"]
        require(container["image"] == image and not pod.get("initContainers") and not pod.get("ephemeralContainers")
                and not container.get("args"), "unexpected workload image or arguments")
        if kind in ("CronJob", "Job"):
            require(container.get("command") == ["nginx", "-t", "-q"] and 0 < spec["activeDeadlineSeconds"] <= 600,
                    "unexpected batch command or deadline")
        else:
            require(not container.get("command"), "unexpected server command")
    headless = inventory[("Service", "stable-site")]["spec"]
    require(headless["clusterIP"] == "None" and headless["ports"][0]["port"] == 8080 and
            inventory[("Service", "node-site")]["spec"]["internalTrafficPolicy"] == "Local",
            "unexpected workload Service routing")
    return job


def exercise(cluster, root, job, ready_service):
    def apply():
        cluster.k("apply", "--server-side", "--field-manager=apsides-site-test", "-k", root)

    def completed():
        jobs = json.loads(cluster.k("-n", NAMESPACE, "get", "jobs", "-ojson"))["items"]
        require({o["metadata"]["name"] for o in jobs} == {job, MANUAL}, "unexpected Job inventory")
        result = {}
        for obj in jobs:
            status = obj.get("status", {})
            conditions = {c["type"] for c in status.get("conditions", []) if c["status"] == "True"}
            require("Failed" not in conditions and not status.get("failed"), "configuration check failed")
            if "Complete" not in conditions or status.get("succeeded") != 1:
                return None
            result[obj["metadata"]["name"]] = obj["metadata"]["uid"]
        return result

    def snapshot():
        controllers, pods = {}, {}
        for kind, name, count in (("statefulset", "stable-site", 2), ("daemonset", "node-site", 1)):
            resource = kind + "/" + name
            cluster.rollout(NAMESPACE, resource)
            obj = cluster.get(NAMESPACE, resource)
            controllers[resource] = (obj["metadata"]["uid"], obj["metadata"]["generation"])
            status = obj["status"]
            if kind == "statefulset":
                require(status["readyReplicas"] == obj["spec"]["replicas"] == count, "missing stateful replica")
            else:
                require(status["numberReady"] == status["desiredNumberScheduled"] == count, "missing node replica")
            pods[name] = ready_service(cluster, NAMESPACE, name, count, budget=kind == "statefulset")
        require(set(pods["stable-site"].values()) == {"stable-site-0", "stable-site-1"}, "wrong Pod identities")
        cron = cluster.get(NAMESPACE, "cronjob/daily-check")
        require(cron["spec"]["suspend"] is True and not cron.get("status", {}).get("lastScheduleTime"),
                "unexpected scheduled run")
        return controllers, pods, until(completed, "configuration checks did not finish", seconds=600)

    apply()
    cluster.k("-n", NAMESPACE, "create", "job", MANUAL, "--from=cronjob/daily-check")
    first = snapshot()
    apply()
    require(snapshot() == first, "replay replaced a controller, server Pod or completed Job")
    return {"stableReplicas": 2, "nodeReplicas": 1, "completedJobs": 2, "cronJob": "manually triggered"}
