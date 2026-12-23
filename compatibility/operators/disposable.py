"""Explicit opt-in only. No kubeconfig input, default context, or existing cluster."""
import json
import secrets
import subprocess
import time

from cluster import until
from fixtures import CLUSTER_SCOPED, PEER, custom, overlay, target, validate
from lab import canonical, digest, documents, require, run
from kind_cluster import disposable_cluster
from probes import b64, probe

def stream(docs):
    return b"\n---\n".join(canonical(d).encode() for d in docs)


def helm(c, chart, *args, data=b""):
    _, _, config, _, context = c.prefix
    return run([c.lab.helm, *args, "--kubeconfig", config, "--kube-context", context, "-n", chart],
               data=data, env=c.lab.env, timeout=420)


def inventory(c, chart, docs, *, removed=False):
    # Resolve all implicit Helm namespaces. Include explicit kube-system RBAC.
    def explicit(doc):
        if doc["kind"] in CLUSTER_SCOPED:
            return doc
        return {**doc, "metadata": {"namespace": chart, **doc["metadata"]}}

    manifest = [d for d in docs if "helm.sh/hook" not in d["metadata"].get("annotations", {})]
    if not removed:
        actual = documents(helm(c, chart, "get", "manifest", chart))
        require(sorted(map(canonical, actual)) == sorted(map(canonical, manifest)), "Helm manifest mismatch")
        if len(manifest) != len(docs):
            hooks = documents(helm(c, chart, "get", "hooks", chart))
            require(sorted(map(canonical, actual + hooks)) == sorted(map(canonical, docs)), "Helm hook mismatch")
    # Hook resources are configured for deletion on success.
    observed = c.k("get", "-f", "-", "--ignore-not-found", "-o", "name",
                   data=stream(map(explicit, docs if removed else manifest)), timeout=150)
    require(len(observed.splitlines()) == (0 if removed else len(manifest)), "incomplete release or leftover")


def observe(c, chart, docs, revision, password, uid):
    plan = validate(chart, docs, revision)
    resource = "deploy/" + target(chart)
    c.rollout(chart, resource)
    candidate = {**plan, "metadata": {**plan["metadata"], "name": "admission-probe"}}
    preview = json.loads(c.k("-n", chart, "create", "--dry-run=server", "-ojson", "-f", "-",
                             data=stream([candidate])))
    deploy = c.get(chart, resource)
    md = deploy["metadata"]
    require(not uid or md["uid"] == uid, "unplanned Deployment replacement")
    require(not any(m["manager"].startswith("apsides-") for m in md["managedFields"]), "peer takeover")
    require(deploy["spec"] == preview["spec"], "observed Deployment differs from admission")
    require(md["generation"] == deploy["status"]["observedGeneration"] and
            deploy["status"].get("availableReplicas") == plan["spec"]["replicas"], "stale Deployment")
    inventory(c, chart, docs)
    outcome = probe(c, chart, revision, password)
    again = c.get(chart, resource)
    require(again["metadata"]["uid"] == md["uid"] and again["metadata"]["generation"] == md["generation"],
            "Deployment changed during application check")
    return {"uid": md["uid"], "generation": md["generation"], "renderedSpec": digest(plan["spec"]),
            "admissionSpec": digest(preview["spec"]), "observedSpec": digest(deploy["spec"]),
            "revision": revision, "application": outcome}


def conflict(c, chart, deployment, peer):
    for doc, manager, field in [
        ({"apiVersion": "apps/v1", "kind": "Deployment", "metadata": {"name": deployment},
          "spec": {"replicas": 99}}, PEER, b"replicas"),
        ({**peer, "data": {"profile": "unapproved"}}, "foreign-partner", b"profile"),
    ]:
        result = subprocess.run([*c.prefix, "-n", chart, "apply", "--server-side", "--dry-run=server",
                                 "--field-manager=" + manager, "-f", "-"], env=c.lab.env, capture_output=True,
                                input=stream([doc]), timeout=60)
        require(result.returncode and b"conflict" in result.stderr.lower() and field in result.stderr,
                "expected competing field manager conflict")


def restart(c, chart, docs, revision):
    plan = validate(chart, docs, revision)
    labels = plan["spec"]["selector"]["matchLabels"]
    selector = ",".join(k + "=" + v for k, v in labels.items())

    def ready():
        pods = json.loads(c.k("-n", chart, "get", "pods", "-l", selector, "-ojson"))["items"]
        return [p["metadata"] for p in pods if not p["metadata"].get("deletionTimestamp") and any(
            r["type"] == "Ready" and r["status"] == "True" for r in p.get("status", {}).get("conditions", []))]

    old, = ready()
    c.k("-n", chart, "delete", "pod/" + old["name"], "--wait=true")
    until(lambda: any(p["uid"] != old["uid"] for p in ready()), "no ready replacement Pod")
    if custom(chart, revision):
        # Require new work after restart. An old Ready condition alone is insufficient.
        c.k("-n", chart, "delete", "secret/sample", "--wait=true")


def exercise(c, chart, case):
    row, peer = case["row"], case["peer"]
    row.update(sync="failed", observations={})
    c.k("create", "namespace", chart)
    password = secrets.token_urlsafe(32)
    if chart == "grafana":
        c.apply({"apiVersion": "v1", "kind": "Secret", "metadata": {"name": "lab-admin", "namespace": chart},
                 "data": {"admin-user": b64("admin"), "admin-password": b64(password)}})
    c.k("apply", "--server-side", "--field-manager=" + PEER, "-f", "-", data=stream([peer]))
    baseline = c.get(chart, "cm/" + PEER)
    require(baseline["data"] == peer["data"], "wrong peer payload")
    uid, generation = None, 0
    name = target(chart)
    for phase, index in [("sync", 0), ("upgrade", 1), ("conflict", 1),
                         ("restart", 1), ("drift", 1), ("rollback", 0)]:
        row[phase] = "failed"
        docs, revision = case["plans"][index], case["revisions"][index]
        samples = custom(chart, revision)
        if phase == "conflict":
            conflict(c, chart, name, peer)
        elif phase == "restart":
            restart(c, chart, docs, revision)
        else:
            if phase == "drift":
                # Helm has no continuous control loop. Prove the fault, then explicitly repair it.
                c.patch(chart, "deploy/" + name, {"spec": {"replicas": 0}})
                until(lambda: c.get(chart, "deploy/" + name)["status"].get("replicas", 0) == 0,
                      "failed to inject scale drift")
            wait = ["--wait", "--timeout", "5m"]
            if phase == "rollback":
                helm(c, chart, "rollback", chart, "1", *wait)
            else:
                action = ["install"] if phase == "sync" else ["upgrade", "--reset-values"]
                helm(c, chart, *action, chart, c.lab.root / (chart + ".tgz"), "-f", "-", *wait,
                     data=canonical(overlay(chart, revision)).encode())
            if samples and phase != "drift":
                c.apply(*samples)
        check = observe(c, chart, docs, revision, password, uid)
        if phase in ("conflict", "restart"):
            require(check["generation"] == generation, "unexpected concurrent Deployment edit")
        else:
            require(check["generation"] > generation, "no Deployment transition")
        generation = check["generation"]
        uid = check["uid"]
        require(c.get(chart, "cm/" + PEER) == baseline, "unintended change to peer")
        row["observations"][phase] = check
        row[phase] = "passed"
    # A bounded quiet window can catch repeated writes, never prove indefinite stability.
    row["quiescence"] = "failed"
    for _ in range(3):
        time.sleep(5)
        md = c.get(chart, "deploy/" + name)["metadata"]
        require((md["uid"], md["generation"]) == (uid, generation) and c.get(chart, "cm/" + PEER) == baseline,
                "unexpected reconciliation after rollback")
    row["quiescence"] = "passed"
    row["teardown"] = "failed"
    if samples:
        c.k("-n", chart, "delete", "--wait=true", "-f", "-", data=stream(reversed(samples)))
        until(lambda: not c.get(chart, "secret/sample"), "generated Secret not collected")
    helm(c, chart, "uninstall", chart, "--wait", "--timeout", "5m")
    inventory(c, chart, docs, removed=True)
    require(c.get(chart, "cm/" + PEER) == baseline, "peer removed by partner teardown")
    c.k("delete", "namespace", chart, "--wait=true", "--timeout=180s", "--request-timeout=190s", timeout=200)
    row["teardown"] = "passed"


def check_kind(l, cases, report):
    with disposable_cluster(l, report, "ops") as c:
        for chart, case in cases.items():
            exercise(c, chart, case)
