"""Offline delivery and admission drill using temporary, synthetic authorities."""
import argparse
import base64
from concurrent.futures import ThreadPoolExecutor
from copy import deepcopy
import json
from pathlib import Path
import sys
import tempfile
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
from journal import Journal, attestation, load, now, require, timed
from demo import CATALOG, EXAMPLE, ROOT, digest, platform_fixtures, run, synthetic_observation, write

WAVE_KEYS = ("review", "production", "observer", "recovery", "retention", "checkpoint")
FENCE_KEYS = ("membership", "observer", "review", "activation", "writer", "publisher",
              "drain", "recovery", "checkpoint")


def allocation(registry_uid, sequence):
    """Mirror deploy::allocation_names. Rust validates each submitted identity."""
    encoded = base64.b32encode(uuid.UUID(registry_uid).bytes).decode().lower().rstrip("=")
    digits = ""
    while sequence:
        sequence, digit = divmod(sequence, 36)
        digits = "0123456789abcdefghijklmnopqrstuvwxyz"[digit] + digits
    return encoded + "-" + digits


def lab_observer(server, path, uid, *, user="lab-admin"):
    """Publish synthetic telemetry on the private API and read its actual version."""
    def observe(profile):
        source = server.request(path, user=user)
        require(source["metadata"]["uid"] == uid and json.loads(source["data"]["profile.json"]) == profile,
                "lab profile changed while compiling")
        observation = synthetic_observation(profile, now())
        source["data"]["observations.json"] = json.dumps(observation)
        server.request(path, "PUT", source, user=user)
        readback = server.request(path, user=user)
        require(readback["metadata"]["uid"] == uid and readback["data"] == source["data"],
                "lab telemetry readback differs")
        return readback["metadata"]["resourceVersion"], observation
    return observe


class Fixture:
    """Use as a context manager so the example's signing keys are always discarded."""

    def __init__(self, aps, output, prepare=None, *, source=EXAMPLE / "program.tsx", catalog=CATALOG,
                 rotation=None):
        self.aps = Path(aps).resolve()
        self.output = Path(output).resolve()
        self.prepare = prepare
        self.rotation = rotation
        self.source = Path(source).resolve()
        self.catalog = Path(catalog).resolve()
        self.fences = {}
        self.projections = {}
        self.baselines = {}
        self.next_sequences = {}
        self.revision = 0

    def __enter__(self):
        self.output.mkdir(mode=0o700, parents=True, exist_ok=True)
        require(not any(self.output.iterdir()), "choose a fresh output directory")
        self._temporary = tempfile.TemporaryDirectory()
        self.secrets = Path(self._temporary.name)
        try:
            self._initialize()
            return self
        except BaseException:
            self._temporary.cleanup()
            raise

    def __exit__(self, *_):
        self._temporary.cleanup()

    def _initialize(self):
        (self.output / "effect").mkdir()
        (self.output / "evidence").mkdir()
        self.registry = platform_fixtures(self.output, self.secrets)
        self.platform = self.output / "platform.json"
        self.observers = self.prepare(self.registry, self.output) if self.prepare else {}
        write(self.platform, self.registry)
        self.snapshots = {}
        self.capture()
        self.original = self.compile("original", load(self.catalog))
        self.prepare_candidates()
        # Compilation may exceed a projection or checkpoint lifetime. Start
        # the delivery clock with new evidence for the same reviewed inputs.
        self.capture()
        self.check_resolution(self.original[0], self.output / "original/catalog.json")
        self.waves = Journal(self, "waves", "delivery", {
            "fleetId": "shop-test", "repository": self.registry["repository"],
            "application": self.registry["application"], "targets": self.registry["targets"],
            "maxParallel": 2, "healthTtlSeconds": 180, "rollbackWindowSeconds": 3600,
        }, WAVE_KEYS)
        self.review(self.original)

    def capture(self):
        for name, cluster in self.registry["clusters"].items():
            path = self.output / "snapshots" / (name + ".json")
            sample = load(path)["payload"]
            if name in self.observers:
                version, observation = self.observers[name](sample["profile"])
            else:
                version = str(int(sample["resourceVersion"]) + 1)
                observation = synthetic_observation(sample["profile"], now())
            sample.update({"sourceUid": cluster["sourceUid"], "kubeSystemUid": cluster["kubeSystemUid"],
                           "resourceVersion": version, "observation": observation, "capturedAt": now()})
            self.snapshots[name] = attestation(self.secrets / (name + ".der"),
                                               "environment-snapshot", sample)
            write(path, self.snapshots[name])

    def resolve(self, catalog):
        return run(self.aps, "resolve", "--catalog", catalog, "--platform", self.platform,
                   "--snapshots", self.output / "snapshots")

    def check_resolution(self, plan, catalog):
        require(self.resolve(catalog) == plan, "fleet inputs changed while compiling")

    def prepare_candidates(self):
        if self.rotation is None:
            return
        self.capture()
        catalog = load(self.output / "original/catalog.json")
        self.rotated = self.compile_from("rotated", catalog, self.planned_rotation)

    def planned_rotation(self, catalog):
        # A planned profile change is a private simulation. Its synthetic
        # snapshot never enters admission, the live journal or the checkout.
        # Only a later capture of the admitted profile can authorize review.
        cluster, zone = self.rotation
        platform = deepcopy(self.registry)
        sample = deepcopy(self.snapshots[cluster]["payload"])
        profile = sample["profile"]
        profile["profileRevision"] += 1
        profile["routing"]["dnsZone"] = zone
        sample["epoch"] += 1
        sample["observation"]["profileRevision"] = profile["profileRevision"]
        sample["resourceVersion"] = "simulated-candidate"
        platform["clusters"][cluster].update(epoch=sample["epoch"], profileDigest=digest(profile),
                                               profileRevision=profile["profileRevision"])
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            write(root / "platform.json", platform)
            snapshots = root / "snapshots"
            snapshots.mkdir()
            for name, signed in self.snapshots.items():
                if name == cluster:
                    signed = attestation(self.secrets / (name + ".der"), "environment-snapshot", sample)
                write(snapshots / (name + ".json"), signed)
            return run(self.aps, "resolve", "--catalog", catalog, "--platform", root / "platform.json",
                       "--snapshots", snapshots)

    def admitted_rotation(self):
        self.check_resolution(self.rotated[0], self.output / "rotated/catalog.json")
        return self.rotated

    def reobserve(self, plan, catalog):
        """Recheck the offline drill's independent witnesses and sample its topology anew."""
        require(not self.observers, "offline re-observation requires the simulated topology")
        self.capture()
        self.check_resolution(plan, catalog)
        self.waves.attest_unchanged()
        for cluster, lane in self.fences.items():
            lane.attest_unchanged()
            lane.apply("observer", "refresh", snapshot=self.snapshots[cluster])
            for target in lane.state["targets"]:
                self.project(target)

    def compile(self, name, catalog):
        return self.compile_from(name, catalog, self.resolve)

    def compile_from(self, name, catalog, resolve):
        folder = self.output / name
        folder.mkdir()
        write(folder / "catalog.json", catalog)
        plan = resolve(folder / "catalog.json")
        frozen = folder / "resolution.json"
        write(frozen, plan)
        def compile_target(target):
            entry = plan["targets"][target]
            review = run(self.aps, "compile", "--plan", frozen, "--target", target,
                         "--source", self.source, "--output", folder / target)
            require(review["inputDigest"] == entry["inputDigest"]
                    and review["candidateDigest"] == entry["candidateDigest"],
                    "compiled inputs differ from reviewed target")
            return target, review

        with ThreadPoolExecutor(max_workers=2) as pool:
            return plan, dict(pool.map(compile_target, plan["targets"]))

    def review(self, compiled, *, retain=()):
        self.revision += 1
        self.plan, reviews = compiled
        releases = {}
        commitments = {}
        previous = self.waves.read()["progress"] if retain else {}
        for target, artifact in reviews.items():
            if target in retain:
                receipt = previous[target].get("committed") or previous[target].get("retained")
                require(receipt is not None, "retention requires prior activation")
                release = receipt["ticket"]["subject"]["release"]
                require(release["irDigest"] == artifact["irDigest"]
                        and release["surfaceDigest"] == artifact["surfaceDigest"],
                        "unchanged generation no longer matches the rebuilt artifact")
                commitments[target] = digest(receipt)
                releases[target] = release
                continue
            uid = str(uuid.uuid5(uuid.NAMESPACE_URL, "https://example.test/shop/" + target))
            sequence = self.next_sequences.get(target, 1)
            suffix = allocation(uid, sequence)
            releases[target] = {
                "releaseDigest": digest(artifact), "irDigest": artifact["irDigest"],
                "surfaceDigest": artifact["surfaceDigest"],
                "policyDigest": digest(["test-policy", self.registry["targets"][target]]),
                "trustPolicyDigest": digest(["test-trust", self.registry["repository"]]),
                "registryUid": uid, "sequence": sequence,
                "generation": "g" + suffix, "transition": "t" + suffix,
            }
            if target in self.baselines:
                releases[target]["expectedGeneration"] = self.baselines[target]
        at = now()
        review = {"fleetId": self.waves.pins["fleetId"], "revision": self.revision,
                  "issuedAt": at, "expiresAt": at + 600, "retainUntil": at + 4200,
                  "resolution": self.plan, "releases": releases}
        require(set(commitments) == set(retain), "missing retained generation")
        if commitments:
            review["retainedReceipts"] = commitments
        signed = self.waves.sign("review", "delivery-review", review)
        self.waves.submit({"command": "review", "review": signed})
        self.review_digest = digest(review)

    def fence(self, target):
        cluster = self.registry["targets"][target]["clusterBinding"]
        if cluster in self.fences:
            return self.fences[cluster]
        lane = Journal(self, "fence", "fence-" + cluster, {
            "instance": "drill-" + cluster, "clusterBinding": cluster, "maxTargets": 16,
            "cluster": self.registry["clusters"][cluster],
        }, FENCE_KEYS)
        self.fences[cluster] = lane
        source = self.snapshots[cluster]
        lane.apply("observer", "refresh", snapshot=source)
        for name, enrollment in self.registry["targets"].items():
            if enrollment["clusterBinding"] != cluster:
                continue
            binding = self.plan["targets"][name]["input"]["profile"]
            member = {key: binding[key] for key in ("namespace", "namespaceUid", "projectionUid", "domain")}
            member["lifecycle"] = enrollment.get("preview", {}).get("lifecycle", 1)
            if "validUntil" in binding:
                member["validUntil"] = binding["validUntil"]
            lane.apply("membership", "enroll", target=name, member=member)
            self.project(name)
        return lane

    def projection(self, target):
        binding = self.plan["targets"][target]["input"]["profile"]
        cluster = binding["clusterBinding"]
        sample = self.snapshots[cluster]["payload"]
        return attestation(self.secrets / (cluster + ".der"), "environment-projection", {
            "binding": binding, "snapshot": sample,
            "expiresAt": min(sample["capturedAt"] + 90, binding.get("validUntil", 2**62)),
        })

    def project(self, target, projected=None):
        lane = self.fence(target)
        binding = self.plan["targets"][target]["input"]["profile"]
        projected = projected or self.projection(target)
        lane.apply("observer", "project", target=target, namespaceUid=binding["namespaceUid"],
                   objectUid=binding["projectionUid"], projection=projected)
        self.projections[target] = projected
        write(lane.folder / f"{target}-projection.json", projected)

    def revalidate(self, target):
        state = self.waves.read(command="preview", target=target)
        require(target in state["revalidatable"] and target not in state["eligible"],
                "retention is not a new activation")
        prior = state["progress"][target]["retained"]
        subject = state["requestedSubject"]
        observed = load(self._effect(target))
        fields = {k: observed[k] for k in ("generation", "artifactDigest", "registryRevision")}
        health = {p: state["progress"][p]["health"] for p in self.plan["targets"][target]["requires"]}
        proof = {"subject": subject, "priorReceiptDigest": digest(prior),
                 "predecessorDigest": digest(health),
                 "observedAt": now(), "serviceUid": self.service_identity(target), **fields}
        signed = self.waves.sign("observer", "generation-revalidation",
                                 {**proof, "evidenceDigest": self.evidence(proof)})
        self.waves.submit({"command": "revalidate", "revalidation": signed})
        state = self.waves.read()
        require(state["progress"][target]["committed"] == prior and target not in state["verified"],
                "retention carried over health or replaced the activation")
        self.observe_subject(subject)

    def evidence(self, statement):
        commitment = digest(statement)
        write(self.output / "evidence" / (commitment[7:] + ".json"), statement)
        return commitment

    def proof(self, target, identity):
        lane = self.fence(target)
        binding = self.plan["targets"][target]["input"]["profile"]
        proof = {"bindingDigest": digest(binding), "fenced": True, "inFlight": 0}
        proof["evidenceDigest"] = self.evidence({
            **proof, "source": "simulated-drain", "scope": identity, "head": lane.state["head"]})
        return proof

    def start_command(self, target):
        return {"command": "start", "target": target, "executor": "test-job", "revision": self.revision}

    def reserve(self, target):
        wave = self.waves.submit(self.start_command(target))
        return self.permit(target, wave["progress"][target]["pending"])

    def permit(self, target, ticket):
        lane = self.fence(target)
        subject = ticket["subject"]
        require(subject["reviewDigest"] == self.review_digest, "unexpected reservation review")
        release = subject["release"]
        binding = self.plan["targets"][target]["input"]["profile"]
        plan = {"generation": subject["revision"], "planDigest": digest(subject),
                "bindingDigest": digest(binding)}
        enrolled = lane.state["targets"][target]
        if enrolled["approved"] != plan:
            lane.apply("review", "approve", target=target, plan=plan)
        operation = digest(["apsides.dev/fleet-activation/v1", ticket])
        status = lane.apply("activation", "reserve", target=target, kind="activation",
                            plan=plan, operationDigest=operation)
        permit = status["targets"][target]["pending"]["id"]
        if enrolled["active"]:
            lane.apply("drain", "quiesce", target=target, permitId=permit,
                       proof=self.proof(target, ["predecessor", permit]))
        return {
            **plan, "binding": binding, "operationDigest": operation, "ticket": ticket,
            "permitId": permit, "snapshot": self.snapshots[binding["clusterBinding"]],
            "projection": self.projections[target], "registryUid": release["registryUid"],
            "serviceAccount": "r" + allocation(release["registryUid"], release["sequence"]),
            "fencePolicy": lane.policy, "fenceDatabase": lane.database, "platform": self.platform,
            "wavePolicy": self.waves.policy, "waveDatabase": self.waves.database,
        }

    def freeze(self, target, profile=None):
        source = self.snapshots[self.registry["targets"][target]["clusterBinding"]]["payload"]
        profile = profile or {**source["profile"], "profileRevision": source["profile"]["profileRevision"] + 1}
        publication = {"id": "drill-cutover", "nextRevision": profile["profileRevision"],
                       "nextDigest": digest(profile)}
        return self.fence(target).apply("publisher", "freeze", publication=publication)

    def _effect(self, target):
        return self.output / "effect" / (target + ".json")

    def apply_effect(self, reservation):
        """Simulate an external registry transition without opening a network connection."""
        subject = reservation["ticket"]["subject"]
        target, release = subject["target"], subject["release"]
        path = self._effect(target)
        observed = load(path) if path.exists() else {}
        require(observed.get("generation") == release.get("expectedGeneration")
                and observed.get("nextSequence", 1) == release["sequence"],
                "synthetic sink CAS rejected a stale generation")
        write(path, {"generation": release["generation"], "artifactDigest": release["releaseDigest"],
                     "nextSequence": release["sequence"] + 1,
                     "registryRevision": str(int(observed.get("registryRevision", "0")) + 1)})

    def service_identity(self, target):
        return "service-" + target

    def readback(self, reservation, *, service_uid=None):
        ticket = reservation["ticket"]
        target = ticket["subject"]["target"]
        observed = load(self._effect(target))
        service = service_uid if service_uid is not None else self.service_identity(target)
        evidence = self.evidence({"registry": observed, "target": target, "ticket": ticket, "serviceUid": service})
        fields = {k: observed[k] for k in ("generation", "artifactDigest", "registryRevision")}
        return self.waves.sign("observer", "activation-receipt", {
            "ticket": ticket, "observedAt": now(), "evidenceDigest": evidence, "serviceUid": service, **fields})

    def drained(self, reservation):
        ticket = reservation["ticket"]
        path = self._effect(ticket["subject"]["target"])
        observed = load(path) if path.exists() else {}
        drain = {"ticket": ticket, "observedAt": now(), "stopped": True, "noPendingWrites": True,
                 "observedNextSequence": observed.get("nextSequence", 1)}
        if observed:
            drain["observedGeneration"] = observed["generation"]
        return self.waves.sign("recovery", "delivery-drain",
                               {**drain, "evidenceDigest": self.evidence(drain)})

    def finish(self, reservation, applied):
        target = reservation["ticket"]["subject"]["target"]
        permit = reservation["permitId"]
        self.fence(target).apply("drain", "finish", target=target, permitId=permit, applied=applied,
                                 proof=self.proof(target, ["finish", permit, applied]))

    def observe(self, reservation):
        self.observe_subject(reservation["ticket"]["subject"])

    def observe_subject(self, subject):
        target = subject["target"]
        entry = self.plan["targets"][target]
        at = now()
        sample = {"subject": subject, "sequence": 1, "observedAt": at, "expiresAt": at + 180,
                  "hostname": entry["route"]["hostname"], "serviceUid": "service-" + target,
                  "tlsValidUntil": at + 600, "observedCandidate": entry["candidateDigest"],
                  "observedInput": entry["inputDigest"], "observedGeneration": load(self._effect(target))["generation"],
                  "observedProfile": entry["input"]["profile"]["profileDigest"], "healthy": True}
        signed = self.waves.sign("observer", "target-health",
                                 {**sample, "evidenceDigest": self.evidence(sample)})
        self.waves.submit({"command": "observe", "health": signed})

    def complete(self, reservation, *, late=False):
        receipt = self.readback(reservation)
        self.finish(reservation, True)
        return self.record_activation(reservation, receipt, late=late, observe=True)

    def record_activation(self, reservation, receipt, *, late=False, observe=False):
        target = reservation["ticket"]["subject"]["target"]
        if late:
            self.waves.submit({"command": "reconcile", "receipt": receipt, "drain": self.drained(reservation)})
        else:
            self.waves.submit({"command": "complete", "receipt": receipt})
            if observe:
                self.observe(reservation)
        self.baselines[target] = receipt["payload"]["generation"]
        self.next_sequences[target] = load(self._effect(target))["nextSequence"]
        active = self.fence(target).read()["targets"][target]["active"]
        require(active["generation"] == reservation["generation"]
                and active["planDigest"] == reservation["planDigest"],
                "fresh process did not recover activated plan")
        return reservation

    def activate(self, target):
        reservation = self.reserve(target)
        self.apply_effect(reservation)
        return self.complete(reservation)

    def approve_production(self, target):
        subject = self.waves.read(command="preview", target=target)["requestedSubject"]
        state = self.waves.read()
        peers = self.plan["targets"][target]["requires"]
        require(all(t in state["verified"] for t in peers), "pre-production not verified")
        evidence = {t: state["progress"][t]["health"] for t in peers}
        signed = self.waves.sign("production", "production-approval",
                                 timed(subject=subject, predecessorDigest=digest(evidence)))
        self.waves.submit({"command": "approve", "approval": signed})

    def retire(self, target):
        lane = self.fence(target)
        state = lane.read()
        member = state["targets"][target]["member"]
        certificate = lane.sign("drain", "profile-retirement", timed(
            expected=state["head"], target=target, lifecycle=member["lifecycle"],
            proof=self.proof(target, ["retire", member["lifecycle"]])))
        close = self.evidence({"target": target, "lifecycle": member["lifecycle"], "closed": True})
        reply = lane.apply("membership", "retire", target=target, closeDigest=close, certificate=certificate)
        require(target in reply["retired"] and target not in reply["targets"], "preview still enrolled")


def supersession(drill):
    """Unapplied QA work consumes a review revision but no registry generation."""
    old = drill.reserve("qa")
    drill.review(drill.original)
    drill.waves.submit(drill.start_command("qa"), reject="superseded executor needs independent drain")
    drill.finish(old, False)
    prior = {"command": "abandon", "drain": drill.drained(old)}
    drill.waves.submit(prior)
    drill.waves.submit({**drill.start_command("qa"), "revision": 1},
                       reject="superseded delivery start")
    current = drill.reserve("qa")
    require(old["generation"] == 1 and current["generation"] == 2
            and all(r["ticket"]["subject"]["release"]["sequence"] == 1 for r in (old, current))
            and current["permitId"] != old["permitId"], "reapproval consumed the wrong sequence")
    drill.fence("qa").apply("drain", "finish", target="qa", permitId=old["permitId"],
                            applied=False, proof=drill.proof("qa", ["stale", old["permitId"]]),
                            reject="wrong profile reservation")
    drill.waves.submit(prior, reject="need independent writer drain")
    drill.apply_effect(current)
    drill.complete(current)
    return {"abandonedPermit": old["permitId"], "replacementPermit": current["permitId"],
            "reviewRevision": current["generation"], "registrySequence": 1}


def interruption(drill):
    """One staging process disappears after reserving its work, before the sink."""
    waves = drill.waves
    eu, us = drill.reserve("stg-eu"), drill.reserve("stg-us")
    drill.apply_effect(eu)
    drill.complete(eu)
    interrupted = waves.read()
    eu_receipt = interrupted["progress"]["stg-eu"]["committed"]
    require(interrupted["progress"]["stg-us"]["pending"] == us["ticket"]
            and "preprod" not in interrupted["eligible"], "lost staging reservation")
    waves.submit(drill.start_command("preprod"), reject="no predecessor health")
    waves.submit(drill.start_command("stg-us"), reject="already started")
    proof = drill.drained(us)
    unsafe = waves.sign("recovery", "delivery-drain", {**proof["payload"], "noPendingWrites": False})
    waves.submit({"command": "abandon", "drain": unsafe}, reject="need independent writer drain")
    drill.finish(us, False)
    waves.submit({"command": "abandon", "drain": proof})
    retry = drill.activate("stg-us")
    require(retry["ticket"]["nonce"] != us["ticket"]["nonce"] and retry["permitId"] != us["permitId"],
            "recovery reused the old authority")
    resumed = waves.read()
    require(eu_receipt == resumed["progress"]["stg-eu"]["committed"]
            and "preprod" in resumed["eligible"], "staging recovery lost the healthy peer")
    drill.activate("preprod")
    waves.submit(drill.start_command("prod"), reject="production approval required")
    drill.approve_production("prod")
    drill.activate("prod")
    return {"interruptedHead": interrupted["head"], "resumedHead": resumed["head"],
            "retainedPeer": digest(eu_receipt), "abandonedNonce": us["ticket"]["nonce"],
            "retryNonce": retry["ticket"]["nonce"], "preprodBlockedDuringInterruption": True,
            "productionRequiredApproval": True}


def rollback(drill):
    """An external effect succeeded but the executor never sent its acknowledgement."""
    from custody import archive_fleet, recover_fleet
    request = archive_fleet(drill)
    before = drill.plan["candidateDigest"]
    del drill.original
    catalog = load(CATALOG)
    catalog["sources"]["application"]["revision"] = "2" * 40
    catalog["image"] = catalog["image"].split("@")[0] + "@" + digest("synthetic-upgrade")
    changed = drill.compile("upgrade", catalog)
    require(changed[0]["candidateDigest"] != before, "candidate did not change")
    drill.reobserve(changed[0], drill.output / "upgrade/catalog.json")
    drill.review(changed)
    drill.activate("qa")
    late = drill.reserve("stg-us")
    drill.apply_effect(late)
    require(drill.waves.read()["progress"]["stg-us"]["pending"] == late["ticket"],
            "an external effect must not auto-complete the journal")
    drill.complete(late, late=True)
    recovered = drill.waves.read()
    require("recovered" in recovered["progress"]["stg-us"] and not recovered["eligible"],
            "unacknowledged release incorrectly authorized promotion")
    drill.waves.submit(drill.start_command("stg-eu"), reject="recovery requires fresh approval")
    original = recover_fleet(drill, request)
    require(original[0]["candidateDigest"] == before, "retained candidate changed")
    drill.reobserve(original[0], drill.output / "recovered/qa/catalog.json")
    drill.review(original)
    restored = {}
    for target in ("qa", "stg-us"):
        fresh = drill.activate(target)["ticket"]["subject"]
        require(fresh["release"]["sequence"] == 3
                and fresh["release"]["irDigest"] == original[1][target]["irDigest"]
                and fresh["release"]["irDigest"] != changed[1][target]["irDigest"]
                and fresh["candidateDigest"] == original[0]["candidateDigest"],
                "rollback did not reapprove the original input at a higher generation")
        restored[target] = fresh["release"]["generation"]
    return {"candidate": changed[0]["candidateDigest"], "restored": original[0]["candidateDigest"],
            "recoveredHead": recovered["head"], "rollbackGenerations": restored,
            "custody": {"selectionDigest": request, "rebuiltTargets": sorted(original[1]),
                        "releaseGrade": False, "externalReceipts": "simulated",
                        "exactReviewedCompilations": len(original[1])}}


def exercise(aps, output):
    with Fixture(aps, output) as drill:
        qa = supersession(drill)
        staging = interruption(drill)
        upgrade = rollback(drill)
        preview = drill.activate("pr-142")
        drill.retire("pr-142")
        preview_state = drill.fence("pr-142").read()
        require("pr-143" in preview_state["targets"], "preview recovery affected another namespace")
        frozen = drill.freeze("qa")
        require(frozen["frozen"]["cohort"] == ["qa"], "unexpected publication cohort")
        result = {"scope": "offline signed CLI drill with simulated registry, probes and drain",
                  "qaSupersession": qa, "staging": staging, "recovery": upgrade,
                  "retiredPreview": preview["binding"]["namespaceUid"],
                  "qaFreezeHead": frozen["head"], "audit": drill.waves.audit()}
        write(drill.output / "result.json", result)
        return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--aps", type=Path, default=ROOT / "target/debug/aps")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    print(json.dumps(exercise(args.aps, args.output), indent=2))
