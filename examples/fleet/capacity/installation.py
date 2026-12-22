"""Install a preview-only fleet using the same platform profile and role definitions."""
from datetime import datetime, timezone
from hashlib import sha256
import json
import os
from pathlib import Path
import subprocess
import sys
import time

from measure import batch, elapsed
from observer import require

FLEET = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(FLEET), str(FLEET / "lab")]
import demo
from exercise import CONTROL, PROFILE, USERS, cm_url, create, identity, resources, role_label, wait_admission

CLUSTER = "preview-01"


def watcher(key):
    return "observe-" + key


def grant(server, target, ns):
    group = "rbac.authorization.k8s.io"
    url = f"/apis/{group}/v1/namespaces/{ns}/"
    metadata = {"name": "observe"}
    server.request(url + "roles", "POST", {
        "apiVersion": group + "/v1", "kind": "Role", "metadata": metadata,
        "rules": [{"verbs": ["list", "watch"], "resources": ["configmaps"],
                   "apiGroups": [""], "resourceNames": [PROFILE]}]})
    server.request(url + "rolebindings", "POST", {
        "apiVersion": group + "/v1", "kind": "RoleBinding", "metadata": metadata,
        "roleRef": {"apiGroup": group, "kind": "Role", "name": "observe"},
        "subjects": [{"kind": "User", "apiGroup": group, "name": watcher(target)}]})
    for suffix in ("", "?watch=true&timeoutSeconds=1"):
        server.request("/api/v1/namespaces/" + ns + "/configmaps" + suffix,
                       user=watcher(target), expect=(403,))


class Installation:
    def __init__(self, server, keys, aps, budget):
        self.server, self.keys, self.aps, self.budget = server, keys, aps, budget
        self.dir = server.folder
        self.platform = self.dir / "platform.json"
        self.targets = {}
        self.refused = []
        self.inputs = ["--platform", self.platform, "--snapshots", self.dir / "live",
                       "--catalog", self.dir / "catalog.json"]
        registry = demo.platform_fixtures(self.dir, self.dir)
        cluster = registry["clusters"][CLUSTER]
        snapshot = json.loads((self.dir / "snapshots" / (CLUSTER + ".json")).read_bytes())["payload"]
        server.apply(FLEET / "platform/profiles.yaml")
        _, source = create(server, CONTROL, {
            "profile.json": json.dumps(snapshot["profile"]),
            "observations.json": json.dumps(snapshot["observation"])})
        role_label(server, CONTROL, "source")
        wait_admission(server)
        cluster.update(endpoint=server.endpoint, caSha256="sha256:" + sha256(server.ca.read_bytes()).hexdigest(),
                       kubeSystemUid=server.request("/api/v1/namespaces/kube-system")["metadata"]["uid"],
                       sourceUid=source)
        binding = registry["targets"]["pr-142"]
        registry.update(clusters={CLUSTER: cluster}, targets={})
        for target in keys:
            number = int(target.removeprefix("pr-"))
            ns = "shop-" + target + "-" + demo.digest(["example/shop", number, 1])[7:19]
            ns_uid, uid = create(server, ns, None)
            role_label(server, ns, "projection")
            grant(server, target, ns)
            self.targets[target] = (ns, uid, server.identities[watcher(target)])
            preview = {"pullRequest": number, "lifecycle": 1, "head": f"{number:040x}",
                       "image": "example.com/shop@" + demo.digest(target), "expiresAt": int(time.time()) + 3600}
            registry["targets"][target] = dict(binding, namespace=ns, domain=ns, dnsLabel=ns, preview=preview,
                                               namespaceUid=ns_uid, projectionUid=uid)
        demo.write(self.platform, registry)
        access = self.dir / "access.json"
        demo.write(access, resources([item[0] for item in self.targets.values()]))
        server.apply(access)
        for user in ("reader", "verifier", "publisher"):
            (self.dir / user).write_text(server.identities[identity(user)])
        catalog = json.loads(demo.CATALOG.read_bytes())
        catalog.update(targets={target: {} for target in keys}, environments={"preview": {}})
        demo.write(self.dir / "catalog.json", catalog)

    def invoke(self, *args, stale=False):
        command = [self.aps, "fleet", *args]
        result = subprocess.run(command, timeout=self.budget["cliTimeoutSeconds"], capture_output=True,
                                env={**os.environ, "TOKIO_WORKER_THREADS": "2"})
        require(not any(t.encode() in result.stderr + result.stdout for t in self.server.identities.values()),
                "credential exposed")
        if stale:
            self.refused.append(result.returncode != 0 and b"lags" in result.stderr)
            require(self.refused[-1], "expected projection lag refusal")
            return
        require(not result.returncode, "CLI failed during " + args[0])
        return json.loads(result.stdout)

    def live(self, action, target=None, stale=False):
        role = {"capture": "reader", "project": "publisher", "verify": "verifier"}[action]
        args = [action, "--cluster", CLUSTER, "--platform", self.platform, "--ca", self.server.ca,
                "--token-file", self.dir / role]
        if target:
            args.extend(["--target", target])
        if action != "verify":
            args.extend(["--signing-key", self.dir / (CLUSTER + ".der")])
        return self.invoke(*args, stale=stale)

    def builds(self):
        (self.dir / "live").mkdir()
        demo.write(self.dir / "live" / (CLUSTER + ".json"), self.live("capture"))
        plan = self.invoke("resolve", *self.inputs)
        frozen = self.dir / "plan.json"
        demo.write(frozen, plan)

        def compile_target(target):
            start = time.monotonic()
            review = self.invoke("compile", "--plan", frozen, "--source", FLEET / "program.tsx",
                                 "--target", target, "--output", self.dir / target)
            require(review["inputDigest"] == plan["targets"][target]["inputDigest"], "changed build")
            return {"durationMs": elapsed(start), "irDigest": review["irDigest"]}

        return batch(self.keys, self.budget["workers"], compile_target)

    def publish(self):
        return batch(self.keys, self.budget["workers"], lambda key: self.live("project", key))

    def change(self, generation):
        url = cm_url(CONTROL)
        user = identity("telemetry")
        cm = self.server.request(url, user=user)
        observation = json.loads(cm["data"]["observations.json"])
        observation.update(nodesReadySchedulable=1 + generation % 4,
                           observedAt=datetime.now(timezone.utc).isoformat())
        cm["data"]["observations.json"] = json.dumps(observation)
        version = self.server.request(url, "PUT", cm, user=user)["metadata"]["resourceVersion"]
        self.live("verify", self.keys[0], stale=True)
        published = self.publish()
        require(all(item["sourceVersion"] == version and item["nodesReadySchedulable"] ==
                    observation["nodesReadySchedulable"] for item in published.values()), "bad publication")
        return published
