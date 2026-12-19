"""Run the fleet contracts and retain only synthetic, portable evidence."""
import argparse
from hashlib import sha256
import re
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

from fleet_drills import (check_argo, check_claim, check_continuous, check_edge, check_flux,
                          check_handoff, check_release_custody, check_restore, check_scheduling,
                          check_signals, check_source_custody)

ROOT = Path(__file__).resolve().parents[1]
APS = ROOT / "target/debug/aps"
PY = sys.executable
CACHE = Path(os.environ.get("APSIDES_COMPAT_CACHE", ROOT / "work/compatibility/cache")).resolve()


def run(*args, report=None, env=None):
    print("+", *(str(arg) for arg in args), flush=True)
    process = subprocess.run(args, check=True, cwd=ROOT, env=env or os.environ,
                             stdout=None if report is None else subprocess.PIPE)
    if report is None:
        return None
    data = json.loads(process.stdout)
    with report.open("x") as output:
        json.dump(data, output, indent=2)
        output.write("\n")
    return data


def reactions(work):
    run("deno", "check", "--config", "examples/reactive/deno.json", "--no-lock",
        *sorted(Path("examples/reactive/adapters").glob("*.ts")))
    run("deno", "test", "--config", "examples/reactive/deno.json", "--no-lock", "examples/reactive/")
    run("cargo", "test", "--locked", "-p", "cli", "--test", "reactive")
    with tempfile.TemporaryDirectory(prefix="aps-https-") as folder:
        lab = Path(folder)
        run("openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256",
            "-noenc", "-days", "1", "-subj", "/CN=reactive-loopback.invalid",
            "-addext", "subjectAltName=IP:127.0.0.1", "-addext", "basicConstraints=critical,CA:FALSE",
            "-keyout", lab / "loopback.key", "-out", lab / "loopback.crt")
        run(APS, "compile", "--source", "examples/reactive/program.tsx", "--output", lab / "compiled")
        summary = run("deno", "run", "--config", "examples/reactive/deno.json", "--no-lock",
                      "--no-prompt", "--cached-only", "--unstable-worker-options", "--allow-net=127.0.0.1",
                      f"--allow-read={lab},examples/reactive/adapters/handler.worker.ts",
                      "examples/reactive/adapters/main.ts", lab, report=work / "https.json")
        if (summary["mode"], summary["verified"], summary["vectors"], summary["steps"],
                summary["denied"]) != ("loopback-only", 12, 8, 133, 39):
            raise RuntimeError("incomplete HTTPS adapter coverage")


def check_outage(report):
    if (report["drill"] != "C6" or report["productionTouched"] is not False
            or report["audit"]["replayed"] is not True or report["audit"]["anchored"] is not True
            or [(item["boundary"], item["readBack"]) for item in report["runs"]] != [
                ("before-effect", "absent"), ("lost-receipt", "applied")]):
        raise RuntimeError("incomplete outage drill")
    for item in report["runs"]:
        if (item["workerExit"] != "SIGKILL" or item["controller"] != "resumed"
                or item["alarm"]["alarms"] != ["missed-scheduled-audit", "overdue-activation"]
                or item["alarm"]["workloadHealth"] != "unknown"
                or any(item[key] != "denied" for key in (
                    "expiredPermit", "incompleteDrain", "expiredDrain", "wrongSigner",
                    "changedReadBack", "duplicateWrite", "oldAuthority"))):
            raise RuntimeError("missing outage evidence")


def contracts(work):
    run("cargo", "test", "--locked", "-p", "fleet")
    run("cargo", "test", "--locked", "-p", "platform", "--features", "deployer", "fleet_access")
    run("cargo", "test", "--locked", "-p", "cli", "--bin", "aps", "--", "commands::fleet::")
    for folder in ("examples/fleet", "examples/fleet/ci", "examples/fleet/capacity",
                   "examples/fleet/traffic", "examples/fleet/outage", "examples/fleet/restore",
                   "compatibility"):
        run(PY, "-m", "unittest", "discover", "-s", folder, "-v")
    run(PY, "tests/test_release_workflow.py")
    run(PY, "-IB", "compatibility/argo_local/test_argo_local.py")
    with tempfile.TemporaryDirectory(prefix="aps-waves-") as folder:
        root = Path(folder)
        run(PY, "examples/fleet/demo.py", "--output", root / "matrix", report=work / "matrix.json")
        rebuilt = run(PY, "examples/fleet/drill/fixture.py", "--output", root / "run", report=work / "drill.json")
        check_source_custody(root / "run", rebuilt)
        lane = root / "run/delivery"
        flags = ["--policy", lane / "policy.json", "--database", lane / "state.db"]
        heads = [run(APS, "fleet", name, *flags, report=work / (name + ".json"))
                 for name in ("waves", "propose-checkpoint", "audit-waves")]
        if (not heads[0]["anchored"] or not heads[-1]["replayed"] or
                not all(item["head"] == heads[0]["head"] for item in heads)):
            raise RuntimeError("delivery audit mismatch")
    check_outage(run(PY, "-B", "examples/fleet/outage/run.py", report=work / "outage.json"))
    check_restore(run(PY, "-B", "examples/fleet/restore/run.py", report=work / "restore.json"))
    reactions(work)


def api(work):
    # Prebuild the test binaries before creating short-lived fixture credentials.
    run("cargo", "test", "--locked", "-p", "cli", "--bin", "aps", "--test", "reactive_api", "--no-run")
    staging = run(PY, "examples/fleet/lab/exercise.py", report=work / "staging.json")
    if {item["cluster"]: item["overgrantsRejected"] for item in staging["staging"]} != {
            "stg-us": 4, "stg-eu": 4}:
        raise RuntimeError("missing capture permission checks")
    run(PY, "examples/fleet/exchange/test_live.py", report=work / "exchange.json")
    check_claim(run(PY, "-B", "examples/fleet/drill/registry.py", report=work / "recovery-registry.json"))
    boot = run(PY, "examples/fleet/drill/activation.py", report=work / "bootstrap.json")
    check_release_custody(boot["custody"])
    if (boot["overgrant"] != "denied" or boot["bootstrap"] != "verified"
            or boot["issuedOvergrant"] != "denied" or boot["executor"] != "bound"
            or boot["protectedWrites"] != 0):
        raise RuntimeError("missing bootstrap permission checks")
    if boot["recovery"] != {
            "external": "github-812-2", "logical": "github-812-1", "action": "resize",
            "oldPermit": "denied", "oldTicket": "denied", "oldPlacement": "denied", "oldRetention": "denied",
            "missingTransition": "held", "drain": "simulated", "checkpoint": "simulated"}:
        raise RuntimeError("missing fresh-run recovery checks")
    if boot["placement"] != {
            "fit": True, "sameIR": True, "sameNodeCount": True, "fragmented": "held",
            "taintsAndQueue": "held", "quota": "held", "topology": "held",
            "exchangeOnHold": 0, "scheduler": "unmeasured"}:
        raise RuntimeError("missing placement preflight checks")
    run(PY, "-B", "-m", "unittest", "discover", "-s", "examples/fleet/scheduling", "-v")
    check_scheduling(run(PY, "-B", "examples/fleet/scheduling/run.py", report=work / "scheduling.json"))
    run(PY, "examples/fleet/lab/admission.py")
    cohort = run(PY, "-B", "examples/fleet/lab/cohort.py", report=work / "preview-cohort.json")
    if (cohort["epoch"] != 2 or cohort["targets"] != {
            "pr-142": {"generation": 2, "hostname": "shop-pr-142-28ec703a0936.next.preview.example.com"},
            "pr-143": {"generation": 2, "hostname": "shop-pr-143-43ec92eb0a0c.next.preview.example.com"}}
            or cohort["pendingActivation"] != "abandoned"
            or cohort["lateEnrollment"] != "fenced then enrolled without writer"
            or cohort["staleProjection"] != "held" or cohort["drain"] != "simulated"
            or cohort["readiness"] != "unmeasured" or cohort["audit"]["replayed"] is not True
            or cohort["audit"]["anchored"] is not True):
        raise RuntimeError("missing shared preview cutover evidence")
    check_signals(reactive_test(work / "signals.json", "fleet_handler_crosses_admission"))
    check_continuous(run(PY, "-B", "examples/fleet/signals/continuous.py",
                         report=work / "signal-loop.json"))
    inputs = {**os.environ, "APSIDES_COMPAT_CACHE": str(CACHE)}
    for name, check in (("handoff", check_handoff), ("routing", check_edge)):
        folder = ROOT / "examples/fleet" / name
        run(PY, "-B", "-m", "unittest", "discover", "-s", folder, "-v", env=inputs)
        check(run(PY, "-B", folder / "run.py", env=inputs, report=work / f"{name}.json"))
    run(PY, "-m", "unittest", "discover", "-s", "examples/fleet/previews", "-v")
    reactive = reactive_test(work / "reactive-api.json", "locked_bundles_reach_the_kubernetes_api")
    if (reactive["fixtures"] != 12 or reactive["invocations"] < 70
            or reactive["gitPromotion"]["excluded"] != "Helm test hooks"
            or any(reactive["gitPromotion"][key] != "held"
                   for key in ("delayedExpiry", "clockRollback", "changedInput"))):
        raise RuntimeError("incomplete reactive evidence")
    run(PY, "examples/fleet/capacity/run.py", "--aps", APS, report=work / "capacity.json")


def reactive_test(report, name, *, binary_path=None, images=None):
    run("cargo", "test", "--locked", "-p", "cli", "--test", "reactive_api", name,
        "--", "--ignored", "--exact", "--nocapture",
        env={**os.environ, "APSIDES_COMPAT_CACHE": str(CACHE), "APSIDES_REACTIVE_REPORT": str(report),
             **({"APSIDES_ARGO_CACHE": str(images)} if images else {}),
             "PATH": binary_path or os.environ["PATH"]})
    return json.loads(report.read_bytes())


def argo(work):
    images = Path(os.environ.get("APSIDES_ARGO_CACHE", ROOT / "work/compatibility/argo-cache")).resolve()
    run(PY, "-IB", "compatibility/argo_local/images.py", "--cache", images)
    run(PY, "-IB", "compatibility/argo_local/test_argo_local.py")
    check_argo(reactive_test(work / "argo.json", "capacity_reaches_argo_cd", images=images))


def flux(work):
    with tempfile.TemporaryDirectory(prefix="aps-flux-") as folder:
        tools = Path(folder) / "bin"
        run(PY, "-B", "compatibility/flux_local/binaries.py", tools, "--pull")
        check_flux(reactive_test(work / "flux.json", "promotion_reaches_flux_controllers",
                                 binary_path=str(tools) + os.pathsep + os.environ["PATH"]))


def traffic(work):
    summary = run(PY, "-B", "examples/fleet/traffic/run.py", report=work / "traffic.json")
    check_traffic(summary)
    check_routing(reactive_test(work / "routing.json", "routing_with_local_application_traffic"))


TRAFFIC_IMAGES = {
    "blue": "ghcr.io/stefanprodan/podinfo@sha256:fa2f27c1a8561097e5144bfc0853eba6054d743b68b03de4cad4675616ddefb0",
    "green": "docker.io/nginxinc/nginx-unprivileged@sha256:9b87ad3dd9f431c733f19dfb278c7eb3dba9dca381942c79818bb42f1a566a83",
}


def check_window(row, weight, stable, errors):
    def sample(actual, count, failures):
        if (not isinstance(actual, dict) or type(actual["requests"]) is not int
                or type(actual["errors"]) is not int or actual["requests"] != count
                or actual["errors"] != failures or type(actual["p95Micros"]) is not int
                or not 0 < actual["p95Micros"] <= 60_000_000
                or actual["p95BucketMs"] != 10 * ((actual["p95Micros"] + 9999) // 10000)):
            raise RuntimeError("inconsistent measured response evidence")

    if (type(row["weight"]) is not int or type(row["liveStableRequests"]) is not int
            or row["weight"] != weight or row["liveStableRequests"] != stable):
        raise RuntimeError("inconsistent live traffic counts")
    # At full weight compare the candidate with a separate 1,000-request
    # reference. The recovery window has no remaining candidate traffic.
    sample(row["stable"], stable or 1000, 0)
    if weight:
        sample(row["candidate"], 1000, errors)
    elif row["candidate"] is not None:
        raise RuntimeError("unexpected traffic after recovery")


def check_routing(report):
    blue, canary = report["blueGreen"], report["canary"]
    if (report["productionTouched"] is not False or report["routing"] != "client-side loopback"
            or report["images"] != TRAFFIC_IMAGES
            or blue["switches"] != ["blue", "green", "blue"] or len(blue["inFlightProbes"]) != 2
            or any(type(p[key]) is not int or not 1 <= p[key] <= 20_000
                   for p in blue["inFlightProbes"] for key in ("blue", "green"))
            or len(blue["mirrored"]) != 2 or canary["weights"] != [5, 25, 50, 100, 0]
            or canary["dwell"] != "simulated" or canary["routeDrift"] != "held"
            or canary["backendDrift"] != "held" or canary["abort"] != "regression"
            or [(m["decision"], m["reason"]) for m in canary["measurements"]]
            != [("advance", "stable-window")] * 3 + [
                ("complete", "verified-full-traffic"), ("abort", "regression")]):
        raise RuntimeError("incomplete routing evidence")
    for mirror, errors in zip(blue["mirrored"], (0, 20), strict=True):
        check_window(mirror, 50, 1000, errors)
    expected = [(5, 19_000, 0), (25, 3000, 0), (50, 1000, 0), (100, 0, 0), (100, 0, 20)]
    for row, counts in zip(canary["measurements"], expected, strict=True):
        check_window(row, *counts)
        if (row["decision"] != "abort"
                and row["candidate"]["p95BucketMs"] * 4 > row["stable"]["p95BucketMs"] * 5):
            raise RuntimeError("missing latency regression")
    check_window(canary["recovery"], 0, 1000, 0)


def probe_digest(probe):
    raw = json.dumps({k: v for k, v in probe.items() if k != "evidenceDigest"},
                     ensure_ascii=False, separators=(",", ":"), sort_keys=True).encode()
    return "sha256:" + sha256(raw).hexdigest()


def podinfo_config(target, host):
    identity = {"target": target, "image": TRAFFIC_IMAGES["blue"], "url": "https://" + host}
    raw = json.dumps(identity, separators=(",", ":")).encode()
    return identity, sha256(raw).hexdigest()


def check_probe(row, target, rotated, *, mixed=False):
    eu = target == "stg-eu"
    host = ("shop.next." if eu and rotated else "shop.") + ("eu" if eu else "us") + ".staging.example.com"
    identity, expected = podinfo_config(target, host)
    replicas = row.get("replicaConfigSha256")
    if (not isinstance(replicas, dict) or len(replicas) != row["replicasVerified"]
            or any(not re.fullmatch("[a-f0-9]{12}", uid) for uid in replicas)
            or row["expectedConfigSha256"] != expected):
        raise RuntimeError("incomplete replica config evidence")
    if mixed:
        _, previous = podinfo_config("stg-us", "previous.us.staging.example.com")
        if ("reported" in row or row["failure"] != "staleConfig"
                or sorted(replicas.values()) != sorted([expected, expected, previous])):
            raise RuntimeError("missing stale replica")
    elif "failure" in row or row["reported"] != identity or set(replicas.values()) != {expected}:
        raise RuntimeError("incorrect replica config")
    digests = ("irDigest", "candidateDigest", "inputDigest", "reviewDigest")
    numeric = ("reviewRevision", "observationSequence", "observedAt", "expiresAt",
               "tlsValidUntil", "deploymentGeneration", "replicasVerified")
    if (row.get("evidenceDigest") != probe_digest(row)
            or any(type(row[key]) is not int or row[key] <= 0 for key in numeric)
            or any(not re.fullmatch("sha256:[a-f0-9]{64}", row[key]) for key in digests)
            or any(not re.fullmatch("[a-f0-9]{8}(-[a-f0-9]{4}){3}-[a-f0-9]{12}", row[k])
                   for k in ("deploymentUid", "serviceUid"))
            or row["hostname"] != host or row["version"] != "6.17.0"
            or row["ingressClass"] != ("nginx-internal" if eu else "gateway-us")
            or not re.fullmatch("[a-f0-9]{64}", row["certificateSha256"])
            or row["expiresAt"] != row["observedAt"] + 120 or row["tlsValidUntil"] <= row["expiresAt"]
            or row["deploymentGeneration"] != (1 if eu and not rotated else 2)
            or row["replicasVerified"] != (2 if eu else 3)
            or row["reviewRevision"] != (3 if rotated else 1)):
        raise RuntimeError("invalid application, identity or TLS evidence")


def check_probes(old, new):
    for observations, rotated in ((old, False), (new, True)):
        if set(observations) != {"stg-eu", "stg-us"}:
            raise RuntimeError("wrong staging sites")
        for name, row in observations.items():
            check_probe(row, name, rotated)
        eu, us = observations["stg-eu"], observations["stg-us"]
        if max(r["observedAt"] for r in observations.values()) >= min(r["expiresAt"] for r in observations.values()):
            raise RuntimeError("staging observations have no common validity window")
        if len({r[k] for r in observations.values() for k in ("serviceUid", "deploymentUid")}) != 4:
            raise RuntimeError("ambiguous object identities")
        if (eu["replicaConfigSha256"].keys() & us["replicaConfigSha256"].keys()
                or eu["reviewDigest"] != us["reviewDigest"] or eu["candidateDigest"] != us["candidateDigest"]
                or any(eu[k] == us[k] for k in ("serviceUid", "deploymentUid", "certificateSha256",
                                                "inputDigest", "irDigest"))):
            raise RuntimeError("staging sites were not independently verified under one review")
    if max(r["observedAt"] for r in old.values()) >= min(r["observedAt"] for r in new.values()):
        raise RuntimeError("staging reviews out of order")
    for site in old:
        if (new[site]["reviewDigest"] == old[site]["reviewDigest"]
                or new[site]["observationSequence"] <= old[site]["observationSequence"]
                or new[site]["observedAt"] <= old[site]["observedAt"]):
            raise RuntimeError("replayed staging observation")
    dynamic = {"reviewRevision", "reviewDigest", "observedAt", "expiresAt", "observationSequence",
               "evidenceDigest"}
    unchanged = [{k: v for k, v in view["stg-us"].items() if k not in dynamic} for view in (old, new)]
    if unchanged[0] != unchanged[1]:
        raise RuntimeError("US identity changed during EU rotation")


def check_replacement(trial, staging):
    before, stale, after = (trial[name] for name in ("before", "stale", "after"))
    us, eu = staging["stg-us"], staging["stg-eu"]
    stable = ("candidateDigest", "reviewDigest", "inputDigest", "irDigest", "deploymentUid", "serviceUid",
              "certificateSha256", "tlsValidUntil")
    for row in (before, stale, after):
        check_probe(row, "stg-us", False, mixed=row is stale)
        if (row["replicaConfigSha256"].keys() & eu["replicaConfigSha256"].keys()
                or any(row[k] != us[k] for k in stable)):
            raise RuntimeError("replacement changed the reviewed workload")
    current = stale["expectedConfigSha256"]
    retained = {k for k, v in stale["replicaConfigSha256"].items() if v == current}
    pools = [set(r["replicaConfigSha256"]) for r in (before, stale, after)]
    if (trial["whileStale"] != "refused" or trial["afterReplacement"] != "eligible"
            or any(a & b != retained for a, b in ((pools[0], pools[1]), (pools[1], pools[2]), (pools[0], pools[2])))
            or not eu["observedAt"] <= before["observedAt"] <= stale["observedAt"] <= after["observedAt"]
            or not after["observedAt"] <= us["observedAt"] < eu["expiresAt"]
            or stale["observedAt"] >= before["expiresAt"]
            or stale["observationSequence"] != before["observationSequence"] + 1
            or after["observationSequence"] != stale["observationSequence"] + 1
            or us["observationSequence"] != after["observationSequence"] + 2):
        raise RuntimeError("missing refusal or recovery with two retained replicas")


def check_traffic(summary):
    if (summary["mode"] != "local-containers-and-isolated-apis" or summary["approval"] != "test keys"
            or summary["qa"] != "simulated" or summary["registry"] != "simulated"
            or summary["audit"]["replayed"] is not True or summary["audit"]["anchored"] is not True
            or summary["productionTouched"] is not False or summary["editedIR"] != "rejected"
            or any(summary[key] != "unchanged" for key in ("sameInput", "equivalentEdit", "restart"))
            or summary["sharedCertificate"] != "refused"
            or summary["partialPromotion"] != "held" or summary["outage"] != "held"
            or summary["completePromotion"] != "eligible"
            or {k: v["replicasVerified"] for k, v in summary["staging"].items()} != {"stg-eu": 2, "stg-us": 3}):
        raise RuntimeError("incomplete traffic evidence")
    rotation = summary["retarget"]
    old = summary["staging"]
    new = rotation["newEvidence"]
    check_probes(old, new)
    check_replacement(summary["mixedReplicas"], old)
    before, after = old["stg-eu"], new["stg-eu"]
    if (rotation["changed"] != ["stg-eu"] or rotation["retained"] != ["qa", "stg-us"]
            or rotation["candidate"] != "unchanged" or rotation["euHost"] != "shop.next.eu.staging.example.com"
            or rotation["euGeneration"] != 2 or rotation["usGeneration"] != 2
            or rotation["usObjects"] != "unchanged" or rotation["preprodBeforeReadback"] != "held"
            or rotation["preprod"] != "eligible"
            or rotation["oldListener"] != "refused"
            or before["deploymentGeneration"] != 1 or after["deploymentGeneration"] != 2
            or after["hostname"] != rotation["euHost"] or after["replicasVerified"] != 2
            or any(before[k] != after[k] for k in ("serviceUid", "deploymentUid", "candidateDigest"))
            or any(before[k] == after[k] for k in ("inputDigest", "irDigest", "hostname", "certificateSha256"))):
        raise RuntimeError("incomplete staging revalidation")


def partners(work):
    run(PY, "compatibility/qualify.py", "--cache", CACHE, "--output", work / "upstream", "--aps", APS)
    run(PY, "-B", "-m", "unittest", "discover", "-s", "compatibility/operators", "-v",
        env={**os.environ, "APSIDES_OPERATOR_CACHE": str(CACHE)})
    for profile in ("stg-eu", "stg-us"):
        run(PY, "-B", "compatibility/operators/run.py", "--cache", CACHE, "--aps", APS,
            "--profile", profile, "--output", work / profile)


if __name__ == "__main__":
    checks = {"contracts": contracts, "api": api, "traffic": traffic, "partners": partners,
              "flux": flux, "argo": argo}
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("check", choices=checks)
    args = parser.parse_args()
    os.chdir(ROOT)
    os.umask(0o077)
    destination = ROOT / "work/fleet-evidence"
    destination.mkdir(parents=True, exist_ok=True)
    evidence = Path(tempfile.mkdtemp(prefix=args.check + "-", dir=destination))
    print("Evidence", evidence, flush=True)
    checks[args.check](evidence)
    (evidence / "passed").write_text(args.check + "\n")
