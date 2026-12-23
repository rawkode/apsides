"""Exercise every compiled example with the native reconciler on a private API."""

import argparse
import base64
from collections import defaultdict
import json
from pathlib import Path
import sys

from example_cases import delete_input, input_path, run_cases
from fetch import verify
from gitops import api, native, sources
from pins import EXAMPLES

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "examples/fleet/lab"))
from control_plane import control_plane


def read(path):
    return json.loads(path.read_bytes())


def projects(directory):
    report = read(directory / "examples.json")
    rows = report["results"]
    if (not rows or len(rows) != report["artifacts"] or
            len({row["artifact"] for row in rows}) != len(rows) or
            len({row["program"] for row in rows}) != report["programs"]):
        raise ValueError("missing or duplicate example results")
    # Reuse the domain identity across the initial, upgraded and cleanup plans.
    def order(row):
        return {"examples/cnpg/initial/program.tsx": -1, "examples/cnpg/cleanup/program.tsx": 1,
                "examples/fleet/signals/program.tsx": 1}.get(row["program"], 0)

    for row in sorted(rows, key=order):
        artifact = (directory / row["artifact"]).resolve(strict=True)
        if not artifact.is_relative_to(directory):
            raise ValueError("example artifact escaped the test directory")
        plan = native.Plan(read(artifact / "ir.json"), read(artifact / "manifest.json")["irDigest"])
        roles = read(artifact / "rbac.json")["items"]
        if any(r["metadata"]["annotations"]["apsides.dev/ir-digest"] != plan.digest for r in roles):
            raise ValueError("role from a different example revision")
        objects = [r["desired"] for r in plan.ir["resources"]]
        if len(objects) != row["resources"]:
            raise ValueError("inventory size changed")
        yield row["artifact"], api.Release(plan.ir["domain"]["id"], objects, plan, roles, [])


def seed(server, project, item, value):
    # Match the fixture controller's separate output field manager. No
    # Secret values from a real environment are ever read or written.
    kind = item["kind"]
    if kind not in ("ConfigMap", "Secret") or item["mode"] not in ("observed", "output"):
        raise ValueError("expected a synthetic input or handler output")
    metadata = {"name": item["name"], "namespace": item["namespace"]}
    target = input_path(item)
    if kind == "Secret":
        value = base64.b64encode(value.encode()).decode()
    obj = {"apiVersion": "v1", "kind": kind, "metadata": metadata, "data": {"EXAMPLE": value}}
    manager = "apsides-handler-" + project.name if item["mode"] == "output" else "example-input"
    server.request(target + "?fieldManager=" + manager + "&fieldValidation=Strict", "PATCH",
                   obj, user=project.name if item["mode"] == "output" else "lab-admin",
                   content_type="application/apply-patch+yaml")
    return target


def exercise(server, binary, project, cases):
    plan = project.plan
    api.bind_controller(server, project, bootstrap=True)
    foundations = [o for o in project.objects if o["kind"] in ("Namespace", "CustomResourceDefinition")]
    native.apply(binary, server, project.name, plan, foundations)
    api.establish(server, [o for o in foundations if o["kind"] == "CustomResourceDefinition"], installed=True)
    api.bind_controller(server, project, bootstrap=False)
    mappings = api.discovery(server, project.objects)
    paths = {r["id"]: api.path(r["desired"], mappings[(r["apiVersion"], r["kind"])])
             for r in plan.ir["resources"]}

    def sync():
        result = native.reconcile(binary, server, project.name, plan)
        if result["blocked"] or sorted(result["applied"]) != sorted(paths):
            raise ValueError(f"incomplete reconciliation of {project.name}: {result}")

    def capture():
        objects = {key: server.request(path) for key, path in paths.items()}
        return {key: obj["metadata"]["resourceVersion"] for key, obj in objects.items()}

    inputs = {item["id"]: item for item in plan.ir["inputs"]}
    for item in inputs.values():
        if item["mode"] == "observed":
            seed(server, project, item, "initial")
    sync()
    before = capture()
    sync()
    if before != capture():
        raise ValueError(f"unchanged plan rewrote objects in {project.name}")

    # The real API assigns the UID and increments Deployment generation.
    # A changed projection must alter the Pod template exactly once, and
    # putting back the same input must restore the original revision.
    def rollout(target):
        obj = server.request(paths[target])
        annotations = obj["spec"]["template"]["metadata"]["annotations"]
        return obj["metadata"]["uid"], obj["metadata"]["generation"], annotations["apsides.dev/revision"]

    count = missing = 0
    for reaction in plan.ir["reactions"]:
        target = reaction["target"]
        for key in reaction["inputs"]:
            item = inputs[key]
            if item["mode"] == "managed":
                continue
            endpoint = seed(server, project, item, "initial")
            sync()
            uid, generation, revision = rollout(target)
            if item["mode"] == "observed":
                # Missing data must hold the target steady. Recreating the
                # input with identical data changes its UID, not its projection.
                delete_input(server, endpoint)
                blocked = native.reconcile(binary, server, project.name, plan)
                expected = {(r["target"], key + ":missing") for r in plan.ir["reactions"] if key in r["inputs"]}
                if ({(r["target"], r["reason"]) for r in blocked["blocked"]} != expected or
                        target in blocked["applied"] or rollout(target) != (uid, generation, revision)):
                    raise ValueError(f"missing input failed to block {target}")
                seed(server, project, item, "initial")
                sync()
                if rollout(target) != (uid, generation, revision):
                    raise ValueError(f"equal input replaced a revision in {project.name}")
                missing += 1
            seed(server, project, item, "updated")
            sync()
            current = rollout(target)
            if current[:2] != (uid, generation + 1) or current[2] == revision:
                raise ValueError(f"missing or replaced rollout in {project.name}")
            sync()
            if current != rollout(target):
                raise ValueError(f"duplicate rollout in {project.name}")
            seed(server, project, item, "initial")
            sync()
            if rollout(target) != (uid, generation + 2, revision):
                raise ValueError(f"rollback failed in {project.name}")
            count += 1
    passed = run_cases(server, binary, project, paths, cases)
    return {"nativeApplyAndReadback": len(paths), "rolloutAndRollback": count, "missingInputHold": missing,
            "apiPassed": len(passed), "apiCases": passed}


def check_competing_owner(server, binary, contender):
    # The acceptance program deliberately targets the CNPG program's
    # ConfigMap. Give it the rights it would get on a clean cluster, too.
    api.bind_controller(server, contender, bootstrap=True)
    api.bind_controller(server, contender, bootstrap=False)
    [resource] = contender.plan.ir["resources"]
    endpoint = "/api/v1/namespaces/default/configmaps/api-config"
    before = server.request(endpoint)
    report = native.reconcile(binary, server, contender.name, contender.plan)
    expected = {"target": resource["id"], "inputs": [], "reason": "ownership-conflict"}
    if report != {"applied": [], "blocked": [expected]} or server.request(endpoint) != before:
        raise ValueError("second controller must be denied without changing the owned ConfigMap")


def cluster(binary, directory, releases, definitions, contender):
    users = {project.name for _, project in releases}
    if contender:
        users.add(contender.name)
    with control_plane(users=sorted(users), request_timeout=30) as server:
        if server.request("/api/v1/nodes")["items"]:
            raise RuntimeError("example API must have no worker nodes")
        if "database-demo" in users:
            api.establish(server, definitions)
        owned = {obj["metadata"]["name"] for _, p in releases for obj in p.objects if obj["kind"] == "Namespace"}
        namespaces = {r["metadata"]["namespace"] for _, p in releases for r in p.roles if r["kind"] == "Role"}
        for name in sorted(namespaces - owned - {"default", "kube-system", "kube-public"}):
            api.apply(server, "/api/v1/namespaces/" + name,
                      {"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": name}})
        results = []
        for artifact, project in releases:
            cases = read(directory / artifact / "test-plan.json")
            row = {"artifact": artifact, **exercise(server, binary, project, cases)}
            results.append(row)
            print(json.dumps({key: value for key, value in row.items() if key != "apiCases"}), flush=True)
        if contender:
            check_competing_owner(server, binary, contender)
        return server.request("/version")["gitVersion"], results


def check(directory, cache):
    # Targets like the two staging clusters deliberately reuse object names.
    # A successor reconciles on the same API, a different binding never does.
    groups = defaultdict(list)
    for artifact, project in projects(directory):
        key = project.plan.ir["domain"]["clusterBinding"]
        if project.name == "database-owner":
            key = "competing-owner-standalone"
        groups[key].append((artifact, project))
    [(_, contender)] = groups["competing-owner-standalone"]
    manifest = verify((cache / "cnpg.yaml").read_bytes(), "cnpg.yaml", EXAMPLES)
    definitions = [o for o in sources.documents(manifest) if o["kind"] == "CustomResourceDefinition"
                   and o["spec"]["names"]["kind"] in ("Cluster", "Backup")]
    if len(definitions) != 2 or "local-demo" not in groups:
        raise ValueError("expected the CloudNativePG example and both CRDs")
    binary = native.build()
    results = []
    versions = set()
    for key, releases in groups.items():
        version, rows = cluster(binary, directory, releases, definitions, contender if key == "local-demo" else None)
        versions.add(version)
        results.extend(rows)
    [version] = versions
    summary = {"server": version, "privateApis": len(groups), "artifacts": len(results),
               "competingOwner": "blocked", **{name: sum(row[name] for row in results)
               for name in ("nativeApplyAndReadback", "rolloutAndRollback", "missingInputHold", "apiPassed")}}
    print(json.dumps(summary))
    return {**summary, "results": results}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--artifacts", required=True, type=Path)
    parser.add_argument("--cache", type=Path, default=ROOT / "work/examples-api")
    args = parser.parse_args()
    evidence = check(args.artifacts.resolve(strict=True), args.cache)
    (args.artifacts / "examples-api.json").write_text(json.dumps(evidence, indent=2) + "\n")
