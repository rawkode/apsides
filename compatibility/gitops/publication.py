"""Check exactly what a GitOps owner gets from a rendered directory."""
import hashlib
import json
from pathlib import Path
import shutil
import subprocess

from . import sources


def canonical(objects):
    # Sort complete objects, including their metadata. Arrays inside objects
    # keep their order. Distinguish booleans, strings and numeric fields.
    return sorted(json.dumps(obj, separators=(",", ":"), sort_keys=True) for obj in objects)


def kustomize(run, artifact, digest, expected):
    """Round-trip the complete owner boundary, including the Kustomize build."""
    stage = artifact.with_name(artifact.name + "-root")
    receipt = json.loads(run("render", "--artifact", artifact, "--directory", stage))
    files = {p.name: "sha256:" + hashlib.sha256(p.read_bytes()).hexdigest() for p in stage.iterdir()}
    if (set(files) != {"resources.yaml", "kustomization.yaml"} or receipt["files"] != files or
            receipt["irDigest"] != digest or receipt["resources"] != len(expected) or
            receipt["status"] != "rendered"):
        raise ValueError(f"unexpected Kustomize root or receipt for {artifact.name}")
    documents = sources.documents(sources.render_root(shutil.which("kubectl"), stage, stage.parent))
    if canonical(documents) != canonical(expected):
        raise ValueError(f"Kustomize changed desired fields in {artifact.name}")
    return stage


def academy_jobs(run, root, bundles, discovery):
    """Keep the two independent Academy publication and pruning boundaries."""
    sha = sources.PROJECTS["academy"][1]
    for name, key, count in (("cloud-platform", "rawkode.cloud", 5), ("tartan", "tartan", 7)):
        project = root / f"{name}-job"
        source = project / "program.tsx"
        stream = bundles[key]
        options = ["--parameters", Path(__file__).with_name("academy.parameters.json")] if name == "tartan" else []
        imported = json.loads(run("import", "--id", name, "--directory", project,
                                  "--api-resources", discovery, *options, data=stream))
        if imported["normalizations"]:
            raise ValueError(f"unexpected {name} changes")
        if name == "tartan":
            # Independently reproduce the existing image replacement before
            # Kustomize (including forge.cue's generated ConfigMap name).
            original = root / "academy/projects/tartan/gitops"
            copy = root / "tartan-workflow"
            shutil.copytree(original, copy)
            deployment = copy / "deployment.yaml"
            image = "ghcr.io/rawkode-academy/tartan:"
            template = deployment.read_text()
            values = project / "release.values.json"
            if template.count(image + "latest") != 2 or json.loads(values.read_bytes()) != {"TARTAN_IMAGE": image + "latest"}:
                raise ValueError("unexpected Tartan publication inputs")
            deployment.write_text(template.replace(image + "latest", image + sha))
            stream = sources.render_root(shutil.which("kubectl"), copy, root)
            values.write_text(json.dumps({"TARTAN_IMAGE": image + sha}) + "\n")
            run("lock", "--source", source, "--refresh")
        expected = sources.documents(stream)
        if len(expected) != count:
            raise ValueError(f"unexpected {name} inventory")
        artifact = root / f"{name}-release"
        digest = json.loads(run("compile", "--source", source, "--output", artifact))["irDigest"]
        if name == "tartan":
            # A Git commit tag still allows a registry writer to replace
            # an image. Demonstrating parity must not relax this policy.
            try:
                run("lint", "--artifact", artifact, "--profile", "gitops")
            except subprocess.CalledProcessError as error:
                lint = json.loads(error.stdout)
                paths = {f["path"] for f in lint["findings"] if f["policy"] == "supply-chain/images"}
                if (error.returncode != 1 or lint["status"] != "denied" or lint["irDigest"] != digest or
                        paths != {f"spec.template.spec.{group}[0].image" for group in ("containers", "initContainers")}):
                    raise
            else:
                raise ValueError("a commit tag passed the digest policy")
        elif digest != imported["irDigest"]:
            raise ValueError("the cloud platform import was not reproducible")
        stage = kustomize(run, artifact, digest, expected)
        print(json.dumps({"academyRelease": name, "irDigest": digest, "fluxRoot": stage.name,
                          "objects": count}), flush=True)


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
            run("lock", "--source", source, "--refresh")
        artifact = root / f"waddle-next-release-{revision}"
        receipt = json.loads(run("compile", "--source", source, "--output", artifact))
        digest = receipt["irDigest"]
        lint = json.loads(run("lint", "--artifact", artifact, "--profile", "gitops"))
        if lint["irDigest"] != digest or lint["status"] != "passed":
            raise ValueError("Waddle release failed the GitOps profile")
        stage = kustomize(run, artifact, digest, [config])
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
            run("lock", "--source", source, "--refresh")
            try:
                run("check", "--diagnostics", "--source", source)
            except subprocess.CalledProcessError as error:
                if error.returncode != 1 or expected not in error.stderr:
                    raise
            else:
                raise ValueError(f"accepted invalid release input {key}")
    finally:
        values.write_bytes(original)
        run("lock", "--source", source, "--refresh")
