"""Bind real staging Service UIDs and routed observations to the signed drill."""
from copy import deepcopy
import json
from pathlib import Path
import sys

from endpoint import PODINFO, StaleConfiguration, config_digest, require, workload

HERE = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(HERE / "lab"))
from exercise import CONTROL, NS, cli, cm_url, enroll, identity
from admission import account
from demo import digest, run, write
from drill.fixture import Fixture, lab_observer, load, now

EU, US = "stg-eu", "stg-us"
APP = "shop-staging"
PATHS = {
    "ConfigMap": NS + APP + "/configmaps",
    "Service": NS + APP + "/services",
    "Deployment": "/apis/apps/v1/namespaces/" + APP + "/deployments",
}
NAMES = {"Deployment": "shop", "Service": "shop", "ConfigMap": "apsides-environment-binding"}
APPLY = "?fieldManager=aps-traffic&fieldValidation=Strict"


def unique(items):
    data = dict(items)
    require(len(data) == len(items), "duplicate IR key")
    return data


def objects(folder, pin):
    with (folder / "artifact/ir.json").open("rb") as source:
        raw = source.read(1_048_577)
    require(len(raw) <= 1_048_576, "oversized IR")
    ir = json.loads(raw, object_pairs_hook=unique)
    require(digest(ir) == pin, "IR differs from approved digest")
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

    def __init__(self, aps, output, servers, *, account=account_for, rotation=None):
        super().__init__(aps, output, self.enroll, rotation=rotation)
        self.servers = servers
        self.account = account
        self.users = {}
        self.previous = None
        self.applied = {}
        self.stored = {}
        self.probes = {}
        self.receipts = {}
        self.samples = {}
        self.artifacts = self.output / "original"

    def enroll(self, registry, output):
        observers = {}
        for target, api in self.servers.items():
            enroll(api, registry, output, target)
            uid = registry["clusters"][target]["sourceUid"]
            observers[target] = lab_observer(api, cm_url(CONTROL), uid, user=identity("telemetry"))
        return observers

    def capture(self):
        super().capture()
        for target, api in self.servers.items():
            capture = cli(self.aps, api, self.output, target, "capture", "reader",
                          signing_key=self.secrets / (target + ".der"))
            observed = self.snapshots[target]["payload"]
            require({**capture["payload"], "capturedAt": observed["capturedAt"]} == observed,
                    "reader did not capture the published staging profile")
            write(self.output / "snapshots" / (target + ".json"), capture)
            self.snapshots[target] = capture

    def prepare_candidates(self):
        super().prepare_candidates()
        if self.rotation:
            self.capture()
            self.compile_us("previous", previous=True)
            self.capture()
            self.equivalent = self.compile_us("equivalent", equivalent=True)
        for target, api in self.servers.items():
            self.users[target] = self.account(api)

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
        for name, entry in self.original[0]["targets"].items():
            same = entry["inputDigest"] == plan["targets"][name]["inputDigest"]
            require(same == (name != US or not previous), "unexpected peer impact")
        review = run(self.aps, "compile", "--plan", folder / "resolution.json", "--target", US,
                     "--source", HERE / "program.tsx", "--output", folder / US)
        current = self.original[1][US]
        require(review["candidateDigest"] == current["candidateDigest"] and
                (review["irDigest"] != current["irDigest"]) == previous, "unexpected artifact drift")
        if previous:
            self.previous = (folder / US, review["irDigest"])
        if equivalent:
            require(plan["catalogDigest"] != self.original[0]["catalogDigest"], "missing distinct edit")
        return folder / US

    def live(self, target, kind):
        return self.servers[target].request(url(kind), user=self.users[target])

    def ticket(self, target):
        state = self.waves.read()["progress"][target]
        ticket = state.get("pending") or state.get("committed", {}).get("ticket")
        require(ticket is not None, "no witnessed staging authority")
        subject = ticket["subject"]
        entry = self.plan["targets"][target]
        require(subject["target"] == target and subject["reviewDigest"] == self.review_digest and
                subject["candidateDigest"] == entry["candidateDigest"] and
                subject["inputDigest"] == entry["inputDigest"], "wrong witnessed release")
        return ticket

    def baseline(self, folder):
        require(self.previous and folder == self.previous[0] and not self.stored and
                not self.waves.read()["progress"][US], "late or unreviewed baseline")
        return self._apply(US, folder, self.previous[1])

    def apply(self, target, folder):
        pin = self.ticket(target)["subject"]["release"]["irDigest"]
        self.check_profile(target)
        return self._apply(target, folder, pin)

    def _apply(self, target, folder, pin):
        api, user = self.servers[target], self.users[target]
        prior = self.stored.get(target, {})
        expected = objects(folder, pin)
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
        self.applied[target] = (folder, pin)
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

    def service_identity(self, target):
        if target not in self.servers:
            return super().service_identity(target)
        live = self.live(target, "Service")
        require(live == self.stored[target]["Service"], "committed Service changed")
        return live["metadata"]["uid"]

    def observe(self, reservation):
        subject = reservation["ticket"]["subject"]
        if subject["target"] in self.servers:
            require(reservation["ticket"] == self.ticket(subject["target"]), "wrong ticket")
        self.observe_subject(subject)

    def observe_subject(self, subject):
        target = subject["target"]
        if target not in self.servers:
            return super().observe_subject(subject)
        state = self.waves.read()["progress"][target]
        admitted = state.get("revalidation") or state["committed"]["ticket"]
        require(admitted["subject"] == subject and subject["reviewDigest"] == self.review_digest,
                "health does not match the latest subject")
        entry = self.plan["targets"][target]
        folder, pin = self.applied[target]
        require(subject["release"]["irDigest"] == pin, "observed the wrong applied release")
        approved = objects(folder, pin)
        objects(self.artifacts / target, pin)
        host = entry["route"]["hostname"]
        count, values, _ = workload(approved["Deployment"], target, host)
        expected = config_digest(values["PODINFO_UI_MESSAGE"])
        failure = None
        try:
            self.check_profile(target)
            observed = self.probes[target]()
            actual = observed["replicaConfigSha256"]
            require(len(actual) == count and set(actual.values()) == {expected},
                    "loaded config differs from approved IR")
            self.check_profile(target)
            require(all(self.live(target, key) == obj for key, obj in self.stored[target].items()),
                    "observed resource or allocation changed")
        except StaleConfiguration as error:
            failure = error
            observed = {**error.report, "failure": "staleConfig"}
        except Exception as error:
            # Any failed observation must displace green, including an API read
            # failure or a malformed response. Record no untrusted error text.
            # Re-raise only after the journal has acknowledged the negative.
            failure = error
            observed = {"hostname": host, "failure": "probe", "tlsValidUntil": 0}
        svc = self.stored[target]["Service"]["metadata"]
        dep = self.stored[target]["Deployment"]["metadata"]
        verified = {**observed, "expectedConfigSha256": expected, "irDigest": pin,
                    "serviceUid": svc["uid"], "deploymentUid": dep["uid"],
                    "deploymentGeneration": dep["generation"], "ingressClass": entry["route"]["ingressClass"],
                    "inputDigest": entry["inputDigest"], "candidateDigest": entry["candidateDigest"]}
        self.samples[target] = self.samples.get(target, 0) + 1
        at = now()
        verified.update(reviewRevision=subject["revision"], reviewDigest=subject["reviewDigest"],
                        observationSequence=self.samples[target], observedAt=at, expiresAt=at + 120)
        receipt = {**verified, "evidenceDigest": self.evidence(verified)}
        sample = {"subject": subject, "sequence": self.samples[target], "observedAt": at,
                  "expiresAt": at + 120, "hostname": observed["hostname"], "serviceUid": svc["uid"],
                  "tlsValidUntil": observed["tlsValidUntil"], "observedCandidate": entry["candidateDigest"],
                  "observedInput": entry["inputDigest"], "observedGeneration": load(self._effect(target))["generation"],
                  "observedProfile": entry["input"]["profile"]["profileDigest"], "healthy": failure is None,
                  "evidenceDigest": receipt["evidenceDigest"]}
        signed = self.waves.sign("observer", "target-health", sample)
        self.waves.submit({"command": "observe", "health": signed})
        self.receipts[target] = receipt
        if failure is not None:
            raise failure
