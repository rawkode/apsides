"""Exercise the managed starter and reactive shop with fresh runtime processes."""
import base64
import copy
import json
import os
from pathlib import Path
import sys

from gitops import api, native
from lab import require, run

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "examples/fleet/lab"))
from control_plane import Api


def compile_site(aps, entry, artifact, domain, namespace, extra_case):
    receipt = json.loads(run([aps, "compile", "--source", entry, "--output", artifact],
                             env={**os.environ, "KUBECONFIG": os.devnull}, timeout=300))
    plan = native.Plan(json.loads((artifact / "ir.json").read_bytes()), receipt["irDigest"])
    require((plan.ir["domain"]["id"], plan.ir["domain"]["namespace"]) == (domain, namespace),
            "unexpected controller scope")
    roles = json.loads((artifact / "rbac.json").read_bytes())["items"]
    role, = [r for r in roles if r["metadata"].get("namespace") == namespace]
    require(role["kind"] == "Role" and role["metadata"]["name"] == "apsides-" + domain and
            role["metadata"]["annotations"]["apsides.dev/ir-digest"] == plan.digest,
            "expected the site's own Role")
    # These two applications have custom workload checks. Never silently
    # skip a new requirement when the compiler expands a reaction's cases.
    reaction, = plan.ir["reactions"]
    cases = json.loads((artifact / "test-plan.json").read_bytes())
    workload = [c for c in cases if c["layer"] == "workload" and c["required"]]
    require(sorted(c["scenario"] for c in workload) ==
            sorted(["accepted-write-restart", extra_case, "rollout-readiness"]) and
            all(c["reactionId"] == reaction["id"] and c["inputIds"] == reaction["inputs"] for c in workload),
            "workload checks do not cover the required reaction cases")
    return plan, role


def prepare(aps, lab, image):
    project = lab.root / "managed"
    env = {**os.environ, "KUBECONFIG": os.devnull}
    run([aps, "init", "--directory", project], env=env)
    entry = project / "program.tsx"

    def compile_level(level):
        return compile_site(aps, entry, project / level, "hello", "default", "managed-drift-repair")

    base, role = compile_level("info")
    entry.write_text(entry.read_text().replace('LOG_LEVEL: "info"', 'LOG_LEVEL: "debug"'))
    run([aps, "lock", "--source", entry, "--refresh"], env=env, timeout=300)
    head, next_role = compile_level("debug")
    expected = copy.deepcopy(base.ir["resources"])
    objects = {r["kind"]: r["desired"] for r in expected}
    require(len(expected) == 3 and set(objects) == {"ConfigMap", "Service", "Deployment"}
            and all(obj["metadata"]["namespace"] == "default" for obj in objects.values())
            and objects["ConfigMap"]["data"] == {"LOG_LEVEL": "info"}, "unexpected managed site")
    pod = objects["Deployment"]["spec"]["template"]["spec"]
    container, = pod["containers"]
    require(container["image"] == image and not pod.get("initContainers") and not pod.get("ephemeralContainers"),
            "unexpected managed image")
    objects["ConfigMap"]["data"]["LOG_LEVEL"] = "debug"
    require(head.ir["resources"] == expected and next_role["rules"] == role["rules"]
            and head.ir["reactions"] == base.ir["reactions"], "unexpected change in managed site")
    return base, head, role


def bind(cluster, role, domain):
    """Only the test administrator can install RBAC and mint the short-lived token."""
    account = "apsides-" + domain
    namespace = role["metadata"]["namespace"]
    meta = {"namespace": namespace, "name": account}
    cluster.apply({"apiVersion": "v1", "kind": "ServiceAccount", "metadata": meta,
                   "automountServiceAccountToken": False}, role,
                  {"apiVersion": "rbac.authorization.k8s.io/v1", "kind": "RoleBinding", "metadata": meta,
                   "roleRef": {"apiGroup": "rbac.authorization.k8s.io", "kind": "Role", "name": account},
                   "subjects": [{"kind": "ServiceAccount", **meta}]})
    # The kind kubeconfig has already been checked. Ask only for the public
    # cluster endpoint and CA, never the administrator's key.
    info = json.loads(cluster.k("config", "view", "--raw", "--minify", "-o", "jsonpath={.clusters[0].cluster}"))
    folder = cluster.lab.root / ("client-" + domain)
    folder.mkdir(mode=0o700)
    (folder / "ca.crt").write_bytes(base64.b64decode(info["certificate-authority-data"], validate=True))
    token = cluster.k("-n", namespace, "create", "token", account, "--duration=20m").decode().strip()
    server = Api(folder, info["server"], {domain: token}, request_timeout=30)
    for rule in role["rules"]:
        api.wait_access(server, domain, namespace, rule)
    return server


def exercise(cluster, binary, plans, ready):
    base, head, role = plans
    server = bind(cluster, role, "hello")

    def sync(plan, level):
        # Each call starts a new runtime process with no controller memory.
        report = native.reconcile(binary, server, "hello", plan)
        require(not report["blocked"] and sorted(report["applied"]) == sorted(r["id"] for r in plan.ir["resources"]),
                "managed site did not reconcile")
        require(cluster.get("default", "configmap/hello-config")["data"] == {"LOG_LEVEL": level},
                "wrong managed ConfigMap")
        deployment, pods = ready(cluster, "default", "hello", 2, budget=False)
        meta = deployment["metadata"]
        revision = deployment["spec"]["template"]["metadata"]["annotations"]["apsides.dev/revision"]
        return meta["uid"], meta["generation"], revision, set(pods)

    before = sync(base, "info")
    require(sync(base, "info") == before, "restarting the controller rotated the site")
    # Use the controller's own manager to introduce drift without transferring ownership.
    changed = copy.deepcopy(next(r["desired"] for r in base.ir["resources"] if r["kind"] == "ConfigMap"))
    changed["data"]["LOG_LEVEL"] = "drift"
    cluster.k("apply", "--server-side", "--field-manager=apsides-hello", "-f", "-", data=json.dumps(changed).encode())
    require(cluster.get("default", "configmap/hello-config")["data"] == changed["data"], "drift did not land")
    require(sync(base, "info") == before, "repair changed the application template or Pods")
    uid, generation, revision, original = before
    promoted = sync(head, "debug")
    require(promoted[:2] == (uid, generation + 1) and promoted[2] != revision and original.isdisjoint(promoted[3]),
            "promotion did not roll the existing Deployment once")
    require(sync(head, "debug") == promoted, "replaying promotion rotated the site")
    rollback = sync(base, "info")
    require(rollback[:3] == (uid, generation + 2, revision) and promoted[3].isdisjoint(rollback[3]),
            "rollback did not restore the original template")
