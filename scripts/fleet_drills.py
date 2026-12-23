"""Acceptance checks for the rollback, ownership and routing evidence."""
import base64
from hashlib import sha256
import json
from uuid import UUID
from pathlib import Path
import re
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "compatibility"))
from pins import ARGO, FLUX, LIVE, OFFLINE, PODINFO, pinned
from fleet_traffic import check_sites


# Local Git commits have a fixed author, timestamp and base. These are
# overlay identities, separate from the upstream example repository pin.
ARGO_COMMITS = [
    "25cd5a34b977961c9be1b6a421fa331a03a3d770",
    "d4c22d6b41d67f143b438a7cfc781e0e0951acd0",
    "afd878bd16bca73a8509f816099646474360035d",
]


def check_claim(report):
    before, after = report["before"], report["after"]
    uid = report["registryUid"]
    name = base64.b32encode(UUID(uid).bytes).decode().lower().rstrip("=") + "-1"
    def canonical(value):
        return json.dumps(value, ensure_ascii=False, separators=(",", ":"), sort_keys=True).encode()

    ticket = "sha256:" + sha256(canonical(["recovery", before])).hexdigest()
    fields = {"registryUid", "resourceVersion", "transition", "generation", "logicalExecutor",
              "revision", "phase", "storedDigest", "upgrade", "drainStarted"}
    if (report["successfulClaims"] != 1 or type(report["successfulClaims"]) is not int
            or report["loser"] != 409 or report["replay"] != "held"
            or before["phase"] != "Staged" or before["logicalExecutor"] != "executor-a"
            or before["registryUid"] != uid or before["transition"] != "t" + name
            or before["generation"] != "g" + name or before["revision"] != 1
            or type(before["revision"]) is not int or before["upgrade"] is not False
            or before["drainStarted"] is not False
            or not re.fullmatch("sha256:[a-f0-9]{64}", before["storedDigest"])
            or report["observedDigest"] != before["storedDigest"]
            or any(not re.fullmatch("[1-9][0-9]*", p["resourceVersion"]) for p in (before, after))
            or before["resourceVersion"] == after["resourceVersion"]
            or set(before) != fields
            or canonical({**before, "resourceVersion": after["resourceVersion"]}) != canonical(after)
            or report["authorityWrite"] != 403 or report["registryList"] != 403
            or report["ticket"] != ticket or report["observedTicket"] != ticket
            or report["kubernetes"] != "v1.34.3"
            or report["blobs"] != "memory" or report["workloadDeployed"] is not False):
        raise RuntimeError("incomplete or inconsistent registry recovery evidence")


def check_continuous(report):
    expected = {"generations": [1, 2, 2, 2, 2], "replicaSets": 2, "writes": [201, 200],
                "failedDeploymentRequests": 0, "restart": "quiet", "handler": "checkpointed",
                "invalidInput": "held", "missedEdit": "relisted", "promotion": "held",
                "sharedOwnership": "released"}
    if json.dumps(report, sort_keys=True) != json.dumps(expected, sort_keys=True):
        raise RuntimeError("incomplete continuous signal evidence")


def check_signals(report):
    expected = {
        "inactive generation", "wrong publisher", "publisher metadata", "unreviewed bootstrap",
        "missing output enrollment", "missing checkpoint", "incorrect checkpoint", "forged template",
        "stale output 2", "stale output 3", "stale checkpoint", "previous template",
        "replaced publisher", "replaced source", "source replaced before rollout",
        "output replaced before rollout", "replaced handler output", "publisher frozen",
        "handler frozen", "rollout frozen",
    }
    if (report["generations"] != [1, 1, 1, 2, 2] or report["invocations"] != 5
            or report["checkpoints"] != 3 or report["rejected"] != len(expected)
            or len(report["holds"]) != len(expected) or set(report["holds"]) != expected
            or report["podReadiness"] != "not measured" or report["staging"] != "held"):
        raise RuntimeError("incomplete fleet signal evidence")


def check_guestbook(report):
    expected = {"stg-eu": 2, "stg-us": 3, "production": 6}
    profiles = report["profiles"]
    if (report["kubernetes"] != "v1.34.3" or report["chartRevision"] != ARGO
            or set(profiles) != set(expected)
            or any(type(item["replicas"]) is not int or item["replicas"] != expected[name]
                   or item["dryRunAndAbsent"] != ["Deployment", "Service"]
                   or not isinstance(item["irDigest"], str) or not re.fullmatch("[a-f0-9]{64}", item["irDigest"])
                   for name, item in profiles.items())
            or len({item["irDigest"] for item in profiles.values()}) != len(expected)):
        raise RuntimeError("incomplete native Guestbook API evidence")


def check_argo(report):
    expected = {
        "passed": True, "argo": "v3.3.8", "kubernetes": "v1.34.3", "commits": ARGO_COMMITS,
        "missingValues": "ComparisonError", "markerPruned": True, "generations": [1, 2, 3, 4],
        "replicas": [2, 3, 1, 3], "stableUIDs": True, "selfHealed": True, "readiness": "simulated",
        "fixtures": 12, "invocations": 26, "decision": {
            "subject": pinned("gcr.io/google-samples/gb-frontend:v5").split("@")[1],
            "scenario": "capacity", "reason": "scheduled-demand", "replicas": 3, "namespace": "helm-guestbook",
            "hpa": "held", "stale": "held", "values": "8ef9861b6aa099f3c5a22fe09117c06f49b22c054c0a0fd1746da65131c7a58b",
            "parent": ARGO_COMMITS[1], "commit": ARGO_COMMITS[2], "remote": False}}
    if json.dumps(report, sort_keys=True) != json.dumps(expected, sort_keys=True):
        raise RuntimeError("unexpected Argo CD review, controller behavior or availability claim")


# Pin both encodings against the reviewed pre-production Podinfo overlay.
# The controller records the sorted YAML digest. The lab records sorted JSON.
FLUX_VALUES = {
    2: ("sha256:569a5b83a1e54cc64a251cc516052a703a28651f2e79fed716d89e5c1571ee57",
        "sha256:519264416188323916c1713487d6c6ba1163777d29095b8db565d96894590eef"),
    3: ("sha256:3218429b59bf54a9cd3d955a0414143a494d3f5ad04f65007cb0a16fb8941a07",
        "sha256:318886077e08b6bf6c151215d8ea2bed7e96aa3130d7167ca4ad65dd0d2fe7df"),
}


def check_flux(report):
    promotion = report["gitPromotion"]
    r = promotion["flux"]
    if (report["version"] != "v1.34.3" or report["fixtures"] != 12 or report["invocations"] < 70
            or promotion["wave"] != "pre-production" or promotion["cursor"] != 42
            or promotion["approval"] != "fixture" or promotion["excluded"] != "Helm test hooks"
            or type(promotion["effectCount"]) is not int
            or r["sourceCommit"] != promotion["gitCommit"] or r["render"] != promotion["render"]
            or not re.fullmatch(r"[a-f0-9]{40}", r["sourceCommit"])
            or not re.fullmatch(r"sha256:[0-9a-f]{64}", r["render"])
            or any(promotion[k] != "held" for k in ("staleApproval", "conflict", "replay", "delayedExpiry",
                                                     "clockRollback", "changedInput"))
            or promotion["readBack"] != "verified" or promotion["effectCount"] != 1
            or promotion["remote"] is not False or r["scope"] != "loopback"
            or r["conflict"] != 409 or r["pruned"] is not True
            or r["restart"] != ["GitRepository", "HelmChart", "Kustomization", "HelmRelease"]
            or r["applicationReadiness"] != "untested" or r["staleRevision"] != "held"):
        raise RuntimeError("incomplete Flux evidence")
    first, applied, restored = r["steps"]
    if ([s["replicas"] for s in r["steps"]] != [2, 3, 2]
            or [s["generation"] for s in r["steps"]] != [1, 2, 5] or r["driftRecovered"] != 4
            or first["marker"] is not True or applied["marker"] is not False or restored["marker"] is not False
            or not first["version"] < applied["version"] < restored["version"]
            or not first["values"] == restored["values"] != applied["values"]
            or len({r["sourceCommit"], *[s["commit"] for s in r["steps"]]}) != 4
            or any(len({s[key] for s in r["steps"]}) != 3 for key in ("sourceArtifact", "chartArtifact"))
            or len(first["uids"]) != 3 or len(set(first["uids"])) != 3
            or not first["uids"] == applied["uids"] == restored["uids"]):
        raise RuntimeError("inconsistent Flux rollout")
    for step in r["steps"]:
        if (not re.fullmatch(r"[a-f0-9]{40}", step["commit"])
                or not all(type(step[k]) is int and step[k] > 0 for k in ("replicas", "generation", "version"))
                or (step["values"], step["configDigest"]) != FLUX_VALUES[step["replicas"]]
                or not all(re.fullmatch("[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}", uid) for uid in step["uids"])
                or step["chart"] != PODINFO + "+" + step["commit"][:12]
                or not all(re.fullmatch(r"sha256:[0-9a-f]{64}", step[key])
                           for key in ("values", "sourceArtifact", "chartArtifact"))):
            raise RuntimeError("incorrect chart or source identity")


# Independent pins of compiled JSON values, Flux YAML and the complete Helm
# runtime render. The reviewed upstream source and chart are pinned separately.
STAGING_OVERLAYS = {
    "stg-eu": ("sha256:e3f105466d4b4f3e847c61b4683461310f25bc0f3efd07285555a37af97972b8",
               "sha256:6e644a9e5053a792a11df347bcc93869503ae6725371547237f9b5a73fdfabda",
               "sha256:29e8d1e852bf485e1bf859588581ff7dad74e2ae1a5aba026e2ff68818cd7c42"),
    "stg-us": ("sha256:63d08fcebaee09d2df0b25f3805d67ec86f253d559295e2f97773bc037df5ed5",
               "sha256:bdfdfa214090ec19541369677a628bf2f9e69d23bf3c8b5862349fc1f08e04c4",
               "sha256:170da96490dff9fdf4c4becb8f7c6bbd4ca1d76423f15bff8911398b2233b0ba"),
}


def check_flux_staging(report):
    sites, commit, audit = report["staging"], report["commit"], report["audit"]
    head = audit["head"]
    if (report["mode"] != "flux-staging-loopback" or report["productionTouched"] is not False
            or report["qa"] != "simulated" or report["registry"] != "simulated"
            or report["approval"] != "test keys" or report["traffic"] != "local TLS containers"
            or report["orphan"] != "refused" or report["partial"] != "refused"
            or report["peerReceipt"] != "retained" or report["preprod"] != "eligible"
            or not re.fullmatch("[a-f0-9]{40}", commit)
            or audit["anchored"] is not True or audit["replayed"] is not True
            or head["fleetId"] != "shop-test" or type(head["sequence"]) is not int or head["sequence"] != 12
            or not re.fullmatch("sha256:[a-f0-9]{64}", head["checksum"])):
        raise RuntimeError("incomplete Flux staging rehearsal")
    check_sites(sites, False, initial=True)
    uids = set()
    for site, row in sites.items():
        live = row["flux"]
        values, config, rendered = STAGING_OVERLAYS[site]
        expected = {"upstream": FLUX, "commit": commit, "path": f"reviewed/{site}/release.yaml",
                    "values": values, "configDigest": config, "render": rendered,
                    "chartDigest": "sha256:" + OFFLINE["podinfo.tgz"][1]}
        if (row["overlay"] != expected or row["observationSequence"] != 2
                or live["commit"] != commit or live["chart"] != PODINFO + "+" + commit[:12]
                or live["values"] != values or live["configDigest"] != config or live["marker"] is not False
                or any(type(live[k]) is not int for k in ("generation", "version", "replicas"))
                or live["generation"] != 1 or live["version"] != 1 or live["replicas"] != row["replicasVerified"]
                or not all(re.fullmatch("sha256:[a-f0-9]{64}", live[k]) for k in ("sourceArtifact", "chartArtifact"))
                or len(live["uids"]) != 3 or live["uids"][:2] != [row["deploymentUid"], row["serviceUid"]]
                or not re.fullmatch("[a-f0-9]{8}(-[a-f0-9]{4}){3}-[a-f0-9]{12}", live["uids"][2])):
            raise RuntimeError("unverified Flux staging identity")
        uids.update(live["uids"])
    if len(uids) != 6 or len({s["flux"]["sourceArtifact"] for s in sites.values()}) != 1:
        raise RuntimeError("ambiguous workload or source")


def check_scheduling(report):
    if report != {
            "kubernetes": "v1.34.3", "scope": "loopback", "syntheticNodes": 5, "eligibleNodes": 4,
            "sameTicket": True, "sameIR": True, "sameTotals": True, "signature": "verified",
            "rejectedMeasurementsPerLayout": 8,
            "fragmented": {"preflight": "held", "podScheduled": False, "reason": "Unschedulable"},
            "balanced": {"preflight": "fit", "podScheduled": True, "availableReplicas": 0},
            "controllerChain": ["Deployment", "ReplicaSet", "Pod"], "kubelets": 0,
            "ticket": "pending", "staging": "held", "productionTouched": False}:
        raise RuntimeError("unverified placement or scheduling decision")


def check_restore(report):
    recovery, gap, audit = report["C7"], report["C8"], report["audit"]
    required = {"audit", "authorization", "facts", "fence", "registry"}
    if (report["drill"] != "C7/C8" or report["scope"] != "local CLI and simulated API"
            or report["productionTouched"] is not False
            or recovery["oldPinsLocallyAnchored"] is not True
            or not required <= set(recovery["mismatches"]) <= required | {"clocks"}
            or any(recovery[key] != "denied" for key in ("dispatch", "wavesWrite", "fenceWrite",
                                                        "changedSnapshot", "changedProjection"))
            or recovery["cache"] != "rebuilt" or recovery["freshReview"] != 3
            or gap != {"unrequestedFork": "denied", "missingIntent": "denied",
                       "auditUnavailable": "denied", "dropped": 1, "workerExit": "SIGKILL",
                       "readBack": "applied", "receipt": "reconciled", "duplicateEffect": "denied"}
            or audit["anchored"] is not True or audit["replayed"] is not True
            or audit["head"]["fleetId"] != "shop-test" or audit["head"]["sequence"] != 8
            or not re.fullmatch("sha256:[0-9a-f]{64}", audit["head"]["checksum"])):
        raise RuntimeError("unverified restoration or audit recovery")


def check_handoff(report):
    samples = [4, 4, 4, 5, 6, 6, 6]
    owners = [["delivery"], ["autoscaler", "delivery"]] + [["autoscaler"]] * 5
    if (report["kubernetes"] != "v1.34.3" or report["passed"] is not True
            or report["replicas"] != samples or report["simulatedAvailable"] != samples
            or report["replicaManagers"] != owners or report["staleWrite"] != 409
            or report["fieldConflict"] != 409 or report["service"] != "unchanged"
            or report["rollback"] != {"generation": 5, "secondHpa": "held", "unready": "held"}
            or report["unsafeOmission"] != {"replicas": [4, 1], "simulatedAvailable": [4, 1]}):
        raise RuntimeError("missing replica ownership control")


def check_edge(report):
    stable = "shop.staging.apsides.test"
    if (report["schemaVersion"] != "apsides.dev/routing-lab/v1" or report["result"] != "passed"
            or report["kubernetes"] != "1.34.3" or report["etcd"] != "3.6.5"
            or report["gatewaySchemaSourceSha256"] != LIVE["envoy.yaml"][1]
            or report["scope"] != "loopback" or report["productionTouched"] is not False
            or set(report["simulated"]) != {"gateway-controller", "ingress-controller",
                                           "service-network", "DNS-provider"}
            or report["D3"] != [{"defaults": count, "implicit": name, "explicit": "lab-approved"}
                                for count, name in enumerate([None, "default-a", "default-z"])]
            or report["denials"] != {"class": 403, "rbac": 4, "wrongHost": 421,
                                     "wrongSan": "rejected", "unapproved": 503}
            or report["dns"] != {"host": stable, "type": "A", "address": "127.0.0.1", "ttl": "60",
                                "authoritative": True, "unchangedUidVersion": True}
            or report["tls"]["san"] != stable or not re.fullmatch("[0-9a-f]{64}", report["tls"]["leafSha256"])
            or not report["httpRouteUid"] or report["requests"] != 13):
        raise RuntimeError("unverified DNS, TLS or explicit class selection")
    blue, green = "shop-blue", "shop-green"
    stale, rejected, approved = "stale acknowledgement", "route rejected", "accepted"
    expected = [(1, blue, approved, blue)] * 4 + [
        (2, green, stale, blue), (2, green, rejected, blue),
        (3, blue, stale, blue), (3, blue, approved, blue),
        (4, green, stale, blue), (4, green, approved, green),
        (5, blue, stale, green), (5, blue, rejected, green), (5, blue, approved, blue),
    ]
    labels = ["defaults-0", "defaults-1", "defaults-2", "class-rejected"]
    for step in ("candidate-rejected", "restore-stable", "cutover", "rollback-rejected"):
        labels.extend([step + "-pending", step])
    samples = report["A6"]
    if [s["step"] for s in samples] != labels + ["rollback"]:
        raise RuntimeError("missing or reordered route probe")
    if ([(s["generation"], s["desired"], s["decision"], s["backend"]) for s in samples] != expected
            or [s["revision"] for s in samples] != ["shop-v1"] * 9 + ["shop-v2"] * 3 + ["shop-v1"]):
        raise RuntimeError("incorrect revision during cutover or rollback")


def check_source_custody(folder, report):
    """Cross-check each disk reconstruction with the original witnessed review."""
    def load(path):
        return json.loads(path.read_bytes())

    def digest(value):
        raw = json.dumps(value, ensure_ascii=False, separators=(",", ":"), sort_keys=True).encode()
        return "sha256:" + sha256(raw).hexdigest()

    targets = ["pr-142", "pr-143", "preprod", "prod", "qa", "stg-eu", "stg-us"]
    original = load(folder / "delivery/0001.json")["proposal"]["review"]["payload"]
    request = load(folder / "rollback-request.json")
    recovery = report["recovery"]
    if (recovery["custody"] != {"selectionDigest": digest(request), "rebuiltTargets": targets,
                                "releaseGrade": False, "externalReceipts": "simulated",
                                "exactReviewedCompilations": len(targets)}
            or sorted(request["payload"]) != targets
            or recovery["candidate"] == recovery["restored"]
            or recovery["restored"] != original["resolution"]["candidateDigest"]
            or sorted(recovery["rollbackGenerations"]) != ["qa", "stg-us"]
            or not all(g.endswith("-3") for g in recovery["rollbackGenerations"].values())):
        raise RuntimeError("rollback selection differs from the witnessed candidate")
    for target in targets:
        root = folder / "recovered" / target
        address = request["payload"][target]
        if not re.fullmatch("sha256:[0-9a-f]{64}", address):
            raise RuntimeError("malformed rollback address")
        index = load(folder / "objects" / address[7:])
        record = load(root / "compiled/review.json")
        if (digest(index) != address or "release" in index or (root / "release").exists()
                or index["selected"] != original["resolution"]["targets"][target]
                or load(root / "resolution.json") != original["resolution"]
                or digest(record) != original["releases"][target]["releaseDigest"]):
            raise RuntimeError("source-only rollback did not reproduce the exact baseline")


def check_release_custody(report):
    if report != {
            "testSignedReleases": 2, "journalUnchanged": True, "externalReceipts": "simulated",
            "damagedFilesDenied": ["release.json", "provenance.sigstore.json", "sbom.json",
                                   "controller.oci.tar", "apsides-controller", "build-inputs.json", "ir.json"],
            "changedTrust": "denied", "missingTrust": "denied", "sourceOnlyActivation": "denied",
            "wrongSigner": "denied", "expired": "denied", "wrongTicket": "denied",
            "missingPredecessor": "denied", "shortWindow": "denied"} or report["journalUnchanged"] is not True:
        raise RuntimeError("incomplete protected rollback controls")
