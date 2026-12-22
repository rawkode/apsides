"""Private Git sink for the A3 drill. No remotes, hooks or external credentials."""
from dataclasses import dataclass
import io
import os
from pathlib import Path
import re
import subprocess
import tarfile
from tempfile import TemporaryDirectory

from objects import check
from lab import documents, select
from pins import FLUX, PODINFO, pinned
from demo import canonical, digest

MAIN = "refs/heads/main"
DEST = "apps/pre-production"
PATCH = DEST + "/podinfo-values.yaml"
SHARED = "apps/base/podinfo/release.yaml"
IMAGE = pinned("ghcr.io/stefanprodan/podinfo:" + PODINFO)
SUBJECT = IMAGE.split("@")[1]


@dataclass(frozen=True)
class Proposal:
    parent: str
    commit: str
    render: str
    ticket: str


class Repository:
    """Only the trusted test owner has access to the Git object database."""

    def __init__(self, path, tools):
        self.path, self.tools = path, tools
        path.mkdir(mode=0o700)
        self.env = {"PATH": os.environ["PATH"], "HOME": str(path), "GIT_CONFIG_NOSYSTEM": "1",
                    "GIT_CONFIG_GLOBAL": os.devnull, "GIT_TERMINAL_PROMPT": "0",
                    "GIT_ALLOW_PROTOCOL": "", "GIT_AUTHOR_NAME": "Fixture", "GIT_COMMITTER_NAME": "Fixture",
                    "GIT_AUTHOR_EMAIL": "lab@example.invalid", "GIT_COMMITTER_EMAIL": "lab@example.invalid"}
        self.git("init", "--bare", "--template=", "-b", "main")
        apps = tools.flux / "apps"
        original = {str(p.relative_to(tools.flux)): p.read_bytes()
                    for p in apps.rglob("*.yaml") if p.is_file() and not p.is_symlink()}
        original[DEST + "/kustomization.yaml"] = original["apps/staging/kustomization.yaml"]
        doc, = documents(original["apps/staging/podinfo-values.yaml"])
        doc["spec"]["values"]["httpRoute"]["hostnames"] = ["podinfo.preprod.example.com"]
        original[PATCH] = canonical(doc)
        self.base = self.commit(None, original, "Enroll Flux " + FLUX)
        self.git("update-ref", MAIN, self.base, "0" * len(self.base))

    def run(self, *args, data=b""):
        return subprocess.run(["git", "-c", "core.hooksPath=/dev/null", "-C", self.path, *args],
                              env=self.env, input=data, capture_output=True, timeout=15)

    def git(self, *args, data=b""):
        result = self.run(*args, data=data)
        check(result.returncode == 0, "isolated Git command failed")
        return result.stdout

    def head(self, ref=MAIN):
        return self.git("rev-parse", "--verify", ref).decode().strip()

    def commit(self, parent, files, message):
        # Prepare candidates without moving a visible ref or checking out files.
        self.git("read-tree", parent or "--empty")
        for path, blob in sorted(files.items()):
            oid = self.git("hash-object", "-w", "--stdin", data=blob).decode().strip()
            self.git("update-index", "--add", "--cacheinfo", "100644," + oid + "," + path)
        tree = self.git("write-tree").decode().strip()
        parents = ("-p", parent) if parent else ()
        return self.git("commit-tree", tree, *parents, "-m", message).decode().strip()

    def resources(self, commit):
        # Read committed bytes for both the decision and the post-merge proof.
        with TemporaryDirectory(dir=self.tools.root) as work:
            with tarfile.open(fileobj=io.BytesIO(self.git("archive", commit, "apps"))) as archive:
                archive.extractall(work, filter="data")
            return self.tools.kustomize(Path(work) / DEST)

    def render(self, commit):
        resources = self.resources(commit)
        release = select(resources, "HelmRelease", "podinfo")
        values = release["spec"]["values"]
        check(release["spec"]["chart"]["spec"]["version"] == PODINFO
              and values["httpRoute"]["hostnames"] == ["podinfo.preprod.example.com"],
              "wrong destination or chart")
        # The pinned chart generates random Helm test Pod names. Compare
        # exactly the runtime track from compatibility/qualify.py. Keep this
        # exclusion in the approval digest, and require tests disabled.
        check(release["spec"]["test"]["enable"] is False, "unreviewed test hooks")
        rendered = self.tools.render(self.tools.root / "podinfo.tgz", "podinfo", values,
                                     skip_tests=True)
        deployment = select(rendered, "Deployment", "podinfo")
        containers = deployment["spec"]["template"]["spec"]["containers"]
        check(len(containers) == 1 and containers[0]["image"] == IMAGE, "unreviewed image")
        return digest(["runtime-without-helm-tests", resources, rendered])

    def candidate(self, base, ticket):
        current = self.git("show", base + ":" + PATCH)
        check(current == self.git("show", self.base + ":" + PATCH), "overlapping change")
        overlay, = documents(current)
        overlay["spec"]["chart"]["spec"]["version"] = PODINFO
        overlay["spec"]["values"].update(image={"repository": IMAGE.split(":")[0],
                                               "tag": PODINFO + "@" + SUBJECT},
                                         redis={"enabled": False})
        commit = self.commit(base, {PATCH: canonical(overlay)}, "Promote " + digest(ticket))
        return Proposal(base, commit, self.render(commit), digest(ticket))

    def competing_change(self):
        # Another domain changes staging and a shared setting while this owner
        # is reviewing the pre-production patch on the same branch.
        shared, = documents(self.git("show", self.base + ":" + SHARED))
        shared["spec"]["values"]["replicaCount"] = 3
        other = "apps/staging/podinfo-values.yaml"
        stage, = documents(self.git("show", self.base + ":" + other))
        stage["spec"]["values"]["replicaCount"] = 2
        winner = self.commit(self.base, {SHARED: canonical(shared), other: canonical(stage)},
                             "Independent staging and shared capacity review")
        self.git("update-ref", MAIN, winner, self.base)
        return winner

    @staticmethod
    def receipt_ref(ticket):
        key = ticket["key"]
        check(re.fullmatch("sha256:[0-9a-f]{64}", key), "invalid receipt key")
        return "refs/apsides/receipts/" + key[7:]

    def publish(self, change, ticket, authorize):
        # The same transaction both compares the HEAD and installs a durable
        # uniqueness constraint. A lost reply cannot leave only one ref moved.
        check(change.ticket == digest(ticket) and self.head(change.commit + "^") == change.parent
              and self.render(change.commit) == change.render, "unverified Git proposal")
        ref = self.receipt_ref(ticket)
        batch = (f"start\nupdate {MAIN} {change.commit} {change.parent}\n"
                 f"create {ref} {change.commit}\nprepare\ncommit\n")
        authorize(change, ticket)
        result = self.run("update-ref", "--stdin", data=batch.encode())
        if result.returncode:
            # Never retry an ambiguous result as a new dispatch.
            check(self.run("show-ref", "--verify", "--quiet", ref).returncode == 1
                  and self.head() != change.parent, "unresolved Git outcome")
            return False
        return True

    def read_back(self, change, ticket):
        ref = self.receipt_ref(ticket)
        check(self.head(ref) == change.commit == self.head()
              and self.head(change.commit + "^") == change.parent
              and change.ticket == digest(ticket)
              and self.git("show", "-s", "--format=%s", change.commit).decode().strip()
              == "Promote " + digest(ticket)
              and self.git("diff", "--name-only", change.parent, change.commit).decode().splitlines() == [PATCH]
              and self.render(change.commit) == change.render, "unconfirmed Git effect")
        return change.commit
