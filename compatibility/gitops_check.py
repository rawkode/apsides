"""Rehearse the pinned Academy and Waddle releases without production access."""
import argparse
import copy
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
from contextlib import ExitStack
from pathlib import Path

from gitops import academy, api, consumer, native, oci, sources
from gitops.publication import academy_jobs, canonical, kustomize, waddle_job

ROOT = Path(__file__).resolve().parents[1]
CLUSTERS = {"academy": ("bootstrap", "academy", "guardrails"), "waddle": ("waddle",)}
sys.path.insert(0, str(ROOT / "examples/fleet/lab"))
from control_plane import control_plane


def review_normalizations(name, changes, requested):
    """Independently replay only the reviewed edits to Academy's Cilium chart."""
    if len(changes) != (9 if name == "bootstrap" else 0):
        raise ValueError(f"unexpected number of {name} normalizations")
    for change in changes:
        node = requested[change["object"] - 1]
        *parents, key = change["path"].lstrip("/").split("/")
        for field in parents:
            node = node[int(field)] if isinstance(node, list) else node[field]
        if (change["action"] == "omit-optional-null" and node[key] is None and
                key in {"annotations", "priorityClassName", "volumeMounts"}):
            del node[key]
        elif change["action"] == "stringify-quantity" and key == "cpu" and node[key] == 1:
            node[key] = "1"
        else:
            raise ValueError("unexpected change to the rendered Cilium manifests")


def candidate(run, checkout, artifact, name, rendered, original_digest):
    """Edit only the shared values data, then independently predict API changes."""
    if name == "bootstrap":
        return [], None
    source = checkout / "program.tsx"
    source_bytes = source.read_bytes()
    data = checkout / "release.values.json"
    values = json.loads(data.read_bytes())
    desired = copy.deepcopy(rendered)
    if name == "academy":
        if values != {"TARTAN_IMAGE": academy.IMAGE + ":latest", "TARTAN_REVISION": "latest"}:
            raise ValueError("unexpected Academy parameters")
        digest = hashlib.sha256(b"test-only:tartan").hexdigest()
        values.update(TARTAN_IMAGE=academy.IMAGE + "@sha256:" + digest, TARTAN_REVISION=digest[:40])
        [app] = [o for o in desired if o["kind"] == "Deployment" and o["metadata"]["name"] == "tartan"]
        academy.check_release(app, academy.IMAGE + ":latest", "latest")
        pod = app["spec"]["template"]["spec"]
        for container in (pod["containers"][0], *pod["initContainers"]):
            container["image"] = values["TARTAN_IMAGE"]
        pod["containers"][0]["env"][0]["value"] = values["TARTAN_REVISION"]
        expected = {("Deployment", "tartan"): academy.IMAGE_PATHS | {academy.REVISION_PATH}}
    else:
        [config] = [o for o in desired if o["kind"] == "ConfigMap"
                    and o["metadata"]["name"] == "waddle-next-server-image"]
        [server] = [o for o in desired if o["kind"] == "WaddleServer"]
        if values != config["data"]:
            raise ValueError("unexpected Waddle parameters")
        for key in values:
            digest = hashlib.sha256(("revision-two:" + key).encode()).hexdigest()
            values[key] = digest[:40] if key.endswith("_GIT_SHA") else "sha256:" + digest
        config["data"] = values
        server["spec"]["image"]["digest"] = values["WADDLE_NEXT_SERVER_IMAGE_DIGEST"]
        for module, key in zip(server["spec"]["extensions"]["modules"], api.EXTENSIONS, strict=True):
            module["digest"] = values[f"WADDLE_NEXT_EXT_{key}_DIGEST"]
        expected = {("ConfigMap", config["metadata"]["name"]): {"/data"},
                    ("WaddleServer", "waddle"): {"/spec/image/digest",
                                                 *(f"/spec/extensions/modules/{i}/digest" for i in range(3))}}
    data.write_text(json.dumps(values, indent=2) + "\n")
    run("lock", "--source", source, "--refresh", "--values-only")
    output = artifact.with_name(name + "-candidate")
    revision = json.loads(run("compile", "--source", source, "--output", output))
    comparison = json.loads(run("diff", "--base", artifact, "--head", output, "--desired", "--format", "json"))
    delta = comparison["desired"]
    if (delta["baseIrDigest"] != original_digest or delta["headIrDigest"] != revision["irDigest"] or
            any(comparison["diff"]["permissions"].values()) or
            any(c["change"] != "changed" or c["truncated"] for c in delta["changes"]) or
            len(delta["changes"]) != len(expected) or
            {(c["kind"], c["name"]): set(c["paths"]) for c in delta["changes"]} != expected):
        raise ValueError(f"unexpected {name} release diff")
    parameters = ROOT / f"compatibility/gitops/{name}.parameters.json"
    promotion = ("render", "--base", artifact, "--artifact", output, "--expect-ir-digest", revision["irDigest"])
    published = run(*promotion, "--parameters", parameters, "--format", "json")
    # Only the gated path invokes Bun before Rust prints the List. A child
    # changing the pipe to nonblocking mode used to truncate that response.
    if published != run("render", "--artifact", output, "--format", "json"):
        raise ValueError("promotion changed the rendered bytes")
    updated = json.loads(published)["items"]
    # Omit one changed field from the platform-owned map. For Waddle this
    # includes a key inside the normally redacted release ConfigMap.
    narrower = json.loads(parameters.read_bytes())
    if name == "academy":
        narrower["TARTAN_IMAGE"].pop()
    else:
        del narrower["WADDLE_NEXT_SERVER_GIT_SHA"]
    incomplete = artifact.with_name(name + "-incomplete.json")
    incomplete.write_text(json.dumps(narrower))
    blocked = artifact.with_name(name + "-unexpected")

    def denied(reason, *args):
        try:
            run(*args, "--directory", blocked, capture_error=True)
        except subprocess.CalledProcessError as error:
            if error.returncode != 1 or reason not in error.stderr or error.stdout or blocked.exists():
                raise
        else:
            raise ValueError("an unapproved change reached publication")

    denied("promotion changed an unselected field", *promotion, "--parameters", incomplete)
    rollback = ("render", "--base", output, "--artifact", artifact, "--parameters", parameters,
                "--expect-ir-digest", original_digest)
    if name == "academy":
        # The historical Tartan tag would reintroduce a mutable image.
        denied("promotion cannot replace a pinned container image", *rollback)
    else:
        restored = json.loads(run(*rollback, "--format", "json"))["items"]
        if canonical(restored) != canonical(rendered):
            raise ValueError("rollback did not restore the reviewed inventory")
    if source.read_bytes() != source_bytes or canonical(updated) != canonical(desired):
        raise ValueError(f"{name} candidate changed unrelated fields")
    changed = [obj for obj in updated if (obj["kind"], obj["metadata"]["name"]) in expected]
    return changed, native.Plan(json.loads((output / "ir.json").read_text()), revision["irDigest"])


def guardrails(aps, root):
    """Compile the restricted application with the same CLI as the imports."""
    output = root / "guardrails-artifact"
    source = ROOT / "examples/guardrails/program.tsx"
    platform = source.parent / "platform"

    def run(*args):
        return json.loads(subprocess.check_output([aps, *args], timeout=300,
                              env={**os.environ, "KUBECONFIG": os.devnull}))
    compiled = run("compile", "--source", source, "--output", output)
    lint = run("lint", "--artifact", output, "--rules", platform / "rules.ts")
    digest = "sha256:" + hashlib.sha256((platform / "apsides.lock.json").read_bytes()).hexdigest()
    if (lint["status"] != "passed" or lint["irDigest"] != compiled["irDigest"] or
            lint["platform"]["lockDigest"] != digest or "platform/no-automatic-token" not in lint["policies"]):
        raise ValueError("guardrails failed independent review")
    objects = run("render", "--artifact", output, "--format", "json")["items"]
    plan = native.Plan(json.loads((output / "ir.json").read_text()), compiled["irDigest"])
    return api.Release("guardrails", objects, plan, json.loads((output / "rbac.json").read_text())["items"], [])


def lint_inventory(aps, stream, discovery, normalize, imported, lint):
    """An existing manifest pipeline and its TSX migration should flag the same risks."""
    args = [aps, "lint", "--profile", lint["profile"], "--file", "-", "--api-resources", discovery]
    if normalize:
        args.append("--normalize")
    result = subprocess.run(args, input=stream, capture_output=True, text=True, timeout=300,
                            env={**os.environ, "KUBECONFIG": os.devnull})
    direct = json.loads(result.stdout)
    expected = {
        "digest": "sha256:" + hashlib.sha256(stream.encode()).hexdigest(),
        "apiResourcesDigest": "sha256:" + hashlib.sha256(discovery.read_bytes()).hexdigest(),
        "namespace": "default", "normalizations": imported["normalizations"],
    }
    if (result.returncode != 1 or direct["manifest"] != expected or direct["status"] != "denied"
            or direct["resources"] != lint["resources"] or direct["policies"] != lint["policies"]):
        raise ValueError("manifest policy did not bind its inputs or decision")
    lines = stream.splitlines()
    for finding in direct["findings"]:
        source = finding["source"]
        if (source["file"] != "<stdin>" or not 1 <= source["line"] <= len(lines)
                or not 1 <= source["column"] <= len(lines[source["line"] - 1]) + 1):
            raise ValueError("finding does not locate an input YAML field")

    def issues(report):
        return [{k: v for k, v in item.items() if k != "source"} for item in report["findings"]]
    if issues(direct) != issues(lint):
        raise ValueError("original manifests and compiled plan disagree on policy findings")


def check(aps, root, name, bundle, discovery):
    def run(*args, data=None, capture_error=False):
        # A blocked GitOps reader must never cause a repeated or truncated
        # chunk. Linux lets us exercise this with a one-page output pipe.
        pipe = 4096 if sys.platform == "linux" and args[0] == "render" else -1
        return subprocess.run([aps, *args], input=data, check=True, timeout=300, text=True, pipesize=pipe,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE if capture_error or args[0] == "check" else None,
                              env={**os.environ, "KUBECONFIG": os.devnull}).stdout

    project = root / (name + "-project")
    artifact = root / (name + "-artifact")
    inputs = dict(bundle)
    if name == "academy":
        cloud = inputs["rawkode.cloud"]
        inputs["rawkode.cloud"] = academy.platform(cloud)
        blocked = root / "unfiltered-platform"
        try:
            run("import", "--id", "platform", "--directory", blocked, "--api-resources", discovery,
                data=cloud, capture_error=True)
        except subprocess.CalledProcessError as error:
            if (error.returncode != 1 or "refusing to import Secret values" not in error.stderr
                    or error.stdout or blocked.exists()):
                raise
        else:
            raise ValueError("the platform Secret was imported with its payload")
    stream = "\n---\n".join(inputs.values())
    requested = sources.documents(stream)
    options = ["--normalize"] if name == "bootstrap" else [
        "--parameters", ROOT / f"compatibility/gitops/{name}.parameters.json"]
    imported = json.loads(run("import", "--id", name, "--directory", project,
                              "--api-resources", discovery, *options, data=stream))
    review_normalizations(name, imported["normalizations"], requested)
    # Recreate the project from its tracked files, as it would arrive in CI.
    checkout = root / (name + "-checkout")
    checkout.mkdir()
    for source in ("apsides.lock.json", "program.tsx", "tsconfig.json", ".gitignore"):
        shutil.copyfile(project / source, checkout / source)
    if name != "bootstrap":
        if imported["values"] != "release.values.json":
            raise ValueError("expected a locked release values file")
        shutil.copyfile(project / imported["values"], checkout / imported["values"])
    definitions = json.loads(discovery.read_text())
    definitions["items"].extend(obj for obj in requested if obj["kind"] == "CustomResourceDefinition")
    inputs = root / (name + "-schemas.json")
    inputs.write_text(json.dumps(definitions))
    run("prepare", "--directory", checkout, "--api-resources", inputs)
    compiled = json.loads(run("compile", "--source", checkout / "program.tsx", "--output", artifact))
    verified = json.loads(run("verify", "--artifact", artifact))
    if verified["status"] != "integrity-verified" or any(
            receipt["irDigest"] != imported["irDigest"] for receipt in (compiled, verified)):
        raise ValueError(f"{name} did not reproduce the imported IR")

    ir = json.loads((artifact / "ir.json").read_text())
    rendered = sources.documents(run("render", "--artifact", artifact))
    as_list = json.loads(run("render", "--artifact", artifact, "--format", "json"))
    if as_list["kind"] != "List" or as_list["apiVersion"] != "v1" or rendered != as_list["items"]:
        raise ValueError(f"{name} produced different List and YAML streams "
                         f"({len(as_list['items'])} items and {len(rendered)} documents)")
    if len(requested) != {"academy": 52, "bootstrap": 47, "waddle": 94}[name]:
        raise ValueError(f"unexpected number of objects for {name}")
    expected = canonical(requested)
    if canonical(rendered) != expected or canonical(r["desired"] for r in ir["resources"]) != expected:
        raise ValueError(f"{name} lost or changed desired fields")
    kustomize(run, artifact, verified["irDigest"], requested)
    # Transport and approval are separate. Exercise the platform rules on
    # known exceptions in the unmodified pinned inventories.
    profile = "security" if name == "bootstrap" else "application"
    result = subprocess.run([aps, "lint", "--profile", profile, "--artifact", artifact], timeout=300,
                            capture_output=True, text=True, env={**os.environ, "KUBECONFIG": os.devnull})
    lint = json.loads(result.stdout)
    if result.returncode != 1 or lint["status"] != "denied" or lint["irDigest"] != compiled["irDigest"]:
        raise ValueError("expected policy denial for the verified inventory")
    lint_inventory(aps, stream, discovery, name == "bootstrap", imported, lint)
    if profile == "application":
        relationships = {"availability/disruption-budgets", "availability/replica-ownership",
                         "network/service-ports", "network/service-selectors"}
        if (lint["limitReached"] or not relationships.issubset(lint["policies"]) or
                any(f["policy"] in relationships for f in lint["findings"])):
            raise ValueError("incomplete or failed workload relationship checks")
    if name == "academy":
        engine = {obj["kind"]: obj["spec"] for obj in rendered
                  if obj["kind"] in ("StatefulSet", "PodDisruptionBudget")
                  and obj["metadata"]["name"] == "tartan-engine"
                  and obj["metadata"]["namespace"] == academy.NAMESPACE}
        if (engine["StatefulSet"]["replicas"] != 3 or engine["PodDisruptionBudget"]["maxUnavailable"] != 1
                or engine["StatefulSet"]["selector"] != engine["PodDisruptionBudget"]["selector"]):
            raise ValueError("Tartan disruption allowance changed")
    expected_rules = {"academy": {"security/rbac"}, "bootstrap": {"security/pods"},
                      "waddle": {"gitops/sources", "supply-chain/images", "security/rbac"}}[name]
    if not expected_rules.issubset({f["policy"] for f in lint["findings"]}) or any(
            not f["path"] or not f["source"]["line"] for f in lint["findings"]):
        raise ValueError("policy findings must locate the expected exceptions in TSX")
    if name == "bootstrap" and not any(f["path"] == "spec.template.spec.hostNetwork" for f in lint["findings"]):
        raise ValueError("the Cilium network plugin requires explicit host access review")
    if name == "waddle" and not any(f["policy"] == "security/rbac" and "ConfigMap" in f["message"]
                                    and "waddle-operator-manager" in f["resource"] for f in lint["findings"]):
        raise ValueError("missing review of the operator installer's delegated ConfigMap writes")
    updated, revision = candidate(run, checkout, artifact, name, rendered, verified["irDigest"])
    if name == "academy":
        academy_jobs(run, root, bundle, discovery)
    elif name == "waddle":
        waddle_job(run, root, rendered, updated)
    repo = "academy" if name == "bootstrap" else name
    print(json.dumps({"project": name, "commit": sources.PROJECTS[repo][1], "inputs": len(bundle),
                      "objects": len(rendered), "updatedObjects": len(updated),
                      "normalizations": len(imported["normalizations"]),
                      "irDigest": verified["irDigest"], "profile": profile,
                      "expectedPolicyFindings": len(lint["findings"])}), flush=True)
    roles = json.loads((artifact / "rbac.json").read_text())["items"]
    if not roles or any(role["metadata"]["annotations"]["apsides.dev/ir-digest"] != verified["irDigest"]
                        for role in roles):
        raise ValueError("controller roles must be bound to the verified inventory")
    return api.Release(name, rendered, native.Plan(ir, verified["irDigest"]), roles, updated, revision)


def reject_incompatible_redirect(server, projects):
    """The Waddle fixture serves HTTPRoute v1 but does not support Academy's 308 redirect."""
    [route] = [obj for project in projects if project.name == "academy" for obj in project.objects
               if obj["kind"] == "HTTPRoute" and obj["metadata"]["name"] == "tartan-old-address"]
    path = "/apis/gateway.networking.k8s.io/v1/namespaces/default/httproutes/lab-redirect"
    candidate = {**route, "metadata": {"namespace": "default", "name": "lab-redirect"}}
    failure = server.request(path + "?fieldManager=schema-check&fieldValidation=Strict&dryRun=All",
                             "PATCH", candidate, content_type="application/apply-patch+yaml", expect=(422,))
    field = "spec.rules[1].filters[0].requestRedirect.statusCode"
    if (route["spec"]["rules"][1]["filters"][0]["requestRedirect"]["statusCode"] != 308
            or not any(cause.get("field") == field and cause.get("reason") == "FieldValueNotSupported"
                       for cause in failure["details"]["causes"])):
        raise ValueError("expected Gateway API 1.4.1 to reject a 308 redirect")
    server.request(path, expect=(404,))


def rehearse(projects, definitions):
    binary = native.build()
    # Separate inventories own different GatewayClasses named "cilium".
    # Preserve the real cluster boundary and fail on duplicate ownership
    # *within* a cluster. Only the CNI bootstrap needs host privileges.
    for cluster, names in CLUSTERS.items():
        selected = [p for p in projects if p.name in names]
        if sorted(names) != sorted(p.name for p in selected):
            raise ValueError(f"incomplete inventory for {cluster}")
        # CEL compilation for operator CRDs can take several seconds. Wait
        # for the original response instead of resending a timed-out write.
        users = [*names, "path-provider"] if cluster == "academy" else names
        with control_plane(users=users, network_bootstrap="bootstrap" in names, request_timeout=30) as server:
            result = api.verify(server, selected, definitions[cluster], binary)
            if cluster == "waddle":
                reject_incompatible_redirect(server, projects)
                result["incompatibleRedirect"] = "denied"
            print(json.dumps({"cluster": cluster, **result}), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cache", type=Path, default=ROOT / "work/gitops")
    parser.add_argument("--aps", type=Path, default=ROOT / "target/debug/aps")
    parser.add_argument("--api", action="store_true", help="Start private etcd and kube-apiserver")
    parser.add_argument("--oci", action="store_true", help="Test Flux publication to a local registry (Linux amd64)")
    parser.add_argument("--controllers", action="store_true",
                        help="Reconcile Tartan and Waddle with pinned Flux controllers (requires --api --oci)")
    parser.add_argument("--output", type=Path, help="Keep review projects and artifacts in a fresh directory")
    args = parser.parse_args()
    if args.controllers and not (args.oci and args.api):
        parser.error("--controllers requires --api and --oci")
    kubectl = shutil.which("kubectl")
    if kubectl is None:
        raise RuntimeError("provide kubectl from scripts/fleet_api_tools.sh on PATH")
    with ExitStack() as stack:
        if args.output:
            root = args.output.resolve()
            root.mkdir(mode=0o700)
        else:
            root = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="apsides-gitops-")))
        bundles = list(sources.projects(args.cache, Path(kubectl).resolve(), root))
        definitions = {}
        discovery = {}
        for cluster, names in CLUSTERS.items():
            objects = [doc for name, bundle in bundles if name in names
                       for text in bundle.values() for doc in sources.documents(text)]
            definitions[cluster] = sources.definitions(args.cache, objects, cluster)
            path = root / f"{cluster}-api-resources.json"
            path.write_text(json.dumps({"apiVersion": "v1", "kind": "List", "items": definitions[cluster]}))
            discovery.update(dict.fromkeys(names, path))
        projects = [check(args.aps, root, name, bundle, discovery[name]) for name, bundle in bundles]
        if args.oci:
            [waddle] = [project for project in projects if project.name == "waddle"]
            releases = oci.verify(args.cache, root, definitions, controller_project=waddle if args.controllers else None)
            if args.api:
                with control_plane(users=["publisher", "consumer"], request_timeout=30) as server:
                    consumer.verify(server, args.cache, root, definitions["waddle"], waddle,
                                    dict(bundles)["waddle"], releases)
        if args.api:
            projects.append(guardrails(args.aps, root))
            rehearse(projects, definitions)


if __name__ == "__main__":
    main()
