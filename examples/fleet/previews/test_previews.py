"""Disposable loopback API tests. Never reads the current kubeconfig."""
from concurrent.futures import ThreadPoolExecutor
from dataclasses import replace
from hashlib import sha256
import json
import os
from pathlib import Path
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import patch

FLEET = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(FLEET))
import demo
from lab.control_plane import control_plane
from previews.fixture import Gateway, bootstrap, identities
from previews.lifecycle import Grant, Previews, Pull, Retirement
from previews.resources import Hold, NS, Platform, REPO, digest, hostname, name, resources


class Source:
    """Simulated authoritative service with no webhook state."""

    def __init__(self):
        self.pulls = {}
        self.listed = []
        self.cursors = []

    def add(self, n):
        self.pulls[n] = Pull(n, 1, 1, True, f"{n:040x}", REPO, REPO)
        self.listed.append(n)
        return self.pulls[n]

    def change(self, n, **overrides):
        old = self.pulls[n]
        self.pulls[n] = replace(old, version=old.version + 1, **overrides)
        return self.pulls[n]

    def page(self, cursor):
        self.cursors.append(cursor)
        start = int(cursor or 0)
        following = start + 100
        return self.listed[start:following], str(following) if following < len(self.listed) else None

    def get(self, number):
        return self.pulls.get(number)


class PreviewTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        names = {name(n, 1) for n in range(142, 177)} | {name(n, 2) for n in (144, 145)}
        server = control_plane(identities(names))
        cls.api = server.__enter__()
        cls.addClassCleanup(server.__exit__, None, None, None)
        cls.names = names
        cls.uid = cls.api.request(NS + "/kube-system")["metadata"]["uid"]
        bootstrap(cls.api, names)

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.source = Source()
        self.now = int(time.time())
        self.gateway = Gateway(self.api, self.names)
        self.platform = Platform(self.gateway, self.uid)
        self.service = Previews(self.root, self.platform, self.source, initialize=True, clock=lambda: self.now)

    def restart(self):
        return Previews(self.root, self.platform, self.source, clock=lambda: self.now)

    def grant(self, pull):
        return Grant(pull, "example.com/shop@" + digest(pull.head), self.now + 1800)

    def provision(self, n):
        return self.service.reconcile(n, self.grant(self.source.add(n)))["target"]

    def approve(self, proposal):
        return Retirement(proposal["planDigest"], self.now + 100, fenced=True, drained=True, exclusive=True)

    def test_enrollment_compile_and_access(self):
        # Use real namespace and projection UIDs in the seven-target Rust resolver.
        registry = demo.platform_fixtures(self.root, self.root)
        registry["clusters"]["preview-01"].update(
            kubeSystemUid=self.uid, endpoint=self.api.endpoint,
            caSha256="sha256:" + sha256(self.api.ca.read_bytes()).hexdigest())
        snapshot = self.root / "snapshots/preview-01.json"
        payload = json.loads(snapshot.read_bytes())["payload"]
        payload["kubeSystemUid"] = self.uid
        demo.write(snapshot, demo.sign(self.root / "preview-01.der",
                                      "apsides.dev/environment-snapshot/v1", payload))
        targets = {f"pr-{n}": self.provision(n) for n in (142, 143)}
        registry["targets"].update(targets)
        platform = self.root / "platform.json"
        demo.write(platform, registry)
        aps = Path(os.environ.get("APS", demo.ROOT / "target/debug/aps")).resolve()
        plan = demo.run(aps, "resolve", "--catalog", demo.CATALOG, "--platform", platform,
                        "--snapshots", self.root / "snapshots")
        demo.write(self.root / "plan.json", plan)
        for target, binding in targets.items():
            ns = binding["namespace"]
            review = demo.run(aps, "compile", "--plan", self.root / "plan.json", "--target", target,
                              "--source", FLEET / "program.tsx", "--output", self.root / target)
            ir = json.loads((self.root / target / "artifact/ir.json").read_bytes())
            deployment, = (r["desired"] for r in ir["resources"] if r["kind"] == "Deployment")
            self.dry_run_pod(ns, deployment["spec"]["template"])
            self.assertEqual(review["route"]["hostname"], hostname(ns))
            route = resources(ns)[-2]
            self.assertEqual(self.api.request(route.path)["spec"]["rules"][0]["host"], hostname(ns))
            self.assertEqual(self.api.request(NS + "/" + ns)["metadata"]["uid"], binding["namespaceUid"])
            self.assertEqual(self.api.request(resources(ns)[3].path)["metadata"]["uid"],
                             binding["projectionUid"])
            for user in ("author", "provision", "observer", "router:" + ns):
                self.api.request(route.path, "DELETE", user=user, expect=(403,))
                self.api.request(NS + "/" + ns + "/secrets", user=user, expect=(403,))
            other = name(143 if ns == name(142, 1) else 142, 1)
            self.api.request(route.path, "DELETE", user="retire:" + other, expect=(403,))
            self.api.request(NS + "/" + ns, "DELETE", user="retire:" + other, expect=(403,))
            self.api.request(route.collection, "POST", route.body, user="router:" + other, expect=(403,))
            self.api.request(NS + "/default", "DELETE", user="retire:" + ns, expect=(403,))
            self.api.request(NS, "POST", resources(ns)[0].body, user="author", expect=(403,))

    def dry_run_pod(self, ns, template):
        # No service account or quota controllers run on the isolated API.
        self.api.request(NS + "/" + ns + "/serviceaccounts", "POST", {
            "apiVersion": "v1", "kind": "ServiceAccount", "metadata": {"name": "default"}})
        self.set_empty_usage(ns)
        path = NS + "/" + ns + "/pods?dryRun=All"
        body = {"apiVersion": "v1", "kind": "Pod", **template}
        body["metadata"]["name"] = "shop"
        self.api.request(path, "POST", body, expect=(201,))
        body["spec"]["containers"][0]["securityContext"]["allowPrivilegeEscalation"] = True
        rejected = self.api.request(path, "POST", body, expect=(403,))
        self.assertIn("violates PodSecurity", rejected["message"])
        self.api.request(NS + "/" + ns + "/pods/shop", expect=(404,))

    def test_pagination_missed_close_and_reopen(self):
        old = self.provision(144)
        omitted = self.provision(145)
        original = self.source.get(144)
        unrelated = self.pvc("default")
        # 101 results across two pages. PR 145 disappears from the listing but remains open.
        self.source.listed.clear()
        for number in range(1, 101):
            self.source.add(number)
        self.source.listed.append(144)
        page = self.source.page

        def changed_list(cursor):
            if cursor:
                self.source.change(144, open=False)
            return page(cursor)

        self.source.page = changed_list
        results = self.restart().scan({145: self.grant(self.source.get(145))})
        self.assertEqual(self.source.cursors, [None, "100"])
        self.assertEqual(results[145], {"target": omitted, "retirements": []})
        proposal, = results[144]["retirements"]
        self.assertEqual(proposal["status"], "review")
        approval = self.approve(proposal)
        self.source.page = page
        closed = self.source.get(144)
        for failure in (replace(approval, drained=False), replace(approval, fenced=False),
                        replace(approval, exclusive=False),
                        replace(approval, expires_at=self.now)):
            with self.assertRaises(Hold):
                self.service.reconcile(144, approvals=[failure])
        missing = self.source.pulls.pop(144)
        self.assertIn("hold", self.service.scan({}, [approval])[144])
        self.source.pulls[144] = missing
        self.source.page = lambda cursor: ([], "repeated")
        with self.assertRaisesRegex(Hold, "incomplete"):
            self.service.scan({}, [approval])
        self.source.page = page
        # A reopen cannot reuse the same lifecycle, even with a newer observation.
        self.source.change(144, open=True)
        with self.assertRaisesRegex(Hold, "stale"):
            self.service.reconcile(144, approvals=[approval])
        reopened = self.source.change(144, lifecycle=2)
        self.assertEqual(reopened.head, original.head)
        result = self.service.reconcile(144, self.grant(reopened), [approval])
        new = result["target"]
        current, = result["retirements"]
        self.assertEqual(current["status"], "review")
        self.assertNotEqual(new["namespace"], old["namespace"])
        self.api.request(resources(old["namespace"])[-1].path)  # stale approval did nothing
        self.source.pulls[144] = closed
        with self.assertRaisesRegex(Hold, "stale"):
            self.restart().reconcile(144, approvals=[approval])
        self.source.pulls[144] = reopened
        result = self.restart().reconcile(144, self.grant(reopened), [self.approve(current)])
        self.assertEqual(result["retirements"][0]["status"], "terminating")
        for resource in resources(old["namespace"])[-3:]:
            self.api.request(resource.path, expect=(404,))
        before = self.api.request(NS + "/" + old["namespace"])
        self.assertEqual(before["status"]["phase"], "Terminating")
        self.assertIn("kubernetes", before["spec"]["finalizers"])
        for live in (new, omitted):
            self.assertEqual(self.api.request(NS + "/" + live["namespace"])["metadata"]["uid"],
                             live["namespaceUid"])
            self.api.request(resources(live["namespace"])[-1].path)
        self.assertEqual(self.api.request(NS + "/default/persistentvolumeclaims/retain")["metadata"]["uid"],
                         unrelated)

    def test_expiry_fork_head_and_grant(self):
        pull = self.source.add(146)
        grant = self.grant(pull)
        for denied in (replace(grant, image="example.com/shop:latest"),
                       replace(grant, pull=replace(pull, head="a" * 40)),
                       replace(grant, expires_at=self.now + 3601)):
            with self.assertRaises(Hold):
                self.service.reconcile(146, denied)
        self.source.change(146, head_repository="other/fork")
        with self.assertRaisesRegex(Hold, "untrusted"):
            self.service.reconcile(146, self.grant(self.source.get(146)))
        self.api.request(NS + "/" + name(146, 1), expect=(404,))
        self.source.pulls[146] = pull
        old = self.service.reconcile(146, grant)["target"]
        with self.assertRaisesRegex(Hold, "same reviewed head"):
            self.service.reconcile(146, replace(grant, image="example.com/shop@" + digest("other")))
        changed = self.source.change(146, head="f" * 40)
        with self.assertRaises(Hold):
            self.restart().reconcile(146, grant)
        current = self.service.reconcile(146, self.grant(changed))["target"]
        self.assertEqual(current["namespaceUid"], old["namespaceUid"])
        self.assertNotEqual(current["preview"]["image"], old["preview"]["image"])
        self.now += 1800
        result = self.service.reconcile(146, self.grant(changed))
        self.assertIsNone(result["target"])
        approval = self.approve(result["retirements"][0])
        self.now -= 1
        with self.assertRaisesRegex(Hold, "clock regressed"):
            self.restart().reconcile(146, approvals=[approval])
        self.now += 1
        result = self.restart().reconcile(146, approvals=[approval])
        self.assertEqual(result["retirements"][0]["status"], "terminating")
        self.assertIsNone(self.service.reconcile(146, self.grant(changed))["target"])

    def close(self, n):
        self.source.change(n, open=False)
        proposal, = self.service.reconcile(n)["retirements"]
        return self.approve(proposal)

    def test_rejected_retirement_survives_restart_and_clock_regression(self):
        self.provision(176)
        approval = self.close(176)
        original = self.platform.delete
        calls = []
        self.platform.delete = lambda *args: calls.append(args)
        self.addCleanup(setattr, self.platform, "delete", original)
        self.now = approval.expires_at
        with self.assertRaisesRegex(Hold, "expired authorization"):
            self.restart().reconcile(176, approvals=[approval])
        self.now -= 1
        with self.assertRaisesRegex(Hold, "clock regressed"):
            self.restart().reconcile(176, approvals=[approval])
        self.assertEqual(calls, [])

    def test_finalizer_and_restart(self):
        ns = self.provision(147)["namespace"]
        cert = resources(ns)[4]
        self.api.request(cert.path, "PATCH", {"metadata": {"finalizers": ["lab.example/held"]}},
                         content_type="application/merge-patch+json")
        approval = self.close(147)
        for _ in range(2):
            result = self.restart().reconcile(147, approvals=[approval])
            self.assertEqual(result["retirements"][0]["status"], "terminating")
            finalizing = self.api.request(cert.path)["metadata"]
            self.assertTrue(finalizing["deletionTimestamp"])
            self.assertEqual(finalizing["finalizers"], ["lab.example/held"])
            self.assertEqual(self.api.request(NS + "/" + ns)["status"]["phase"], "Active")

    def test_replacements_during_delete(self):
        for n, index in ((148, 4), (149, 5), (150, 6)):
            with self.subTest(n=n):
                ns = self.provision(n)["namespace"]
                victim = resources(ns)[index]
                original = self.api.request(victim.path)["metadata"]
                approval = self.close(n)

                def race(path, method, data):
                    if path == victim.path and method == "DELETE":
                        self.gateway.before = None
                        self.assertEqual(data["preconditions"], {
                            k: original[k] for k in ("uid", "resourceVersion")})
                        self.api.request(path, "DELETE")
                        self.api.request(victim.collection, "POST", victim.body)

                self.gateway.before = race
                with self.assertRaisesRegex(Hold, "DELETE"):
                    self.restart().reconcile(n, approvals=[approval])
                with self.assertRaisesRegex(Hold, "replaced"):
                    self.restart().reconcile(n, approvals=[approval])
                self.assertNotEqual(original["uid"], self.api.request(victim.path)["metadata"]["uid"])
                self.assertEqual(self.api.request(NS + "/" + ns)["status"]["phase"], "Active")

    def test_namespace_compare_and_swap(self):
        ns = self.provision(151)["namespace"]
        namespace = resources(ns)[0]
        observed = self.api.request(namespace.path)["metadata"]
        # A different UID with the same resourceVersion must also fail at the server.
        with self.assertRaisesRegex(Hold, "DELETE"):
            self.platform.delete(namespace, {**observed, "uid": self.uid})
        approval = self.close(151)

        def race(path, method, data):
            if path == namespace.path and method == "DELETE":
                self.gateway.before = None
                self.assertEqual(data["preconditions"]["uid"], observed["uid"])
                self.api.request(path, "PATCH", {"metadata": {"labels": {"updated": "yes"}}},
                                 content_type="application/merge-patch+json")

        self.gateway.before = race
        with self.assertRaisesRegex(Hold, "DELETE"):
            self.service.reconcile(151, approvals=[approval])
        self.assertIsNone(self.gateway.before)
        self.assertEqual(self.api.request(namespace.path)["status"]["phase"], "Active")

    def test_interrupted_create_never_adopts_or_prunes(self):
        resource = resources(name(152, 1))[5]

        def interrupt(path, method, result):
            if method == "POST" and path == resource.collection:
                self.gateway.after = None
                raise OSError("lost response")

        self.gateway.after = interrupt
        with self.assertRaisesRegex(Hold, "POST"):
            self.provision(152)
        existing = self.api.request(resource.path)["metadata"]
        with self.assertRaisesRegex(Hold, "POST"):
            self.restart().reconcile(152, self.grant(self.source.get(152)))
        approval = self.close(152)
        with self.assertRaisesRegex(Hold, "unowned"):
            self.restart().reconcile(152, approvals=[approval])
        self.assertEqual(self.api.request(resource.path)["metadata"], existing)

    def pvc(self, ns):
        return self.api.request(NS + "/" + ns + "/persistentvolumeclaims", "POST", {
            "kind": "PersistentVolumeClaim", "apiVersion": "v1", "metadata": {"name": "retain"},
            "spec": {"accessModes": ["ReadWriteOnce"], "resources": {
                "requests": {"storage": "1Gi"}}}})["metadata"]["uid"]

    def test_foreign_volume_blocks_retirement(self):
        injected = []

        def foreign(path, method, result):
            if path == NS and method == "POST":
                injected.append(self.pvc(result["metadata"]["name"]))

        self.gateway.after = foreign
        with self.assertRaisesRegex(Hold, "foreign"):
            self.provision(153)
        ns = name(153, 1)
        approval = self.close(153)
        with self.assertRaisesRegex(Hold, "foreign"):
            self.service.reconcile(153, approvals=[approval])
        self.api.request(resources(ns)[-1].path)
        self.assertEqual(self.api.request(NS + "/" + ns + "/persistentvolumeclaims/retain")["metadata"]["uid"],
                         injected[0])

    def test_rechecks_each_delete(self):
        ns = self.provision(154)["namespace"]
        approval = self.close(154)
        closed = self.source.get(154)
        deletes = []

        def race(path, method, result):
            if method == "DELETE":
                deletes.append(path)
                self.source.change(154, lifecycle=2, open=True)

        self.gateway.after = race
        with self.assertRaisesRegex(Hold, "PR changed"):
            self.service.reconcile(154, approvals=[approval])
        self.source.pulls[154] = closed
        with self.assertRaisesRegex(Hold, "stale"):
            self.restart().reconcile(154, approvals=[approval])
        self.assertEqual(deletes, [resources(ns)[-1].path])
        self.api.request(resources(ns)[-2].path)
        self.api.request(resources(ns)[-3].path)

    def test_concurrent_quota_and_retries(self):
        count = 12
        requests = [self.grant(self.source.add(n)) for n in range(160, 160 + count)]
        ready = threading.Barrier(count)

        def race(grant):
            ready.wait(timeout=30)
            try:
                return self.service.reconcile(grant.pull.number, grant)["target"]
            except Hold as error:
                if str(error) != "fleet quota exhausted":
                    raise
                return None

        with ThreadPoolExecutor(max_workers=count) as pool:
            winners = [target for target in pool.map(race, requests) if target]
            self.assertEqual(len(winners), 4)
            self.assertEqual(len({t["namespaceUid"] for t in winners}), 4)
            self.assertEqual(len({t["dnsLabel"] for t in winners}), 4)
            for target in winners:
                ns = target["namespace"]
                quota = self.api.request(resources(ns)[1].path)["spec"]["hard"]
                self.assertEqual(quota["pods"], "4")
                self.assertEqual(quota["persistentvolumeclaims"], "0")
                policy = self.api.request(resources(ns)[2].path)["spec"]
                self.assertFalse(policy.get("egress"))
                self.assertIn("Egress", policy["policyTypes"])
            number = winners[0]["preview"]["pullRequest"]
            retry = self.grant(self.source.get(number))
            results = list(pool.map(lambda _: self.restart().reconcile(number, retry), range(4)))
            self.assertTrue(all(r["target"] == winners[0] for r in results))
        approval = self.close(number)
        self.assertEqual(self.service.reconcile(number, approvals=[approval])["retirements"][0]["status"],
                         "terminating")
        with self.assertRaisesRegex(Hold, "quota exhausted"):
            self.provision(172)
        self.api.request(NS + "/" + name(172, 1), expect=(404,))

    def test_cross_preview_host_claims_denied_at_admission(self):
        ns = name(155, 1)
        forged = {r.kind: r.body["spec"] for r in resources(name(156, 1)) if r.user == "router"}
        denied = []

        def probe(path, method, data):
            if method == "POST" and data["kind"] in forged:
                body = {**data, "spec": forged[data["kind"]]}
                status = self.api.request(path + "?dryRun=All", "POST", body,
                                          user="router:" + ns, expect=(403, 422))
                self.assertIn("preview-", status["message"])
                denied.append(data["kind"])

        self.gateway.before = probe
        self.assertEqual(self.provision(155)["namespace"], ns)
        self.assertCountEqual(denied, forged)

    def test_host_collision_and_inventory_recovery(self):
        first = self.provision(156)
        with patch("previews.lifecycle.name", return_value=first["namespace"]):
            with self.assertRaisesRegex(Hold, "host already reserved"):
                self.provision(157)
        self.api.request(NS + "/" + name(157, 1), expect=(404,))
        with self.assertRaisesRegex(Hold, "wrong cluster"):
            Previews(self.root, Platform(self.gateway, "other-system"), self.source)
        with self.assertRaisesRegex(Hold, "fleet quota"):
            Previews(self.root, self.platform, self.source, capacity=5)
        with self.assertRaises(FileExistsError):
            Previews(self.root, self.platform, self.source, initialize=True)
        self.service.path.rename(self.root / "snapshot")
        with self.assertRaisesRegex(Hold, "missing protected inventory"):
            self.restart()

    def test_abandoned_reservation_retires_only_after_confirmed_absence(self):
        def interrupt(path, method, data):
            if path == NS and method == "POST":
                raise OSError("unavailable")

        self.gateway.before = interrupt
        with self.assertRaisesRegex(Hold, "POST"):
            self.provision(158)
        self.gateway.before = None
        approval = self.close(158)
        proposal, = self.restart().reconcile(158, approvals=[approval])["retirements"]
        self.assertEqual(proposal["status"], "retired")
        self.assertFalse(self.service.reconcile(158)["retirements"])
        self.api.request(NS + "/" + name(158, 1), expect=(404,))

    def set_empty_usage(self, ns):
        quota = resources(ns)[1].path
        # No quota controller in this fixture. Supply its initial empty usage sample.
        budget = self.api.request(quota)
        hard = budget["spec"]["hard"]
        budget["status"] = {"hard": hard, "used": {key: "0" for key in hard}}
        self.api.request(quota + "/status", "PUT", budget)

    def test_storage_quota_admission(self):
        ns = self.provision(159)["namespace"]
        self.set_empty_usage(ns)
        for _ in range(50):
            result = self.api.request(NS + "/" + ns + "/persistentvolumeclaims?dryRun=All", "POST", {
                "kind": "PersistentVolumeClaim", "apiVersion": "v1", "metadata": {"name": "extra"},
                "spec": {"accessModes": ["ReadWriteOnce"], "resources": {
                    "requests": {"storage": "1Gi"}}}}, expect=(403, 201))
            if "exceeded quota: budget" in result.get("message", ""):
                self.assertIn("persistentvolumeclaims", result["message"])
                return
            time.sleep(.1)
        self.fail("storage quota admission did not enforce the zero-claim budget")

    def test_deadline_crosses_namespace_read(self):
        ns = name(173, 1)

        def delay(path, method, result):
            if method == "GET" and path == NS + "/" + ns:
                self.now += 1800

        self.gateway.after = delay
        with self.assertRaisesRegex(Hold, "expired"):
            self.provision(173)
        self.api.request(resources(ns)[1].path, expect=(404,))

    def test_untrusted_peer_does_not_block_missed_close(self):
        ns = self.provision(174)["namespace"]
        self.source.listed.clear()
        self.source.add(10)
        self.source.change(10, head_repository="other/fork")
        self.source.change(174, open=False)
        results = self.service.scan({})
        self.assertIn("untrusted", results[10]["hold"])
        proposal, = results[174]["retirements"]
        current = self.restart().scan({}, [self.approve(proposal)])
        self.assertEqual(current[174]["retirements"][0]["status"], "terminating")
        self.api.request(resources(ns)[-1].path, expect=(404,))

    def test_additive_network_policy(self):
        ns = self.provision(175)["namespace"]
        policy = resources(ns)[2]
        extra = {**policy.body, "metadata": {"name": "open"},
                 "spec": {"podSelector": {}, "policyTypes": ["Ingress"], "ingress": [{}]}}
        denied = self.api.request(policy.collection, "POST", extra, user="provision", expect=(403, 422))
        self.assertIn("preview-isolate", denied["message"])
        self.api.request(policy.collection, "POST", extra)
        with self.assertRaisesRegex(Hold, "network policy"):
            self.service.reconcile(175, self.grant(self.source.get(175)))


if __name__ == "__main__":
    unittest.main()
