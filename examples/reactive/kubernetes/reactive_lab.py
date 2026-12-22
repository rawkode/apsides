"""API side of the reactive_api Rust integration test. Private standard input/output protocol."""
from copy import deepcopy
from dataclasses import dataclass
import json
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from effects import Owners
from delivery import capacity, release
from objects import (NAMESPACE, NS, RBAC, USERS, Object, authorize, bridge, check, control_plane,
                     identity, install_route, races, refused)

CASES = json.loads((HERE.parent / "fixtures.json").read_bytes())
RELEASE = CASES["promotion"]["input"]["subjectDigest"]
BASE = "sha256:" + "b" * 64
START = int(CASES["slo"]["input"]["asOf"])


@dataclass(frozen=True)
class Record:
    key: str
    source: tuple
    output: tuple
    data: dict
    result: dict

    @property
    def pin(self):
        return self.key, self.source, self.output


class Lab:
    def __init__(self, api, ir):
        self.api, self.now = api, START
        self.calls = 0
        check((ir["domain"]["namespace"], ir["domain"]["id"], ir["domain"]["clusterBinding"]) ==
              (NS, "shop-reactive", "stg-eu"), "unexpected domain")
        check({(o["id"], o["name"], o["namespace"]) for o in ir["outputs"]} ==
              {(k + "-result", k + "-result", NS) for k in CASES}, "unexpected output grant")
        check(all(i["kind"] == "ConfigMap" and i["namespace"] == NS and not i["sensitive"]
                  and i["id"] == i["name"] for i in ir["inputs"]), "unexpected input")
        self.namespace = api.request("/api/v1/namespaces", "POST", {
            "kind": "Namespace", "apiVersion": "v1", "metadata": {"name": NS}})["metadata"]["uid"]
        base = "/apis/" + RBAC + "/v1/"
        metadata = {"name": "lab-namespace"}
        api.request(base + "clusterroles", "POST", {
            "kind": "ClusterRole", "apiVersion": RBAC + "/v1", "metadata": metadata,
            "rules": [{"apiGroups": [""], "resources": ["namespaces"], "verbs": ["get"],
                       "resourceNames": [NS]}]})
        api.request(base + "clusterrolebindings", "POST", {
            "kind": "ClusterRoleBinding", "apiVersion": RBAC + "/v1", "metadata": metadata,
            "roleRef": {"apiGroup": RBAC, "kind": "ClusterRole", "name": metadata["name"]},
            "subjects": [{"kind": "User", "apiGroup": RBAC, "name": "review"}]})

        self.inputs = {key: Object(api, "publisher", "ConfigMap", key + "-input") for key in CASES}
        self.outputs = {key: Object(api, "handler", "ConfigMap", key + "-result") for key in CASES}
        deployment, = (r["desired"] for r in ir["resources"] if r["kind"] == "Deployment")
        check(deployment["metadata"] == {"namespace": NS, "name": "shop-reactive"}, "unexpected target")
        check(deployment["spec"]["template"]["spec"]["containers"][0]["image"].endswith("@" + RELEASE),
              "wrong compiled release")
        self.rollout = Object(api, "rollout", "Deployment", "shop-reactive", spec=deployment["spec"])

    def lease(self):
        ns = self.api.request(NAMESPACE, user="review")
        check(ns["metadata"]["uid"] == self.namespace and not ns["metadata"].get("deletionTimestamp"),
              "namespace changed")

    def issue(self, key, **overrides):
        item = self.inputs[key]
        data = {**CASES[key]["input"], **overrides}
        if "sequence" in data and self.now > START:
            data.update(observedAt=str(self.now - 10), asOf=str(self.now), expiresAt=str(self.now + 290))
            if key == "canary":
                data["observedAt"] = str(self.now)
        if "sequence" in data and "data" in item.desired:
            data["sequence"] = str(int(item.desired["data"]["sequence"]) + 1)
            if "occurrenceId" in data:
                data["occurrenceId"] = data["occurrenceId"].rsplit("-", 1)[0] + "-" + data["sequence"]
        return self.publish(key, data)

    def publish(self, key, data):
        item = self.inputs[key]
        item.commit({**item.desired, "data": data}, self.lease)
        return self.invoke(key, expected=data)

    def invoke(self, key, *, expected=None):
        item, output = self.inputs[key], self.outputs[key]
        source = item.read()
        data = source["data"]
        if expected is not None:
            check(data == expected, "admitted publication changed")
        self.calls += 1
        result = bridge("invoke", id=key, data=data)
        desired = deepcopy(output.desired)
        desired["metadata"]["annotations"] = {"lab.example/input-version": identity(source)[1]}
        desired["data"] = result

        def guard():
            self.lease()
            check(identity(item.read()) == identity(source), "source moved during invocation")

        output.commit(desired, guard)
        live = output.read()
        check(live["data"] == result, "unverified output data")
        return Record(key, identity(source), identity(live), data, result)

    def validate(self, *records, subject=RELEASE):
        for record in records:
            source = self.inputs[record.key].read()
            output = self.outputs[record.key].read()
            check((identity(source), identity(output), source["data"], output["data"]) ==
                  (record.source, record.output, record.data, record.result), "stale decision")
            if record.key != "config":
                result = record.result
                check(result["scenario"] == record.key and result["policyVersion"] == "1"
                      and result["subjectDigest"] == subject
                      and all(record.data[k] == result[k] for k in (
                          "source", "sequence", "observedAt", "asOf", "expiresAt", "subjectDigest")),
                      "wrong decision binding")
                start, issued, end = (int(result[k]) for k in ("observedAt", "asOf", "expiresAt"))
                check(start <= issued <= self.now < end <= start + 300, "expired evidence")
        self.lease()

    def fixtures(self):
        for key, case in CASES.items():
            record = self.issue(key)
            self.validate(record)
            check(record.result == case["result"], "fixture mismatch")
            check(self.invoke(key) == record and self.outputs[key].writes == 1, "fixture replay wrote")
        for user, obj in [("handler", self.rollout), ("publisher", self.outputs["slo"]),
                          ("handler", self.inputs["slo"]), ("outsider", self.outputs["config"])]:
            self.api.request(obj.path, "PATCH", {}, user=user, expect=(403,),
                             content_type="application/merge-patch+json")
        self.api.request(NAMESPACE + "/secrets", user="handler", expect=(403,))

    def configure(self):
        def apply(record):
            desired = deepcopy(self.rollout.desired)
            annotations = bridge("revision", data=self.outputs["config"].read()["data"])
            desired["spec"]["template"]["metadata"]["annotations"] = annotations
            return self.rollout.commit(desired, lambda: self.validate(record))

        check(apply(self.invoke("config")), "initial revision missing")
        first = self.rollout.read()["metadata"]["generation"]
        changed = self.issue("config", checkout="off")
        check(apply(changed), "new revision missing")
        token = identity(self.rollout.read())
        check(not apply(self.invoke("config")), "identical replay wrote")
        equivalent = self.issue("config", checkout="FALSE", recommendations="false")
        check(not apply(equivalent), "equivalent revision wrote")
        check(token == identity(self.rollout.read()) and first + 1 == self.rollout.live["metadata"]["generation"],
              "unexpected Deployment writes")
        refused(lambda: apply(changed), "stale decision")
        return {"effectiveChanges": 1, "outputCheckpoints": self.outputs["config"].writes}


def main(ir_path, manifest, aps, mode):
    ir = json.loads(ir_path.read_bytes())
    check(mode in ("api", "traffic", "flux"), "unknown lab mode")
    users = list(USERS)
    if mode == "flux":
        from flux_local.binaries import PINS
        users.extend("lab-" + name for name in PINS)
    with control_plane(users) as api:
        install_route(api, manifest)
        lab = Lab(api, ir)
        if mode == "traffic":
            from routed import exercise, STABLE, IMAGES
            owners = Owners(lab, RELEASE, STABLE, images=IMAGES)
        else:
            from promotion import exercise as git_promotion
            owners = Owners(lab, RELEASE, BASE)
        authorize(api, [*lab.inputs.values(), *lab.outputs.values(), lab.rollout, *owners.objects()])
        owners.initialize()
        lab.fixtures()
        report = {"version": api.request("/version")["gitVersion"], "fixtures": len(CASES)}
        if mode == "traffic":
            report.update(exercise(owners))
        else:
            report.update(config=lab.configure(), blueGreen=owners.blue_green(), capacity=capacity(owners),
                          canary=owners.canary(), release=release(owners))
            report["gitPromotion"] = git_promotion(lab, aps, manifest.parent, flux=mode == "flux")
            report["conflicts"] = races(lab.outputs["workflow"])
        report["invocations"] = lab.calls
    print(json.dumps(report), file=sys.stderr)
    print(json.dumps({"op": "done", "report": report}), flush=True)


if __name__ == "__main__":
    main(Path(sys.argv[1]), Path(sys.argv[2]), Path(sys.argv[3]), sys.argv[4])
