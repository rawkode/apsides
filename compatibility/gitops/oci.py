"""Flux push/pull test. No external registry, kubeconfig or user credentials."""
from contextlib import contextmanager
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import shutil
import socket
import subprocess
import tarfile
import tempfile
import time
from typing import NamedTuple

from . import sources
from .publication import canonical


class Published(NamedTuple):
    digest: str
    objects: list


TOOLS = {
    # rawkode-academy/.github/workflows/rawkode-cloud.yml at the source pin
    "academy-flux-linux-amd64.tgz": (
        "https://github.com/fluxcd/flux2/releases/download/v2.10.2/flux_2.10.2_linux_amd64.tar.gz",
        "bb8d4e122bbd22224ecbbd519e0ef65d74e2468410f4293ad56926d1db769544"),
    "flux-linux-amd64.tgz": (
        "https://github.com/fluxcd/flux2/releases/download/v2.8.5/flux_2.8.5_linux_amd64.tar.gz",
        "63c178ba938a5443265b2ce02691c005acf4ef6188d4dbb9b9d87333558948c4"),
    "registry-linux-amd64.tgz": (
        "https://github.com/distribution/distribution/releases/download/v3.0.0/registry_3.0.0_linux_amd64.tar.gz",
        "61c9a2c0d5981a78482025b6b69728521fbc78506d68b223d4a2eb825de5ca3d"),
}


def tool(cache, directory, name):
    path = directory / name
    archive = name + "-linux-amd64.tgz"
    with tarfile.open(sources.verify_file(cache / archive, TOOLS[archive][1])) as package:
        entry = package.getmember("flux" if name == "academy-flux" else name)
        if not entry.isfile():
            raise ValueError(f"expected a regular file for {name}")
        path.write_bytes(package.extractfile(entry).read())
    path.chmod(0o700)
    return path


def get(address, path):
    client = http.client.HTTPConnection(address, timeout=5)
    try:
        client.request("GET", path, headers={"Accept": "application/vnd.oci.image.manifest.v1+json"})
        response = client.getresponse()
        if response.status != 200:
            raise ValueError(f"registry returned HTTP {response.status}")
        return response.read()
    finally:
        client.close()


@contextmanager
def registry(cache, directory, env):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        address = f"127.0.0.1:{sock.getsockname()[1]}"
    config = directory / "registry.json"
    config.write_text(json.dumps({
        "version": 0.1, "http": {"addr": address}, "log": {"level": "error", "accesslog": {"disabled": True}},
        "storage": {"filesystem": {"rootdirectory": str(directory / "data")}},
    }))
    log = directory / "registry.log"
    command = [tool(cache, directory, "registry"), "serve", config]
    with log.open("wb") as stream, subprocess.Popen(
            command, cwd=directory, env=env, stdout=stream, stderr=subprocess.STDOUT) as process:
        try:
            deadline = time.monotonic() + 60
            while process.poll() is None and time.monotonic() < deadline:
                try:
                    get(address, "/v2/")
                except OSError:
                    time.sleep(0.1)
                    continue
                yield address
                return
            raise RuntimeError("local OCI registry did not start\n" + log.read_text()[-2000:])
        finally:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()


def roundtrip(flux, directory, env, address, project, repo, releases, *, tag_latest=False, subtrees=()):
    """After all pushes, recover each distinct revision by manifest digest."""
    image = f"oci://{address}/{repo}"

    def run(*args):
        # Flux 2.10.2 tag has no --insecure-registry flag. It detects
        # loopback addresses directly.
        options = [] if args[0] == "tag" else ["--insecure-registry"]
        return subprocess.check_output([flux, *args, *options], cwd=directory,
                                       env=env, timeout=120, text=True)

    published = {}
    for root, sha, tag in releases:
        if sha is None:
            # Never attribute a locally modified configuration to an upstream commit.
            source = "https://example.invalid/apsides/config-fixture"
            revision = "fixture@sha256:" + hashlib.sha256((root / "resources.yaml").read_bytes()).hexdigest()
        else:
            source = "https://github.com/" + sources.PROJECTS[project][0]
            revision = "main@sha1:" + sha
        target = image + ":" + tag
        result = json.loads(run("push", "artifact", target, "--path", root.resolve(),
                                "--revision", revision, "--source", source, "--output", "json"))
        digest = result["digest"]
        if not re.fullmatch(r"sha256:[a-f0-9]{64}", digest) or digest in published:
            raise ValueError("expected distinct, digest-addressed releases")
        manifest = get(address, f"/v2/{repo}/manifests/{tag}")
        annotations = json.loads(manifest)["annotations"]
        if (digest != "sha256:" + hashlib.sha256(manifest).hexdigest() or
                annotations["org.opencontainers.image.revision"] != revision or
                annotations["org.opencontainers.image.source"] != source):
            raise ValueError("Flux tag, digest or revision mismatch")
        if tag_latest:
            run("tag", "artifact", target, "--tag", "latest")
            if get(address, f"/v2/{repo}/manifests/latest") != manifest:
                raise ValueError("Flux tagged a different manifest")
        published[digest] = root
    recovered = []
    for digest, root in published.items():
        destination = directory / digest
        destination.mkdir()
        run("pull", "artifact", image + "@" + digest, "--output", destination)
        def files(folder):
            result = {}
            for path in folder.rglob("*"):
                if path.is_symlink():
                    raise ValueError("unexpected link in Flux source")
                if not path.is_dir():
                    result[path.relative_to(folder).as_posix()] = path.read_bytes()
            return result

        contents = files(destination)
        if contents != files(root):
            raise ValueError("Flux changed the Kustomize root")
        kubectl = shutil.which("kubectl")
        if not subtrees:
            if set(contents) != {"resources.yaml", "kustomization.yaml"}:
                raise ValueError("unexpected rendered release files")
        documents = []
        # A single digest can have multiple independently pruned owners.
        # Compare each build before aggregating the inventory for reporting.
        for subtree in subtrees or (".",):
            expected = (sources.render_root(kubectl, root / subtree, directory) if subtrees
                        else contents["resources.yaml"].decode())
            actual = sources.documents(sources.render_root(kubectl, destination / subtree, directory))
            if canonical(actual) != canonical(sources.documents(expected)):
                raise ValueError(f"different desired objects after Flux recovery at {subtree}")
            documents.extend(actual)
        recovered.append(Published(digest, documents))
        print(json.dumps({"fluxRoundTrip": root.name, "digest": digest, "objects": len(documents)}), flush=True)
    return recovered


def verify(cache, root, definitions, *, controller_project=None):
    """Preserve the actual tag strategies and source identities on a local registry."""
    if os.uname().machine != "x86_64" or os.uname().sysname != "Linux":
        raise RuntimeError("the pinned Flux CLI and Distribution registry require Linux amd64")
    with tempfile.TemporaryDirectory(prefix="aps-oci-") as folder:
        directory = Path(folder)
        env = {"HOME": folder, "DOCKER_CONFIG": folder, "KUBECONFIG": os.devnull, "OTEL_TRACES_EXPORTER": "none"}
        with registry(cache, directory, env) as address:
            sha = sources.PROJECTS["academy"][1]
            academy = tool(cache, directory, "academy-flux")
            roundtrip(academy, directory, env, address, "academy",
                      "rawkode-academy/rawkode-academy/cloud-platform",
                      [(root / "cloud-platform-publication", sha, sha)], subtrees=(".", "config"))
            repo = "rawkode-academy/tartan/gitops"
            builds = [(root / "tartan-base-release-root", sources.TARTAN_BASE, sources.TARTAN_BASE),
                      (root / "tartan-release-root", sha, sha),
                      (root / "tartan-config-release-root", None, "config-fixture")]
            recovered = roundtrip(academy, directory, env, address, "academy", repo, builds, tag_latest=True)
            if controller_project is not None:
                from . import tartan
                tartan.exercise(cache, directory, address, repo, definitions["academy"], recovered)
            releases = []
            for version in (1, 2):
                stage = root / f"waddle-next-release-{version}-root"
                [config] = sources.documents((stage / "resources.yaml").read_text())
                releases.append((stage, config["data"]["WADDLE_NEXT_SERVER_GIT_SHA"], "latest"))
            repo = "waddle-social/waddle/gitops-waddle-next-server-image"
            flux = tool(cache, directory, "flux")
            recovered = roundtrip(flux, directory, env, address, "waddle", repo, releases)
            if controller_project is not None:
                from . import waddle
                # The image pipeline changes only a ConfigMap. Keep the
                # separate consumer source pinned throughout all three steps.
                bootstrap = directory / "bootstrap"
                subtree = "waddle-next"
                checkout = root / "waddle/infrastructure/waddle.cloud/gitops"
                shutil.copytree(checkout / subtree, bootstrap / subtree, symlinks=True)
                [source] = roundtrip(flux, directory, env, address, "waddle", waddle.REPO,
                                     [(bootstrap, sources.PROJECTS["waddle"][1], "latest")], subtrees=(subtree,))
                waddle.exercise(cache, directory, address, repo, controller_project, recovered, definitions["waddle"], source)
            return [obj for revision in recovered for obj in revision.objects]
