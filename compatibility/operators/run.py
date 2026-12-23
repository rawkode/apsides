"""Private chart acceptance, including isolated API checks unless --render-only."""
import argparse
import json
import os
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent), str(HERE.parents[1] / "examples/fleet/lab")]

from admission import check_api
from fixtures import CHARTS, IMAGES, PEER, custom, overlay, validate
from lab import Hold, digest, lab
from native import compile_native
from pins import KUBE, OFFLINE
from qualify import UNTESTED, repeat_render


def prepare(l, aps, rows, profile):
    cases = {}
    for chart in CHARTS:
        archive = l.root / (chart + ".tgz")
        repeat_render(rows, chart + " upstream", lambda: l.render(archive, chart), stable=chart != "grafana")
        source = {"archive": OFFLINE[archive.name][0], "sha256": OFFLINE[archive.name][1]}
        rows[-1].update(source=source)
        revisions = [profile + "-v1", profile + "-v2"]
        plans = []
        for revision in revisions:
            values = overlay(chart, revision)
            docs = repeat_render(rows, chart + " " + revision, lambda: l.render(archive, chart, values))
            validate(chart, docs, revision)
            rows[-1].update(source=source, valuesDigest=digest(values), samplesDigest=digest(custom(chart, revision)),
                            images=sorted(IMAGES[chart]))
            plans.append(docs)
        peer = {"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": PEER, "namespace": chart},
                "data": {"profile": profile, "partner": chart}}
        output = l.root / ("compiled-" + chart)
        candidate = rows.pop()
        row = rows[-1]
        row.update(candidate={k: v for k, v in candidate.items() if k not in UNTESTED},
                   api={"status": "untested"}, peerImport="failed")
        ir_digest = compile_native(aps, [peer], chart, output)
        compiled, = json.loads((output / "ir.json").read_text())["resources"]
        row.update(peerImport="passed", peerIrDigest=ir_digest)
        cases[chart] = {"row": row, "plans": plans, "revisions": revisions, "peer": compiled["desired"]}
    return cases


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--cache", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True, help="Fresh evidence directory")
    parser.add_argument("--aps", type=Path, default=Path("target/debug/aps"))
    parser.add_argument("--profile", choices=["stg-eu", "stg-us"], default="stg-eu")
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--render-only", action="store_true", help="Skip the disposable API")
    group.add_argument("--kind", choices=["create-disposable"], help="Also run live on a new kind cluster")
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=False)
    report = {"schemaVersion": "apsides.dev/operator-lab/v1", "kubernetes": KUBE,
              "profile": args.profile, "status": "failed", "fixtures": [], "kind": "untested",
              "mode": "kind" if args.kind else "render" if args.render_only else "api"}
    try:
        with lab(args.cache) as l:
            cases = prepare(l, args.aps, report["fixtures"], args.profile)
            # The loopback fixture launches etcd and kube-apiserver from PATH.
            # Never forward ambient ETCD_* settings, proxy or credential variables.
            path = os.environ["PATH"]
            os.environ.clear()
            os.environ.update(l.env, PATH=path)
            if not args.render_only:
                check_api(cases)
            if args.kind:
                from disposable import check_kind
                check_kind(l, cases, report)
        report["status"] = "passed"
    except Hold as exc:
        report["error"] = str(exc)
    except Exception:
        report["error"] = "unavailable prerequisite, invalid pin or unexpected API result"
    finally:
        (args.output / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    print("operator lab", report["status"], args.output / "report.json")
    if report["status"] != "passed":
        print(report["error"], file=sys.stderr)
    return int(report["status"] != "passed")


if __name__ == "__main__":
    sys.exit(main())
