"""Bind real staging Service UIDs and routed observations to the signed drill."""
from copy import deepcopy
import json
from pathlib import Path
import sys

from endpoint import PODINFO, require

HERE = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(HERE / "lab"))
from exercise import NS, cli, cm_url, enroll, identity
from admission import account
from demo import run, write
from drill.fixture import Fixture, load, now

EU, US = "stg-eu", "stg-us"
APP = "shop-staging"
PATHS = {
    "ConfigMap": NS + APP + "/configmaps",
    "Service": NS + APP + "/services",
    "Deployment": "/apis/apps/v1/namespaces/" + APP + "/deployments",
}
NAMES = {"Deployment": "shop", "Service": "shop", "ConfigMap": "apsides-environment-binding"}
APPLY = "?fieldManager=aps-traffic&fieldValidation=Strict"


def objects(folder):
    ir = load(folder / "artifact" / "ir.json")
    items = ir["resources"]
    require(len(items) == 3 and {r["kind"] for r in items} == NAMES.keys(),
            "incomplete fixture resource inventory")
    result = {}
    for item in items:
        body = item["desired"]
        key = item["kind"]
        require(body["kind"] == key and body["metadata"]["namespace"] == APP and
                body["metadata"]["name"] == NAMES[key], "wrong resource identity")
        result[key] = body
    return result


def account_for(api):
    rules = [{"apiGroups": [group], "resources": kinds,
              "verbs": ["get", "list", "patch", "create"]}
             for group, kinds in [("", ["services", "configmaps"]), ("apps", ["deployments"])]]
    return account(api, "local-traffic-fixture", APP, rules)[0]


def url(kind):
    return PATHS[kind] + "/" + NAMES[kind]


def normalized(obj):
    result = deepcopy(obj)
    for key in ("creationTimestamp", "resourceVersion", "managedFields", "uid"):
        result["metadata"].pop(key, None)
    if result["kind"] == "Service":
        # New allocations in dry-run and persistence need not match.
        for key in ("clusterIP", "clusterIPs"):
            result["spec"].pop(key, None)
    return result


class Staging(Fixture):
    """The API and traffic are real. The release registry and QA remain fixtures."""

    def __init__(self, aps, output, servers):
        super().__init__(aps, output, self.enroll)
        self.servers = servers
        self.users = {}
        self.stored = {}
        self.probes = {}
        self.receipts = {}
        self.samples = {}

    def enroll(self, registry, output):
        versions = {}
        for target, api in self.servers.items():
            enroll(api, registry, output, target)
            self.users[target] = account_for(api)
        write(self.platform, registry)
        for target, api in self.servers.items():
            capture = cli(self.aps, api, output, target, "capture", "reader",
                          signing_key=self.secrets / (target + ".der"))
            write(output / "snapshots" / (target + ".json"), capture)
            versions[target] = capture["payload"]["resourceVersion"]
        return versions

    def compile(self, name, catalog):
        return super().compile(name, {**catalog, "image": PODINFO})

    def compile_us(self, name, *, previous=False, equivalent=False):
        folder = self.output / name
        folder.mkdir()
        catalog = load(self.output / "original/catalog.json")
        registry = deepcopy(self.registry)
        if previous:
            registry["targets"][US]["dnsLabel"] = "previous"
        if equivalent:
            catalog["targets"][US]["replicas"] = 3
        write(folder / "catalog.json", catalog)
        write(folder / "platform.json", registry)
        plan = run(self.aps, "resolve", "--catalog", folder / "catalog.json", "--platform",
                   folder / "platform.json", "--snapshots", self.output / "snapshots")
        write(folder / "resolution.json", plan)
        for name, entry in self.plan["targets"].items():
            same = entry["inputDigest"] == plan["targets"][name]["inputDigest"]
            require(same == (name != US or not previous), "unexpected peer impact")
        review = run(self.aps, "compile", "--plan", folder / "resolution.json", "--target", US,
                     "--source", HERE / "program.tsx", "--output", folder / US)
        current = self.original[1][US]
        require(review["candidateDigest"] == current["candidateDigest"] and
                (review["irDigest"] != current["irDigest"]) == previous, "unexpected artifact drift")
        if equivalent:
            require(plan["catalogDigest"] != self.plan["catalogDigest"], "missing distinct edit")
        return folder / US

    def live(self, target, kind):
        return self.servers[target].request(url(kind), user=self.users[target])

    def apply(self, target, folder):
        api, user = self.servers[target], self.users[target]
        prior = self.stored.get(target, {})
        expected = objects(folder)
        actual = {}
        for kind, obj in expected.items():
            body = deepcopy(obj)
            if kind in prior:
                before = prior[kind]
                require(before == self.live(target, kind), "object changed outside fixture")
                meta = before["metadata"]
                body["metadata"].update(uid=meta["uid"], resourceVersion=meta["resourceVersion"])
            else:
                listing = api.request(PATHS[kind] + "?fieldSelector=metadata.name%3D" + NAMES[kind], user=user)
                require(not listing["items"], "refusing to adopt an existing resource")
                body["metadata"]["resourceVersion"] = listing["metadata"]["resourceVersion"]
            def patch(suffix):
                return api.request(url(kind) + APPLY + suffix, "PATCH", body, user,
                                   content_type="application/apply-patch+yaml")
            dry = patch("&dryRun=All")
            result = patch("")
            require(normalized(result) == normalized(dry), "dry-run and stored result disagree")
            if kind in prior:
                require(prior[kind]["metadata"]["uid"] == result["metadata"]["uid"], "identity changed")
            require(self.live(target, kind) == result, "missing read-back")
            actual[kind] = result
        self.stored[target] = actual
        return actual

    def publish(self, target, reservation):
        api = self.servers[target]
        cm = api.request(cm_url(APP))
        cm["data"] = {"projection.json": json.dumps(reservation["projection"], separators=(",", ":"))}
        api.request(cm_url(APP), "PUT", cm, identity("publisher"))
        self.check_profile(target)

    def check_profile(self, target):
        proof = cli(self.aps, self.servers[target], self.output, target, "verify", "verifier")
        require(proof["profileDigest"] == self.plan["targets"][target]["input"]["profile"]["profileDigest"],
                "canonical profile changed")

    def observe(self, reservation):
        subject = reservation["ticket"]["subject"]
        target = subject["target"]
        if target not in self.servers:
            return super().observe(reservation)
        self.check_profile(target)
        entry = self.plan["targets"][target]
        observed = self.probes[target]()
        require(all(self.live(target, key) == obj for key, obj in self.stored[target].items()),
                "observed resource or allocation changed")
        svc = self.stored[target]["Service"]["metadata"]
        dep = self.stored[target]["Deployment"]["metadata"]
        verified = {**observed, "serviceUid": svc["uid"], "deploymentUid": dep["uid"],
                    "deploymentGeneration": dep["generation"], "ingressClass": entry["route"]["ingressClass"],
                    "inputDigest": entry["inputDigest"], "candidateDigest": entry["candidateDigest"]}
        self.receipts[target] = verified
        self.samples[target] = self.samples.get(target, 0) + 1
        at = now()
        sample = {"subject": subject, "sequence": self.samples[target], "observedAt": at,
                  "expiresAt": at + 120, "hostname": observed["hostname"], "serviceUid": svc["uid"],
                  "tlsValidUntil": observed["tlsValidUntil"], "observedCandidate": entry["candidateDigest"],
                  "observedInput": entry["inputDigest"], "observedGeneration": load(self._effect(target))["generation"],
                  "observedProfile": entry["input"]["profile"]["profileDigest"], "healthy": True,
                  "evidenceDigest": self.evidence(verified)}
        signed = self.waves.sign("observer", "target-health", sample)
        self.waves.submit({"command": "observe", "health": signed})
