"""Run the fleet contracts and retain only synthetic, portable evidence."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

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
                   "examples/fleet/traffic", "examples/fleet/outage", "compatibility"):
        run(PY, "-m", "unittest", "discover", "-s", folder, "-v")
    run(PY, "tests/test_release_workflow.py")
    with tempfile.TemporaryDirectory(prefix="aps-waves-") as folder:
        root = Path(folder)
        run(PY, "examples/fleet/demo.py", "--output", root / "matrix", report=work / "matrix.json")
        run(PY, "examples/fleet/drill/fixture.py", "--output", root / "run", report=work / "drill.json")
        lane = root / "run/delivery"
        flags = ["--policy", lane / "policy.json", "--database", lane / "state.db"]
        heads = [run(APS, "fleet", name, *flags, report=work / (name + ".json"))
                 for name in ("waves", "propose-checkpoint", "audit-waves")]
        if (not heads[0]["anchored"] or not heads[-1]["replayed"] or
                not all(item["head"] == heads[0]["head"] for item in heads)):
            raise RuntimeError("delivery audit mismatch")
    check_outage(run(PY, "-B", "examples/fleet/outage/run.py", report=work / "outage.json"))
    reactions(work)


def api(work):
    # Prebuild the test binaries before creating short-lived fixture credentials.
    run("cargo", "test", "--locked", "-p", "cli", "--bin", "aps", "--test", "reactive_api", "--no-run")
    staging = run(PY, "examples/fleet/lab/exercise.py", report=work / "staging.json")
    if {item["cluster"]: item["overgrantsRejected"] for item in staging["staging"]} != {
            "stg-us": 4, "stg-eu": 4}:
        raise RuntimeError("missing capture permission checks")
    run(PY, "examples/fleet/exchange/test_live.py", report=work / "exchange.json")
    boot = run(PY, "examples/fleet/drill/activation.py", report=work / "bootstrap.json")
    if (boot["overgrant"] != "denied" or boot["bootstrap"] != "verified"
            or boot["issuedOvergrant"] != "denied" or boot["executor"] != "bound"
            or boot["protectedWrites"] != 0):
        raise RuntimeError("missing bootstrap permission checks")
    run(PY, "examples/fleet/lab/admission.py")
    run(PY, "-m", "unittest", "discover", "-s", "examples/fleet/previews", "-v")
    reactive = reactive_test(work / "reactive-api.json", "locked_bundles_reach_the_kubernetes_api")
    if (reactive["fixtures"] != 12 or reactive["invocations"] < 70
            or reactive["gitPromotion"]["excluded"] != "Helm test hooks"
            or any(reactive["gitPromotion"][key] != "held"
                   for key in ("delayedExpiry", "clockRollback", "changedInput"))):
        raise RuntimeError("incomplete reactive evidence")
    run(PY, "examples/fleet/capacity/run.py", "--aps", APS, report=work / "capacity.json")


def reactive_test(report, name):
    run("cargo", "test", "--locked", "-p", "cli", "--test", "reactive_api", name,
        "--", "--ignored", "--exact", "--nocapture",
        env={**os.environ, "APSIDES_COMPAT_CACHE": str(CACHE), "APSIDES_REACTIVE_REPORT": str(report)})
    return json.loads(report.read_bytes())


def traffic(work):
    summary = run(PY, "-B", "examples/fleet/traffic/run.py", report=work / "traffic.json")
    check_traffic(summary)
    check_routing(reactive_test(work / "routing.json", "routing_with_local_application_traffic"))


def check_routing(report):
    blue, canary = report["blueGreen"], report["canary"]
    if (report["productionTouched"] is not False or report["routing"] != "client-side loopback"
            or blue["switches"] != ["blue", "green", "blue"] or len(blue["inFlightProbes"]) != 2
            or any(min(p["blue"], p["green"]) <= 0 for p in blue["inFlightProbes"])
            or [r["candidate"]["errors"] for r in blue["mirrored"]] != [0, 20]
            or canary["weights"] != [5, 25, 50, 100, 0] or canary["dwell"] != "simulated"
            or canary["recovery"]["liveStableRequests"] != 1000 or canary["recovery"]["candidate"]
            or canary["recovery"]["stable"]["errors"] != 0 or canary["abort"] != "regression"
            or [(m["weight"], m["decision"], m["candidate"]["errors"])
                for m in canary["measurements"]] != [(5, "advance", 0), (25, "advance", 0),
                   (50, "advance", 0), (100, "complete", 0), (100, "abort", 20)]):
        raise RuntimeError("incomplete routing evidence")
    for row in canary["measurements"]:
        count = row["candidate"]["requests"]
        if (count < 1000 or row["stable"]["requests"] < 1000 or row["stable"]["errors"] != 0
                or count * 100 != row["weight"] * (count + row["liveStableRequests"])):
            raise RuntimeError("inconsistent measured request counts")


def check_traffic(summary):
    if (summary["audit"]["replayed"] is not True or summary["audit"]["anchored"] is not True
            or summary["productionTouched"] is not False or summary["editedIR"] != "rejected"
            or any(summary[key] != "unchanged" for key in ("sameInput", "equivalentEdit", "restart"))
            or summary["partialPromotion"] != "held" or summary["outage"] != "held"
            or summary["completePromotion"] != "eligible"
            or {k: v["replicasVerified"] for k, v in summary["staging"].items()} != {"stg-eu": 2, "stg-us": 3}):
        raise RuntimeError("incomplete traffic evidence")


def partners(work):
    run(PY, "compatibility/qualify.py", "--cache", CACHE, "--output", work / "upstream", "--aps", APS)
    run(PY, "-B", "-m", "unittest", "discover", "-s", "compatibility/operators", "-v",
        env={**os.environ, "APSIDES_OPERATOR_CACHE": str(CACHE)})
    for profile in ("stg-eu", "stg-us"):
        run(PY, "-B", "compatibility/operators/run.py", "--cache", CACHE, "--aps", APS,
            "--profile", profile, "--output", work / profile)


if __name__ == "__main__":
    checks = {"contracts": contracts, "api": api, "traffic": traffic, "partners": partners}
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
