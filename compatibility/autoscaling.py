"""Exercise the replica handoff with kind's real horizontal controller and no metrics service."""
import copy
import json
import os
from pathlib import Path
import shutil

from cluster import until
from lab import canonical, require, run

SOURCE = Path(__file__).resolve().parents[1] / "examples/autoscaling"
NS = "scaling"
NAME = "site"
DEPLOYMENT = "deployment/" + NAME
HANDOFF = "apsides-replica-handoff"


def prepare(aps, lab, stage, image):
    """Build every revision from its own reviewed values. Only the HPA bounds may change after handoff."""
    source = lab.root / "autoscaling"
    source.mkdir()
    for name in ("program.tsx", "release.values.json", "apsides.lock.json"):
        shutil.copyfile(SOURCE / name, source / name)
    entry = source / "program.tsx"
    values = source / "release.values.json"
    original = json.loads(values.read_bytes())
    require(original == {"image": image, "fixedReplicas": 2, "autoscale": True,
                         "minReplicas": 3, "maxReplicas": 6}, "unexpected scaling inputs")

    def revision(label, **changes):
        if changes:
            values.write_text(canonical({**original, **changes}) + "\n")
            run([aps, "lock", "--source", entry, "--refresh", "--values-only"],
                env={**os.environ, "KUBECONFIG": os.devnull})
        _, _, rendered = stage(aps, lab, entry, "scale-" + label)
        objects = {obj["kind"]: obj for obj in rendered}
        require(len(objects) == len(rendered), "duplicate scaling object")
        return objects

    active = revision("active")
    fixed = revision("fixed", autoscale=False)
    limited = revision("limited", minReplicas=2, maxReplicas=2)
    expected = {"Namespace", "Deployment", "Service", "NetworkPolicy", "PodDisruptionBudget"}
    require(set(fixed) == expected and set(active) == expected | {"HorizontalPodAutoscaler"},
            "unexpected scaling inventory")
    for kind, obj in active.items():
        meta = obj["metadata"]
        if kind == "Namespace":
            require(meta["name"] == NS and meta["labels"]["pod-security.kubernetes.io/enforce"] == "restricted",
                    "missing restricted admission")
        else:
            require((meta["namespace"], meta["name"]) == (NS, NAME), "unexpected scaling identity")
    candidate = copy.deepcopy(active)
    hpa = candidate.pop("HorizontalPodAutoscaler")["spec"]
    pod = candidate["Deployment"]["spec"]["template"]["spec"]
    [container] = pod["containers"]
    require(container["image"] == image and not pod.get("initContainers") and
            "replicas" not in candidate["Deployment"]["spec"], "expected delegated replicas and pinned image")
    candidate["Deployment"]["spec"]["replicas"] = 2
    require(canonical(fixed) == canonical(candidate), "handoff would change other fields")
    require(hpa["scaleTargetRef"] == {"apiVersion": "apps/v1", "kind": "Deployment", "name": NAME}
            and (hpa["minReplicas"], hpa["maxReplicas"]) == (3, 6), "unexpected HPA target or range")
    constrained = copy.deepcopy(active)
    constrained["HorizontalPodAutoscaler"]["spec"].update(minReplicas=2, maxReplicas=2)
    require(canonical(limited) == canonical(constrained), "range change modified other fields")
    return fixed, active, limited


def owners(deployment):
    return [(field["manager"], field["operation"], field.get("subresource", ""))
            for field in deployment["metadata"]["managedFields"]
            if "f:replicas" in field.get("fieldsV1", {}).get("f:spec", {})]


def exercise(cluster, revisions, ready):
    fixed, active, limited = revisions
    cluster.apply(*fixed.values())
    initial, _ = ready(cluster, NS, NAME, 2, budget=True)
    uid = initial["metadata"]["uid"]
    generation = initial["metadata"]["generation"]
    release_owner = ("compat-lab", "Apply", "")
    transfer_owner = (HANDOFF, "Apply", "")

    def unchanged(expected):
        live = cluster.get(NS, DEPLOYMENT)
        require((live["metadata"]["uid"], live["metadata"]["generation"], live["spec"]["replicas"]) ==
                (uid, generation, 2) and sorted(owners(live)) == sorted(expected),
                "handoff changed the count, workload identity or field owners")

    # Co-own exactly the live count before removing it from the delivery manager.
    # Otherwise Kubernetes defaults the field to one before the first HPA sync.
    unchanged([release_owner])
    transfer = {"apiVersion": "apps/v1", "kind": "Deployment",
                "metadata": {"name": NAME, "namespace": NS}, "spec": {"replicas": 2}}
    cluster.k("apply", "--server-side", "--field-manager=" + HANDOFF, "-f", "-", data=canonical(transfer).encode())
    unchanged([release_owner, transfer_owner])
    cluster.apply(active["Deployment"])
    unchanged([transfer_owner])
    ready(cluster, NS, NAME, 2, budget=True)

    # Bounds trigger real /scale writes even without metrics-server. Replaying
    # the exact owner input must not reclaim the field or alter the generation.
    hpa_uid = None
    history = [2]
    for revision, count in ((active, 3), (active, 3), (limited, 2), (active, 3)):
        cluster.apply(*revision.values())
        if count != history[-1]:
            generation += 1

        def scaled():
            obj = cluster.get(NS, DEPLOYMENT)
            return obj["spec"]["replicas"] == count and obj.get("status", {}).get("availableReplicas") == count

        until(scaled, f"HPA did not converge to {count} available replicas")
        live, _ = ready(cluster, NS, NAME, count, budget=True)
        writers = owners(live)
        require(live["metadata"]["uid"] == uid and live["metadata"]["generation"] == generation
                and len(writers) == 1 and writers[0][1:] == ("Update", "scale")
                and writers[0][0] not in (release_owner[0], HANDOFF), "unexpected scale writer or rollout")
        hpa = cluster.get(NS, "hpa/" + NAME)
        hpa_uid = hpa_uid or hpa["metadata"]["uid"]
        require(hpa_uid == hpa["metadata"]["uid"] and hpa.get("status", {}).get("lastScaleTime"),
                "missing horizontal controller evidence")
        history.append(count)
    return {"availableReplicas": history, "scaleOwner": writers[0][0], "trigger": "bounds"}
