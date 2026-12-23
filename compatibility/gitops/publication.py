"""Check exactly what a GitOps owner gets from a rendered directory."""
from copy import deepcopy
import hashlib
import json
from pathlib import Path
import shutil
import subprocess

from . import academy, sources

TARTAN_RULES = Path(__file__).with_name("tartan") / "rules.ts"


def canonical(objects):
    # Sort complete objects, including their metadata. Arrays inside objects
    # keep their order. Distinguish booleans, strings and numeric fields.
    return sorted(json.dumps(obj, separators=(",", ":"), sort_keys=True) for obj in objects)


def kustomize(run, artifact, digest, expected, *, policy=None, promotion=None, rules=None):
    """Round-trip the complete owner boundary, including the Kustomize build."""
    stage = artifact.with_name(artifact.name + "-root")
    gate = ["--profile", policy["profile"]] if policy else []
    if rules:
        gate.extend(["--rules", rules])
    comparison = None
    if promotion:
        base, parameters = promotion
        gate.extend(["--base", base, "--parameters", parameters])
        comparison = {
            "baseIrDigest": json.loads((base / "manifest.json").read_bytes())["irDigest"],
            "parametersDigest": "sha256:" + hashlib.sha256(parameters.read_bytes()).hexdigest(),
        }
    receipt = json.loads(run("render", "--artifact", artifact, "--directory", stage,
                             "--expect-ir-digest", digest, *gate))
    files = {p.name: "sha256:" + hashlib.sha256(p.read_bytes()).hexdigest() for p in stage.iterdir()}
    if (set(files) != {"resources.yaml", "kustomization.yaml"} or receipt["files"] != files or
            receipt["irDigest"] != digest or receipt["resources"] != len(expected) or
            receipt["status"] != "rendered" or receipt.get("policy") != policy or
            receipt.get("promotion") != comparison):
        raise ValueError(f"unexpected Kustomize root or receipt for {artifact.name}")
    documents = sources.documents(sources.render_root(shutil.which("kubectl"), stage, stage.parent))
    if canonical(documents) != canonical(expected):
        raise ValueError(f"Kustomize changed desired fields in {artifact.name}")
    return stage


def review_tartan(comparison, before, after, *, rotate, promote=True):
    """Keep app promotion and changes to the configuration authority separate."""
    old, base = before
    new, head = after
    delta = comparison["desired"]
    changes = sorted((obj["change"], obj["kind"], obj["name"], obj["paths"])
                     for obj in delta["changes"])
    if (delta["baseIrDigest"] != base or delta["headIrDigest"] != head or
            any(obj["namespace"] != academy.NAMESPACE or obj["truncated"] for obj in delta["changes"])):
        raise ValueError("incomplete Tartan comparison")
    permissions = []
    paths = academy.IMAGE_PATHS | {academy.REVISION_PATH} if promote else set()
    if rotate:
        paths.add("/spec/template/spec/volumes/1/configMap/name")
        if old == new or changes != [("added", "ConfigMap", new, []), ("changed", "Deployment", "tartan", sorted(paths)),
                                     ("removed", "ConfigMap", old, [])]:
            raise ValueError("unexpected Tartan configuration diff")
        verbs = [{"verb": verb, "namesAdded": [new], "namesRemoved": [old]} for verb in ("create", "list", "patch")]
        permissions.append({"apiGroup": "", "resource": "configmaps", "namespace": academy.NAMESPACE,
                            "verbsChanged": verbs})
    else:
        if old != new or changes != [("changed", "Deployment", "tartan", sorted(paths))]:
            raise ValueError("unexpected Tartan image promotion")
    if comparison["diff"]["permissions"] != {"added": [], "removed": [], "changed": permissions}:
        raise ValueError("unexpected Tartan permissions diff")


def compare_tartan(run, base, candidate, *, rotate=False, promote=True):
    def identity(artifact):
        resources = json.loads((artifact / "ir.json").read_bytes())["resources"]
        [config] = [r["name"] for r in resources if r["kind"] == "ConfigMap" and r["name"].startswith("tartan-config-")]
        return config, json.loads((artifact / "manifest.json").read_bytes())["irDigest"]

    comparison = json.loads(run("diff", "--base", base, "--head", candidate, "--desired", "--format", "json"))
    review_tartan(comparison, identity(base), identity(candidate), rotate=rotate, promote=promote)


def cloud_publication(root, bundles, stages):
    """One OCI artifact with two separate Flux ownership boundaries."""
    dest = root / "cloud-platform-publication"
    dest.mkdir()
    shutil.copytree(stages["cloud-platform"], dest / "platform")
    shutil.copytree(stages["cloud-config"], dest / "config")
    # Keep the two receipted roots intact. The reviewed outer overlay only
    # supplies a path string to an otherwise metadata-only Secret.
    (dest / "kustomization.yaml").write_text(json.dumps({
        "apiVersion": "kustomize.config.k8s.io/v1beta1", "kind": "Kustomization", "resources": ["platform"],
        "patches": [{"patch": json.dumps(academy.PATH_SECRET)}],
    }) + "\n")
    for directory, name in ((dest, "rawkode.cloud"), (dest / "config", "config")):
        rendered = sources.render_root(shutil.which("kubectl"), directory, root)
        if canonical(sources.documents(rendered)) != canonical(sources.documents(bundles[name])):
            raise ValueError(f"published cloud platform changed the {name} inventory")


def reject_promotion(run, base, candidate, parameters, blocked, reason):
    """Require the expected guard to stop publication before any output."""
    try:
        run("render", "--base", base, "--artifact", candidate, "--parameters", parameters,
            "--directory", blocked, capture_error=True)
    except subprocess.CalledProcessError as error:
        if error.returncode != 1 or reason not in error.stderr or error.stdout or blocked.exists():
            raise ValueError(f"expected {blocked.name} to fail before publication with {reason!r}") from error
    else:
        raise ValueError(f"unexpectedly published {blocked.name}")


def reject_tartan_substitutions(run, objects):
    """A valid digest alone cannot distinguish a lookalike repository."""
    workloads = [deepcopy(obj) for obj in objects if obj["kind"] in ("Deployment", "StatefulSet")]
    expected = []
    for obj in workloads:
        policy = "academy/tartan-engine" if obj["kind"] == "StatefulSet" else "academy/tartan-release"
        resource = f"{obj['kind'].lower()}-{academy.NAMESPACE}-{obj['metadata']['name']}"
        pod = obj["spec"]["template"]["spec"]
        for field in ("containers", "initContainers"):
            for index, container in enumerate(pod.get(field, [])):
                container["image"] = container["image"].replace("@sha256:", "-other@sha256:")
                expected.append((policy, resource, f"spec.template.spec.{field}[{index}].image"))
        if obj["metadata"]["name"] == "tartan":
            pod["containers"][0]["env"][0]["value"] = "latest"
            expected.append((policy, resource, "spec.template.spec.containers[0].env[0].value"))
    stream = "\n---\n".join(json.dumps(obj) for obj in workloads)
    try:
        run("lint", "--file", "-", "--profile", "gitops", "--rules", TARTAN_RULES, data=stream)
    except subprocess.CalledProcessError as error:
        lint = json.loads(error.stdout)
        findings = [(f["policy"], f["resource"], f["path"]) for f in lint["findings"]]
        if (error.returncode != 1 or lint["status"] != "denied" or len(findings) != 9
                or sorted(findings) != sorted(expected)):
            raise
    else:
        raise ValueError("the Academy rules accepted substitute repositories and a floating revision")


def pinned_tartan(run, root, stream, discovery):
    """Separate a one-time image review from routine application promotions."""
    app = Path(__file__).with_name("academy.parameters.json")
    companions = app.with_name("companions.parameters.json")
    baseline = root / "tartan-baseline.parameters.json"
    baseline.write_text(json.dumps({**json.loads(app.read_bytes()), **json.loads(companions.read_bytes())}))
    project = root / "tartan-pinned-job"
    source = project / "program.tsx"
    values = project / "release.values.json"
    run("import", "--id", "tartan", "--directory", project, "--api-resources", discovery,
        "--parameters", baseline, data=stream)
    options = json.loads(values.read_bytes())
    original = root / "tartan-before-pinning"
    run("compile", "--source", source, "--output", original)
    prior = original
    # Synthetic pins exercise field selection and policy without downloading
    # upstream images. No resulting artifact leaves this rehearsal.
    def pin(image, label):
        return image.rsplit(":", 1)[0] + "@sha256:" + hashlib.sha256(("lab:" + label).encode()).hexdigest()

    options.update(TARTAN_ENGINE_IMAGE=pin(options["TARTAN_ENGINE_IMAGE"], "engine"),
                   OTEL_COLLECTOR_IMAGE=pin(options["OTEL_COLLECTOR_IMAGE"], "collector"))
    for stage, parameters in (("baseline", baseline), ("app", app)):
        revision = hashlib.sha256(("lab:revision:" + stage).encode()).hexdigest()[:40]
        options.update(TARTAN_IMAGE=pin(academy.IMAGE, stage), TARTAN_REVISION=revision)
        values.write_text(json.dumps(options, indent=2) + "\n")
        run("lock", "--source", source, "--refresh", "--values-only")
        artifact = root / f"tartan-pinned-{stage}"
        digest = json.loads(run("compile", "--source", source, "--output", artifact))["irDigest"]
        lint = json.loads(run("lint", "--artifact", artifact, "--profile", "gitops", "--rules", TARTAN_RULES))
        lock = TARTAN_RULES.with_name("apsides.lock.json")
        if (lint["irDigest"] != digest or lint["status"] != "passed"
                or lint["platform"]["lockDigest"] != "sha256:" + hashlib.sha256(lock.read_bytes()).hexdigest()):
            raise ValueError("pinned Tartan release failed GitOps policy")
        if stage == "baseline":
            reject_promotion(run, prior, artifact, app, root / "tartan-unreviewed-companions",
                             "promotion changed an unselected field")
            # Even a job allowed to update all images cannot reintroduce
            # the mutable image risk removed by the reviewed baseline.
            reject_promotion(run, artifact, prior, baseline, root / "tartan-mutable-rollback",
                             "promotion cannot add indirect risks")
        expected = sources.documents(stream)
        for obj in expected:
            if obj["kind"] not in ("Deployment", "StatefulSet"):
                continue
            name = obj["metadata"]["name"]
            pod = obj["spec"]["template"]["spec"]
            key = {"tartan": "TARTAN_IMAGE", "tartan-collector": "OTEL_COLLECTOR_IMAGE",
                   "tartan-engine": "TARTAN_ENGINE_IMAGE"}[name]
            for container in [*pod.get("initContainers", []), *pod["containers"]]:
                container["image"] = options[key]
            if name == "tartan":
                pod["containers"][0]["env"][0]["value"] = revision
                academy.check_release(obj, options[key], revision)
        if stage == "baseline":
            reject_tartan_substitutions(run, expected)
        kustomize(run, artifact, digest, expected, policy=lint, promotion=(prior, parameters), rules=TARTAN_RULES)
        print(json.dumps({"tartanPinned": stage, "irDigest": digest, "policy": "passed"}), flush=True)
        prior = artifact


def review_configuration(run, root, source, parameters):
    """Compile the new configuration with the previously reviewed app values."""
    previous = root / "tartan-app-release"
    review = root / "tartan-config-review"
    values = source.with_name("release.values.json")
    values.write_bytes((root / "tartan-app-job/release.values.json").read_bytes())
    run("lock", "--source", source, "--refresh", "--values-only")
    run("compile", "--source", source, "--output", review)
    reject_promotion(run, previous, review, parameters, root / "tartan-unreviewed-config",
                     "promotion changed the plan without changing locked values")
    compare_tartan(run, previous, review, rotate=True, promote=False)
    return review


def academy_jobs(run, root, bundles, discovery):
    """Keep the two publication jobs and all three pruning boundaries."""
    head = sources.PROJECTS["academy"][1]
    roots = {name: root / name / sources.TARTAN_ROOT for name, _ in sources.TARTAN_RELEASES[:-1]}
    roots["tartan"] = root / "academy" / sources.TARTAN_ROOT
    app_parameters = Path(__file__).with_name("academy.parameters.json")
    stages = {}
    jobs = [("cloud-platform", academy.platform(bundles["rawkode.cloud"]), 23, head),
            ("cloud-config", bundles["config"], 7, head)]
    jobs.extend((name, bundles.get(name), academy.TARTAN_OBJECTS, sha) for name, sha in sources.TARTAN_RELEASES)
    for name, stream, count, sha in jobs:
        tartan = name in roots
        approved = None
        if stream is None:
            stream = sources.render_root(shutil.which("kubectl"), roots[name], root)
        project = root / f"{name}-job"
        source = project / "program.tsx"
        options = ["--parameters", app_parameters] if tartan else []
        imported = json.loads(run("import", "--id", "tartan" if tartan else name, "--directory", project,
                                  "--api-resources", discovery, *options, data=stream))
        if imported["normalizations"]:
            raise ValueError(f"unexpected {name} changes")
        if tartan:
            # Independently reproduce the existing image replacement before
            # Kustomize (including forge.cue's generated ConfigMap name).
            copy = root / f"{name}-workflow"
            shutil.copytree(roots[name], copy)
            deployment = copy / "deployment.yaml"
            image = academy.IMAGE + ":"
            template = deployment.read_text()
            values = project / "release.values.json"
            if (template.count(image + "latest") != 3 or template.count("value: latest") != 1 or
                    json.loads(values.read_bytes()) != {"TARTAN_IMAGE": image + "latest", "TARTAN_REVISION": "latest"}):
                raise ValueError("unexpected Tartan publication inputs")
            deployment.write_text(template.replace(image + "latest", image + sha)
                                  .replace("value: latest", "value: " + sha))
            stream = sources.render_root(shutil.which("kubectl"), copy, root)
            if name == "tartan-app":
                approved = root / "tartan-base-release"
            elif name == "tartan":
                approved = review_configuration(run, root, source, app_parameters)
            values.write_text(json.dumps({"TARTAN_IMAGE": image + sha, "TARTAN_REVISION": sha}) + "\n")
            run("lock", "--source", source, "--refresh", "--values-only")
        expected = sources.documents(stream)
        if len(expected) != count:
            raise ValueError(f"unexpected {name} inventory")
        artifact = root / f"{name}-release"
        digest = json.loads(run("compile", "--source", source, "--output", artifact))["irDigest"]
        if tartan:
            [app] = [r for r in json.loads((artifact / "ir.json").read_bytes())["resources"]
                     if r["kind"] == "Deployment" and r["desired"]["metadata"]["name"] == "tartan"]
            academy.check_release(app["desired"], image + sha, sha)
            if name == "tartan":
                reject_promotion(run, root / "tartan-app-release", artifact, app_parameters,
                                 root / "tartan-unreviewed-combined",
                                 "promotion must preserve the reviewed program, resources and permissions")
                compare_tartan(run, root / "tartan-app-release", artifact, rotate=True)
            if approved:
                compare_tartan(run, approved, artifact)
            # A Git commit tag still allows a registry writer to replace
            # an image. Demonstrating parity must not relax this policy.
            try:
                run("lint", "--artifact", artifact, "--profile", "gitops")
            except subprocess.CalledProcessError as error:
                lint = json.loads(error.stdout)
                paths = {f["path"] for f in lint["findings"]
                         if f["policy"] == "supply-chain/images" and f["resource"] == app["id"]}
                if (error.returncode != 1 or lint["status"] != "denied" or lint["irDigest"] != digest or
                        paths != {"spec.template.spec.containers[0].image", "spec.template.spec.initContainers[0].image",
                                  "spec.template.spec.initContainers[1].image"}):
                    raise
            else:
                raise ValueError("a commit tag passed the digest policy")
            blocked = root / f"{name}-blocked"
            try:
                run("render", "--artifact", artifact, "--directory", blocked,
                    "--expect-ir-digest", digest, "--profile", "gitops")
            except subprocess.CalledProcessError as error:
                if error.returncode != 1 or error.stdout or blocked.exists():
                    raise
            else:
                raise ValueError("render published a Tartan release despite its unpinned images")
        elif digest != imported["irDigest"]:
            raise ValueError("the cloud platform import was not reproducible")
        promotion = (approved, app_parameters) if approved else None
        stage = kustomize(run, artifact, digest, expected, promotion=promotion)
        stages[name] = stage
        print(json.dumps({"academyRelease": name, "commit": sha, "irDigest": digest, "fluxRoot": stage.name,
                          "objects": count}), flush=True)
    cloud_publication(root, bundles, stages)
    pinned_tartan(run, root, bundles["tartan"], discovery)


def waddle_job(run, root, rendered, updated):
    """Check the single ConfigMap the server release job publishes to Flux.

    Use the exact environment names of publishWaddleNextServerImage. Keep
    the operator's Kustomization and target resources out of this artifact.
    """
    example = Path(__file__).resolve().parents[2] / "examples/waddle-next"
    project = root / "waddle-next-job"
    project.mkdir()
    for name in ("program.tsx", "apsides.lock.json", "release.values.json"):
        shutil.copyfile(example / name, project / name)
    source = project / "program.tsx"
    values = project / "release.values.json"
    for revision, objects in enumerate((rendered, updated), 1):
        [config] = [obj for obj in objects if obj["kind"] == "ConfigMap"
                    and obj["metadata"]["name"] == "waddle-next-server-image"]
        data = config["data"]
        inputs = {
            "FULL_SHA": data["WADDLE_NEXT_SERVER_GIT_SHA"],
            "DIGEST": data["WADDLE_NEXT_SERVER_IMAGE_DIGEST"],
            "AI_CHATBOT_DIGEST": data["WADDLE_NEXT_EXT_AI_CHATBOT_DIGEST"],
            "GITHUB_DIGEST": data["WADDLE_NEXT_EXT_GITHUB_DIGEST"],
            "JEV_JUDGMENTS_DIGEST": data["WADDLE_NEXT_EXT_JEV_JUDGMENTS_DIGEST"],
        }
        if revision == 1:
            if json.loads(values.read_bytes()) != inputs:
                raise ValueError("example no longer matches the release fixture")
        else:
            values.write_text(json.dumps(inputs, indent=2) + "\n")
            run("lock", "--source", source, "--refresh", "--values-only")
        artifact = root / f"waddle-next-release-{revision}"
        receipt = json.loads(run("compile", "--source", source, "--output", artifact))
        digest = receipt["irDigest"]
        lint = json.loads(run("lint", "--artifact", artifact, "--profile", "gitops"))
        if lint["irDigest"] != digest or lint["status"] != "passed":
            raise ValueError("Waddle release failed the GitOps profile")
        promotion = (root / "waddle-next-release-1", example / "publication.parameters.json")
        stage = kustomize(run, artifact, digest, [config], policy=lint, promotion=promotion)
        print(json.dumps({"waddleRelease": revision, "irDigest": digest, "fluxRoot": stage.name}), flush=True)
    # A typo, placeholder or abbreviated commit must never enter the stage.
    # Always restore the valid checkout saved by --output.
    original = values.read_bytes()
    try:
        for key, invalid, expected in (
                ("FULL_SHA", "deadbeef", "expected a full nonzero Git SHA-1"),
                ("DIGEST", "sha256:" + "0" * 64, "WADDLE_NEXT_SERVER_IMAGE_DIGEST requires a nonzero SHA-256"),
                ("JEV_JUDGMENTS_DIGEST", "latest", "WADDLE_NEXT_EXT_JEV_JUDGMENTS_DIGEST requires a nonzero SHA-256")):
            values.write_text(json.dumps({**inputs, key: invalid}))
            run("lock", "--source", source, "--refresh", "--values-only")
            try:
                run("check", "--diagnostics", "--source", source)
            except subprocess.CalledProcessError as error:
                if error.returncode != 1 or expected not in error.stderr:
                    raise
            else:
                raise ValueError(f"accepted invalid release input {key}")
    finally:
        values.write_bytes(original)
        run("lock", "--source", source, "--refresh", "--values-only")
