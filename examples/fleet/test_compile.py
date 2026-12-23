"""Negative controls for the two trust boundaries in fleet compile."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from demo import CATALOG, EXAMPLE, ROOT, platform_fixtures, run, write


class CompileTest(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.aps = Path(os.environ.get("APS", ROOT / "target/debug/aps")).resolve()
        self.source = self.root / "program.tsx"
        self.source.write_bytes((EXAMPLE / "program.tsx").read_bytes())
        self.lock = self.root / "apsides.lock.json"
        self.lock.write_bytes((EXAMPLE / self.lock.name).read_bytes())
        platform_fixtures(self.root, self.root)
        self.catalog = json.loads(CATALOG.read_bytes())
        self.output = self.root / "compiled"
        self.plan = self.root / "plan.json"
        self.resolve()

    def resolve(self):
        catalog = self.root / "catalog.json"
        write(catalog, self.catalog)
        plan = run(self.aps, "resolve", "--platform", self.root / "platform.json",
                   "--catalog", catalog, "--snapshots", self.root / "snapshots")
        write(self.plan, plan)
        return plan

    def change(self, before, after):
        from hashlib import sha256
        self.assertIn(before, self.source.read_text())
        self.source.write_text(self.source.read_text().replace(before, after))
        lock = json.loads(self.lock.read_bytes())
        lock["inputs"][0]["sha256"] = sha256(self.source.read_bytes()).hexdigest()
        write(self.lock, lock)
        return "sha256:" + sha256(self.lock.read_bytes()).hexdigest()

    def deny(self, part, source=None, target="qa"):
        p = subprocess.run([self.aps, "fleet", "compile", "--plan", self.plan, "--target", target,
                            "--source", source or self.source, "--output", self.output],
                           capture_output=True, text=True, check=False)
        self.assertNotEqual(p.returncode, 0)
        self.assertIn(part, p.stderr)
        self.assertFalse((self.output / "review.json").exists())

    def test_relocked_source_requires_new_review(self):
        digest = self.change("const Shop", "// different source\nconst Shop")
        self.deny("source lock differs")
        old = json.loads(self.plan.read_bytes())
        self.catalog["sources"]["application"]["lockDigest"] = digest
        self.assertNotEqual(old["candidateDigest"], self.resolve()["candidateDigest"])

    def test_symlink_entry(self):
        link = self.root / "linked.tsx"
        link.symlink_to(self.source)
        self.deny("regular source entry", link)

    def test_profile_reference_in_approved_source(self):
        pin = self.change("env: [", 'envFrom: [{configMapRef: {name: "apsides-environment"}}], env: [')
        self.catalog["sources"]["application"]["lockDigest"] = pin
        self.resolve()
        self.deny("cannot supply workload configuration")

    def test_unpaired_binding_rejected_during_ir_validation(self):
        pin = self.change('name: "apsides-environment"', 'name: "other-profile"')
        self.catalog["sources"]["application"]["lockDigest"] = pin
        self.resolve()
        self.deny("must be paired")

    def test_cluster_ownership_needs_a_separate_release(self):
        self.change('import { ConfigMap', 'import { Namespace } from "@apsides/kubernetes/core/v1.ts";\n'
                    'import { ConfigMap')
        pin = self.change("<Service", '<Namespace metadata={{name: "separate-release"}} />\n<Service')
        self.catalog["sources"]["application"]["lockDigest"] = pin
        self.resolve()
        self.deny("aps deploy or publish a static release with aps render")

    def test_preview_port_is_bound_to_the_platform_network_policy(self):
        pin = self.change("8080", "8081")
        self.catalog["sources"]["application"]["lockDigest"] = pin
        plan = self.resolve()
        target = next(key for key, entry in plan["targets"].items() if entry["stage"] == "preview")
        self.deny("service or routing request", target=target)

    def test_udp_container_port(self):
        # Exercise the fleet routing guard independently of HTTP probe validation.
        self.catalog["image"] = "example.invalid/unprobed@sha256:" + "a" * 64
        pin = self.change("containerPort: 8080", 'containerPort: 8080, protocol: "UDP"')
        self.catalog["sources"]["application"]["lockDigest"] = pin
        self.resolve()
        self.deny("service or routing request")

    def reject_root_ca(self, before, after):
        pin = self.change(before, after)
        self.catalog["sources"]["application"]["lockDigest"] = pin
        self.resolve()
        self.deny("kube-root-ca.crt is reserved")

    def test_no_managed_root_ca(self):
        self.reject_root_ca("<Service", '<ConfigMap id="bad-ca" metadata={{name: "kube-root-ca.crt", '
                            'namespace: target.namespace}} data={{key: "value"}} />\n<Service')

    def copy_reactor(self):
        for name in ("program.tsx", "refresh.ts", "apsides.lock.json"):
            (self.root / name).write_bytes((EXAMPLE / "signals" / name).read_bytes())

    def test_no_root_ca_publisher_input(self):
        self.copy_reactor()
        self.reject_root_ca('name: "catalogue"', 'name: "kube-root-ca.crt"')

    def test_no_root_ca_handler_output(self):
        self.copy_reactor()
        self.reject_root_ca('name: "catalogue-revision"', 'name: "kube-root-ca.crt"')

    def reject_rollout(self, declarations, expressions):
        self.change("Service, useConfigMap", "Service, useConfigMap, useSecret")
        self.change("maxInputs: 4", "maxInputs: 16")
        self.change("maxReactions: 2", "maxReactions: 16")
        self.change("const image:", declarations + " const image:")
        pin = self.change("<Deployment", "<Deployment rolloutOn={[" + expressions + "]}")
        self.catalog["sources"]["application"]["lockDigest"] = pin
        self.resolve()
        self.deny("at most eight observed ConfigMaps")

    def test_revision_reads_are_bounded(self):
        declarations = " ".join(f'const input{i} = useConfigMap({{name: "input-{i}"}});'
                                for i in range(9))
        self.reject_rollout(declarations, ",".join(f"input{i}.data" for i in range(9)))

    def test_verifier_never_reads_secret_data(self):
        self.reject_rollout('const key = useSecret({name: "key"});', "key.data")

    def test_tampered_lock_pin_in_review_plan(self):
        digest = self.change("const Shop", "// different source\nconst Shop")
        plan = json.loads(self.plan.read_bytes())
        plan["sources"]["application"]["lockDigest"] = digest
        write(self.plan, plan)
        self.deny("differs from frozen input or candidate")

    def test_tampered_target(self):
        plan = json.loads(self.plan.read_bytes())
        plan["targets"]["qa"]["input"]["hostname"] = "substituted.example.com"
        write(self.plan, plan)
        self.deny("differs from frozen input")

    def test_staging_configmap_permissions_match_enrollment(self):
        namespace, control = "shop-staging", "apsides-system"
        projection = "apsides-environment"
        binding = "apsides-environment-binding"
        roles = json.loads(subprocess.check_output([
            sys.executable, "-I", EXAMPLE / "platform/access.py", namespace,
        ]))["items"]
        local = [obj for obj in roles if obj["metadata"].get("namespace") == namespace]
        self.assertEqual(len(local), 4)
        for key, user, verbs in (("publish", "publisher", ["get", "update"]),
                                 ("verify", "verifier", ["get"])):
            name = "apsides-profile-" + key
            named = {obj["kind"]: obj for obj in local if obj["metadata"]["name"] == name}
            self.assertEqual(set(named), {"Role", "RoleBinding"})
            role, assignment = named["Role"], named["RoleBinding"]
            self.assertEqual(role["rules"], [{"apiGroups": [""], "resources": ["configmaps"],
                                              "resourceNames": [projection], "verbs": verbs}])
            self.assertEqual(assignment["roleRef"], {"name": name, "kind": "Role",
                                                     "apiGroup": "rbac.authorization.k8s.io"})
            self.assertEqual(assignment["subjects"], [{"kind": "ServiceAccount",
                                                       "namespace": control, "name": "profile-" + user}])

        for site in ("stg-eu", "stg-us"):
            with self.subTest(site=site):
                output = self.root / site
                run(self.aps, "compile", "--plan", self.plan, "--target", site,
                    "--source", self.source, "--output", output)
                surface = json.loads((output / "artifact/surface.json").read_bytes())
                domain = "shop-" + site
                self.assertEqual(surface["domain"], {"id": domain, "namespace": namespace,
                                                    "controlNamespace": control})
                inventory = "apsides-inventory-" + domain
                grants = [p for p in surface["permissions"] if p["resource"] == "configmaps"]
                self.assertCountEqual(grants, [
                    {"apiGroup": "", "namespace": control, "resource": "configmaps", "verbs": [
                        {"verb": "get", "names": ["apsides-activation-" + domain, inventory,
                                                  "apsides-policy-" + domain]},
                        {"verb": "update", "names": [inventory]},
                    ]},
                    {"apiGroup": "", "namespace": namespace, "resource": "configmaps", "verbs": [
                        {"verb": "create", "names": [binding]},
                        {"verb": "get", "names": [projection]},
                        {"verb": "list", "names": [projection, binding]},
                        {"verb": "patch", "names": [binding]},
                        {"verb": "watch", "names": [projection]},
                    ]},
                ])
                self.assertFalse(any(p["resource"] == "nodes" for p in surface["permissions"]))

    def test_changed_observations_do_not_change_inputs(self):
        from demo import sign
        plan = json.loads(self.plan.read_bytes())
        path = self.root / "snapshots/stg-eu.json"
        snapshot = json.loads(path.read_bytes())
        payload = snapshot["payload"]
        payload["observation"]["nodesReadySchedulable"] -= 1
        write(path, sign(self.root / "stg-eu.der", "apsides.dev/environment-snapshot/v1", payload))
        self.assertEqual(self.resolve(), plan)


if __name__ == "__main__":
    unittest.main()
