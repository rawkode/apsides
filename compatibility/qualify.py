"""Exercise locked renderers and aps compile. No Kubernetes API, Git writes or Helm installs."""
import argparse
import json
import sys
import subprocess
from pathlib import Path

import yaml

from contracts import reviewed_values, sources
from lab import Hold, canonical, digest, documents, guestbook_values, lab, podinfo_values, require, run, select
from native import compile_native, normalize
from pins import ARGO, FLUX, KUBE, OFFLINE, PODINFO, TENANTS

UNTESTED = ("sync", "upgrade", "drift", "conflict", "restart", "rollback", "teardown")
REJECTED = "rejected by design"
PROFILES = {"stg-eu": ("staging", 2), "stg-us": ("staging", 3), "production": ("production", 6)}


def test_render(rows, name, render, *, stable=True, namespace="compat-import", aps=None, output=None):
    """Assert the expected boundary. Never accept a tool failure as an importer rejection."""
    row = {"fixture": name, "render": "failed", "import": "untested",
           **dict.fromkeys(UNTESTED, "untested")}
    rows.append(row)
    one, two = render(), render()
    same = canonical(one) == canonical(two)
    row.update(objects=len(one), kinds=sorted({doc["kind"] for doc in one}), repeatable=same)
    require(stable == same, "unexpected renderer stability")
    if not same:
        row.update(render=REJECTED, reason="unequal canonical renders")
        return
    row["render"] = "passed"
    if aps is not None:
        row["irDigest"] = compile_native(aps, one, namespace, output)
        row["import"] = "passed"
    else:
        try:
            normalize(one, namespace)
        except Hold as error:
            row["import"] = REJECTED
            row["reason"] = str(error)
        else:
            raise Hold("negative fixture became representable, review the import contract")
    # Never publish raw rendered documents or hashes of Secret-bearing releases.
    if "Secret" not in row["kinds"]:
        row["manifestDigest"] = digest(one)
    return one


def argo_checks(l, rows, aps, output):
    # The full upstream chart has a Helm nil dereference. Failure must be this specific one.
    for _ in range(2):
        result = subprocess.run([l.helm, "template", "apps", l.argo / "apps", "--kube-version", KUBE],
                                capture_output=True, env=l.env, timeout=60)
        require(result.returncode and b".destination.namespace" in result.stderr and
                b"nil pointer" in result.stderr, "unexpected upstream apps result")
    rows.append({"fixture": "argo/apps upstream", "render": "failed",
                 "reason": "missing destination on an application entry", "import": "untested",
                 **dict.fromkeys(UNTESTED, "untested")})
    app, = test_render(rows, "argo/apps isolated + explicit destination", lambda: [l.argo_application()])
    require(app["spec"]["source"]["targetRevision"] == ARGO, "wrong app revision")
    chart = l.argo / "helm-guestbook"
    test_render(rows, "argo/helm-guestbook upstream", lambda: l.render(chart, "helm-guestbook"))
    test_render(rows, "argo/helm-hooks upstream", lambda: documents((l.argo / "helm-hooks/manifests.yaml").read_bytes()))
    require("hook" in rows[-1]["reason"], "hook not detected")
    # Independent positive controls. Never carve a successful subset out of the failed release.
    for app_id in ("app-a", "app-b"):
        path = l.argo / "lightweight" / app_id / "configmap.yaml"
        test_render(rows, f"argo/lightweight/{app_id}", lambda: documents(path.read_bytes()),
                    aps=aps, output=output / app_id)
    for profile, (_, replicas) in PROFILES.items():
        overlay = guestbook_values(replicas)
        rendered = test_render(rows, "argo/helm-guestbook " + profile,
                               lambda: l.render(chart, "helm-guestbook", overlay))
        require(select(rendered, "Deployment")["spec"]["replicas"] == replicas, "guestbook replica override")
        rows[-1].update(valuesDigest=digest(overlay), profile=profile)


def flux_checks(l, rows):
    for environment in ("staging", "production"):
        releases = test_render(rows, "flux/apps/" + environment,
                               lambda: l.kustomize(l.flux / "apps" / environment))
        test_render(rows, "flux-multi-tenancy/tenants/" + environment,
                    lambda: l.kustomize(l.tenants / "tenants" / environment))
        values = select(releases, "HelmRelease")["spec"]["values"]
        test_render(rows, "flux/podinfo " + environment + " upstream values",
                    lambda: l.render(l.root / "podinfo.tgz", "podinfo", values), stable=False)
        rows[-1].update(valuesDigest=digest(values), chart=PODINFO)
    for profile, (environment, replicas) in PROFILES.items():
        release = l.flux_release(environment)
        overlay = podinfo_values(release, profile, replicas)
        docs = test_render(rows, "flux/podinfo " + profile + " runtime only",
                           lambda: l.render(l.root / "podinfo.tgz", "podinfo", overlay, skip_tests=True),
                           namespace="podinfo")
        route = select(docs, "HTTPRoute")
        deployment = select(docs, "Deployment", "podinfo")
        select(docs, "Deployment", "podinfo-redis")
        require(deployment["spec"]["replicas"] == replicas and
                route["spec"]["hostnames"] == [f"podinfo.{profile}.example.test"], "overlay mismatch")
        rows[-1].update(profile=profile, valuesDigest=digest(overlay), chart=PODINFO,
                        excluded="Helm test hooks only. Full release remains rejected.")
    for operator in ("cert-manager", "external-secrets", "prometheus", "grafana", "ingress-nginx"):
        test_render(rows, operator + " defaults", lambda: l.render(l.root / (operator + ".tgz"), operator),
                    stable=operator != "grafana")


def field_checks(l, rows, aps, output):
    values, origins = reviewed_values(
        [{"kind": "ConfigMap", "name": "optional", "optional": True},
         {"kind": "ConfigMap", "name": "region", "targetPath": "replicaCount"}],
        {"region": {"values.yaml": 3}}, {"replicaCount": 2}, {"replicaCount": ["inline", "region"]})
    rendered = l.render(l.argo / "helm-guestbook", "helm-guestbook", values)
    require(select(rendered, "Deployment")["spec"]["replicas"] == 3, "B3 targetPath mismatch")
    rows.append({"fixture": "B3 public targetPath model + real Helm", "history": origins,
                 "actualReplicas": 3, "render": "passed", "import": "untested", **dict.fromkeys(UNTESTED, "untested")})

    # One controlled chart exercises the actual compiler for all supported builtin kinds.
    # A Kubernetes capability change and a values change have independent effects.
    chart = Path(__file__).parent / "controls"
    for kube in ("1.33.0", KUBE):
        docs = test_render(rows, "B1 controlled capability " + kube,
                           lambda: l.render(chart, "control", guestbook_values(2), kube=kube),
                           aps=aps, output=output / ("control-" + kube))
        rows[-1]["inventory"] = [doc["kind"] + "/" + doc["metadata"]["name"] for doc in docs]
    require(len(rows[-1]["inventory"]) == 3 and len(rows[-2]["inventory"]) == 2, "capability change missed")
    delegated = {**guestbook_values(2), "delegated": True}
    docs = test_render(rows, "B5 delegated replica omission", lambda: l.render(chart, "control", delegated),
                       aps=aps, output=output / "delegated")
    require("replicas" not in select(docs, "Deployment")["spec"], "delegated field was written")
    test_render(rows, "B4 random control", lambda: l.render(chart, "control", {"randomize": True}), stable=False)


def qualify(cache, output, aps):
    output.mkdir(parents=True, exist_ok=True)
    rows = []
    report = {"profile": KUBE, "owner": "delivery engineering", "mode": "offline",
              "schemaVersion": "apsides.dev/compatibility/v1", "fixtures": rows, "checksPassed": False,
              "pyyaml": yaml.__version__, "pins": OFFLINE, "sourceVector": sources([
                  {"id": i, "repo": repo, "path": path, "revision": revision}
                  for i, repo, path, revision in [
                      ("argo-app", "argoproj/argocd-example-apps", "apps", ARGO),
                      ("argo-chart", "argoproj/argocd-example-apps", "helm-guestbook", ARGO),
                      ("flux", "fluxcd/flux2-kustomize-helm-example", "apps", FLUX),
                      ("tenants", "fluxcd/flux2-multi-tenancy", "tenants", TENANTS)]])}
    try:
        with lab(cache) as l:
            report["helm"] = run([l.helm, "version", "--short"], env=l.env).decode().strip()
            report["kubectl"] = json.loads(run([l.kubectl, "version", "--client", "-ojson"], env=l.env))
            # Ephemeral native artifacts are re-created on every run. Persist only reviewed observations.
            argo_checks(l, rows, aps, l.root / "imports")
            flux_checks(l, rows)
            field_checks(l, rows, aps, l.root / "imports")
            report["checksPassed"] = True
    finally:
        (output / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    print(f"{len(rows)} expected offline outcomes verified. See {output / 'report.json'}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cache", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--aps", type=Path, default=Path("target/debug/aps"))
    args = parser.parse_args()
    try:
        qualify(args.cache, args.output, args.aps)
    except Hold as error:
        sys.exit(f"compatibility hold: {error}")
