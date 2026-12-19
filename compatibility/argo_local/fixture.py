"""Private Git server, API prerequisites and namespace-scoped test identities."""
from base64 import b64encode
from contextlib import contextmanager
from http.server import ThreadingHTTPServer
import json
import secrets
from threading import Thread
import time

import yaml

from git_fixture import GitHandler
from lab import require, run, select
from argo_local.sandbox import BASE_PATH

NS = "helm-guestbook"
APP = "example.helm-guestbook"
CONTROL = "/apis/argoproj.io/v1alpha1/namespaces/argocd"
APPLICATIONS = CONTROL + "/applications"
DEPLOY = f"/apis/apps/v1/namespaces/{NS}/deployments/{NS}"
SERVICE = f"/api/v1/namespaces/{NS}/services/{NS}"
MARKER = f"/api/v1/namespaces/{NS}/configmaps/retired-marker"
USERS = ("application-controller", "sync", "guestbook-health", "drift")


@contextmanager
def repository(root):
    folder = root / "review"
    folder.mkdir()
    env = {"HOME": str(root), "TMPDIR": str(root), "PATH": BASE_PATH, "GIT_CONFIG_NOSYSTEM": "1",
           "GIT_AUTHOR_DATE": "2026-01-01T00:00:00Z", "GIT_COMMITTER_DATE": "2026-01-01T00:00:00Z"}

    def git(*args):
        return run(["git", "-C", folder, *args], env=env).decode().strip()

    git("init", "-b", "main")

    class Handler(GitHandler):
        repo = str(folder / ".git")
        environment = env

    def commit(files, *, parent=None, guard=None):
        if parent is not None:
            require(git("rev-parse", "HEAD") == parent, "wrong review base")
        for path in folder.glob("helm-guestbook/**/*"):
            if path.is_file() and path.relative_to(folder).as_posix() not in files:
                path.unlink()
        for name, data in files.items():
            path = folder / name
            require(path.resolve().is_relative_to(folder / "helm-guestbook"), "unexpected chart file")
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
        git("add", "--all")
        if guard:
            guard()
        git("-c", "user.email=fixture@example.invalid", "-c", "user.name=Fixture", "commit", "-m", "review")
        sha = git("rev-parse", "HEAD")
        if parent is not None:
            require(git("rev-parse", sha + "^") == parent, "wrong review parent")
        return sha

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        worker = Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}/review.git", commit
        finally:
            server.shutdown()
            worker.join()


def grant(api, ns, actor, rules):
    group = "rbac.authorization.k8s.io"
    path = f"/apis/{group}/v1/namespaces/{ns}"
    base = {"apiVersion": group + "/v1", "metadata": {"name": actor}}
    api.request(path + "/roles", "POST", {**base, "kind": "Role", "rules": rules})
    api.request(path + "/rolebindings", "POST", {**base, "kind": "RoleBinding",
        "roleRef": {"kind": "Role", "name": actor, "apiGroup": group},
        "subjects": [{"kind": "User", "name": actor, "apiGroup": group}]})


def install(api, manifest, url):
    docs = list(yaml.load_all(manifest.read_bytes(), Loader=yaml.CSafeLoader))
    crds = "/apis/apiextensions.k8s.io/v1/customresourcedefinitions"
    for kind in ("applications", "appprojects", "applicationsets"):
        name = kind + ".argoproj.io"
        api.request(crds, "POST", select(docs, "CustomResourceDefinition", name))
        for _ in range(100):
            obj = api.request(crds + "/" + name)
            if any(c["type"] == "Established" and c["status"] == "True"
                   for c in obj["status"].get("conditions") or []):
                break
            time.sleep(.1)
        else:
            raise RuntimeError("CRD not established")
    for ns in ("argocd", NS):
        api.request("/api/v1/namespaces", "POST", {"apiVersion": "v1", "kind": "Namespace",
                                                    "metadata": {"name": ns}})
    grant(api, "argocd", USERS[0], select(docs, "Role", "argocd-application-controller")["rules"])
    verbs = "get list watch create patch update delete".split()
    grant(api, NS, "sync", [{"apiGroups": [""], "resources": ["services", "configmaps"], "verbs": verbs},
                            {"apiGroups": ["apps"], "resources": ["deployments"], "verbs": verbs}])
    grant(api, NS, "drift", [{"apiGroups": ["apps"], "resources": ["deployments"],
                              "verbs": ["patch"], "resourceNames": [NS]}])
    grant(api, NS, "guestbook-health", [{"apiGroups": ["apps"], "resources": ["deployments/status"],
                                "verbs": ["update"], "resourceNames": [NS]}])
    for path, user in ((DEPLOY, USERS[0]), (DEPLOY, "guestbook-health"), (SERVICE, "drift"), (APPLICATIONS + "/" + APP, "sync")):
        api.request(path, "PATCH", {}, user=user, content_type="application/merge-patch+json", expect=(403,))
    api.request("/api/v1/namespaces/argocd/secrets", user="sync", expect=(403,))
    control = "/api/v1/namespaces/argocd"
    def metadata(name):
        return {"name": name, "labels": {"app.kubernetes.io/part-of": "argocd"}}

    allowed = [{"group": group, "kind": kind} for group, kind in
               [("apps", "Deployment"), ("", "Service"), ("", "ConfigMap")]]
    inclusions = [{"apiGroups": [r["group"]], "kinds": [r["kind"]], "clusters": [api.endpoint]}
                  for r in allowed]
    api.request(control + "/configmaps", "POST", {"apiVersion": "v1", "kind": "ConfigMap",
        "metadata": metadata("argocd-cm"), "data": {"cluster.inClusterEnabled": "false",
        "resource.inclusions": json.dumps(inclusions), "resource.trackingMethod": "annotation"}})
    api.request(control + "/secrets", "POST", {"apiVersion": "v1", "kind": "Secret",
        "metadata": metadata("argocd-secret"), "stringData": {"server.secretkey": secrets.token_hex(32)}})
    config = {"bearerToken": api.identities["sync"],
              "tlsClientConfig": {"caData": b64encode(api.ca.read_bytes()).decode()}}
    api.request(control + "/secrets", "POST", {"apiVersion": "v1", "kind": "Secret",
        "metadata": {"name": "target", "labels": {"argocd.argoproj.io/secret-type": "cluster"}},
        "stringData": {"name": "private", "server": api.endpoint, "namespaces": NS, "config": json.dumps(config)}})
    api.request(CONTROL + "/appprojects", "POST", {"apiVersion": "argoproj.io/v1alpha1", "kind": "AppProject",
        "metadata": {"name": "default"}, "spec": {"sourceRepos": [url], "namespaceResourceWhitelist": allowed,
        "destinations": [{"server": api.endpoint, "namespace": NS}]}})
    return api.kubeconfig(USERS[0])
