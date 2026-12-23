"""Deploy the example sites only to a newly created, pinned kind cluster."""
import argparse
import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory

import autoscaling
from cluster import request, until
from gitops import native
from gitops.publication import canonical
from gitops.sources import documents
from kind_cluster import disposable_cluster
from lab import Lab, require, run, verified
import managed_site
import shop_site
import workloads
from pins import OFFLINE

ROOT = Path(__file__).resolve().parents[1]
IMAGE = ("docker.io/nginxinc/nginx-unprivileged@sha256:"
         "9b87ad3dd9f431c733f19dfb278c7eb3dba9dca381942c79818bb42f1a566a83")


def check_objects(objects, namespace, name, replicas):
    expected = {"Namespace", "Service", "Deployment", "NetworkPolicy", "PodDisruptionBudget"}
    by_kind = {o["kind"]: o for o in objects}
    require(len(objects) == len(expected) and set(by_kind) == expected, "unexpected site inventory")
    for kind, obj in by_kind.items():
        metadata = obj["metadata"]
        if kind == "Namespace":
            require(metadata["name"] == namespace and metadata["labels"].get(
                "pod-security.kubernetes.io/enforce") == "restricted", "missing Pod Security enforcement")
        else:
            require((metadata["namespace"], metadata["name"]) == (namespace, name), "unexpected site owner")
    deployment = by_kind["Deployment"]["spec"]
    selector = deployment["selector"]
    pod = deployment["template"]["spec"]
    [container] = pod["containers"]
    require(container["image"] == IMAGE and not pod.get("initContainers") and
            not pod.get("ephemeralContainers") and deployment["replicas"] == replicas, "unexpected workload")
    require(bool(selector["matchLabels"]) and by_kind["Service"]["spec"]["selector"] == selector["matchLabels"]
            and by_kind["NetworkPolicy"]["spec"]["podSelector"] == selector
            and by_kind["PodDisruptionBudget"]["spec"] == {"minAvailable": 1, "selector": selector},
            "selectors or disruption budget differ")


def stage(aps, lab, entry, build, *rules):
    env = {**os.environ, "KUBECONFIG": os.devnull}

    def cli(*args):
        return json.loads(run([aps, *args], env=env, timeout=300))

    plan = lab.root / build
    digest = cli("compile", "--source", entry, "--output", plan)["irDigest"]
    policy = cli("lint", "--artifact", plan, "--profile", "application", *rules)
    root = lab.root / (build + "-root")
    receipt = cli("render", "--artifact", plan, "--directory", root, "--expect-ir-digest", digest,
                  "--profile", "application", *rules)
    require(policy["status"] == "passed" and digest == policy["irDigest"] == receipt["irDigest"]
            and receipt["policy"] == policy,
            "site policy or publication disagrees with compiler")
    desired = cli("render", "--artifact", plan, "--format", "json")["items"]
    objects = documents(run([lab.kubectl, "kustomize", root], env=lab.env))
    require(canonical(objects) == canonical(desired), "Kustomize changed the compiled site")
    return root, digest, objects


def plans(aps, lab):
    env = {**os.environ, "KUBECONFIG": os.devnull}

    def site_plan(entry, build, namespace, name, replicas, *rules):
        root, digest, objects = stage(aps, lab, entry, build, *rules)
        check_objects(objects, namespace, name, replicas)
        return root, digest

    guard = ROOT / "examples/guardrails"
    site, _ = site_plan(guard / "program.tsx", "site", "guardrails", "site", 2, "--rules", guard / "platform/rules.ts")
    starter = lab.root / "starter"
    run([aps, "init", "--gitops", "--directory", starter], env=env)
    entry = starter / "program.tsx"
    base, _ = site_plan(entry, "before", "hello", "hello", 2)
    values = starter / "release.values.json"
    values.write_text(json.dumps({**json.loads(values.read_bytes()), "replicas": 3}) + "\n")
    preview = json.loads(run([aps, "preview", "--source", entry, "--base", lab.root / "before",
                              "--profile", "application"],
                             env=env, timeout=300))
    comparison = preview["comparison"]
    [change] = comparison["desired"]["changes"]
    require(preview["sourceLock"]["changedInputs"] == [values.name] and change["kind"] == "Deployment"
            and change["paths"] == ["/spec/replicas"] and not any(comparison["diff"]["permissions"].values()),
            "scaling changed other fields or permissions")
    run([aps, "lock", "--source", entry, "--refresh", "--values-only"], env=env, timeout=300)
    head, digest = site_plan(entry, "after", "hello", "hello", 3)
    require(preview["irDigest"] == digest, "published site differed from preview")
    return site, base, head


def ready_pods(pods, slices, expected):
    serving = {}
    for pod in pods:
        if pod["metadata"].get("deletionTimestamp"):
            continue
        if not any(c["type"] == "Ready" and c["status"] == "True" for c in pod["status"].get("conditions", [])):
            return None
        serving[pod["metadata"]["uid"]] = pod["metadata"]["name"]
    endpoints = {e["targetRef"]["uid"] for group in slices for e in group.get("endpoints", [])
                 if e["conditions"].get("ready") and not e["conditions"].get("terminating")}
    return serving if len(serving) == expected and set(serving) == endpoints else None


def apply(cluster, root, namespace, name, replicas):
    cluster.k("apply", "--server-side", "--field-manager=apsides-site-test", "-k", root)
    deployment, _ = ready(cluster, namespace, name, replicas, budget=True)
    return deployment["metadata"]["uid"], deployment["metadata"]["generation"]


def ready(cluster, namespace, name, replicas, *, budget):
    cluster.rollout(namespace, "deployment/" + name)
    deployment = cluster.get(namespace, "deployment/" + name)
    require(deployment["status"]["availableReplicas"] == deployment["spec"]["replicas"] == replicas,
            "unavailable replicas")

    return deployment, ready_service(cluster, namespace, name, replicas, budget=budget)


def ready_service(cluster, namespace, name, replicas, *, budget):
    def listed(resource, selector):
        return json.loads(cluster.k("-n", namespace, "get", resource, "-l", selector, "-ojson"))["items"]

    def healthy():
        if budget:
            pdb = cluster.get(namespace, "pdb/" + name)
            status = pdb.get("status", {})
            if (status.get("observedGeneration") != pdb["metadata"]["generation"] or
                    status.get("currentHealthy") != replicas or status.get("disruptionsAllowed") != replicas - 1):
                return None
        pods = listed("pods", "app.kubernetes.io/name=" + name)
        endpoints = listed("endpointslices", "kubernetes.io/service-name=" + name)
        return ready_pods(pods, endpoints, replicas)

    serving = until(healthy, "service endpoints or disruption budget did not converge")
    [http] = cluster.get(namespace, "service/" + name)["spec"]["ports"]
    for resource, port in [("service/" + name, http["port"])] + [("pod/" + pod, 8080) for pod in serving.values()]:
        with cluster.forward(namespace, resource, port) as local:
            require(b"nginx" in request(local, "localhost", "/"), "unexpected site response")
    return serving


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--aps", type=Path, default=ROOT / "target/debug/aps")
    parser.add_argument("--kind", choices=("create-disposable",))
    args = parser.parse_args()
    with TemporaryDirectory(prefix="aps-sites-") as temp:
        lab = Lab(Path(temp))
        lab.kubectl = verified("kubectl", OFFLINE["kubectl"][1])
        site, base, head = plans(args.aps.resolve(), lab)
        controllers, _, objects = stage(args.aps.resolve(), lab, ROOT / "examples/workloads/program.tsx", "workloads")
        job = workloads.validate(objects, IMAGE)
        scaling = autoscaling.prepare(args.aps.resolve(), lab, stage, IMAGE)
        managed = managed_site.prepare(args.aps.resolve(), lab, IMAGE)
        shop = shop_site.prepare(args.aps.resolve(), lab, IMAGE)
        report = {"renderedSites": 2, "scalePreview": "verified", "managedPlans": 2, "kind": "not requested"}
        report["workloadObjects"] = len(objects)
        report["scalingPlans"] = len(scaling)
        report["shopPlan"] = shop[0].digest
        if args.kind:
            binary = native.build()
            with disposable_cluster(lab, report, "sites") as cluster:
                apply(cluster, site, "guardrails", "site", 2)
                uid, version = apply(cluster, base, "hello", "hello", 2)
                for root, replicas, generation in ((base, 2, version), (head, 3, version + 1), (base, 2, version + 2)):
                    require(apply(cluster, root, "hello", "hello", replicas) == (uid, generation),
                            "unexpected Deployment identity or generation")
                managed_site.exercise(cluster, binary, managed, ready)
                report["shop"] = shop_site.exercise(cluster, binary, shop)
                report["workloadReplay"] = workloads.exercise(cluster, controllers, job, ready_service)
                report["horizontalScaling"] = autoscaling.exercise(cluster, scaling, ready)
                report.update(http="every replica and all six Services", scaleAndRollback=[2, 3, 2],
                              managed=["restart", "drift repair", "promotion", "replay", "rollback"])
        print(json.dumps(report))


if __name__ == "__main__":
    main()
