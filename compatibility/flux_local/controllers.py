"""Real Flux reconcilers restricted to an isolated API, private Git and loopback storage."""
from contextlib import contextmanager, ExitStack
from http.server import ThreadingHTTPServer
from threading import Thread
import subprocess

from control_plane import ports, stop
from git_fixture import GitHandler
from lab import documents, require
from .binaries import PINS, verified
from .review import APP

SOURCE = "source.toolkit.fluxcd.io"
HELM = "helm.toolkit.fluxcd.io"
KUSTOMIZE = "kustomize.toolkit.fluxcd.io"
RESOURCE = "/apis/apiextensions.k8s.io/v1/customresourcedefinitions"
RBAC = "rbac.authorization.k8s.io"
KINDS = {SOURCE: ["gitrepositories", "helmcharts", "helmrepositories", "ocirepositories", "buckets"],
         HELM: ["helmreleases"], KUSTOMIZE: ["kustomizations"]}
READ = ["list", "watch", "get"]
WRITE = READ + ["create", "patch", "update", "delete"]


def rule(group, resources, verbs=WRITE):
    return {"apiGroups": [group], "resources": resources, "verbs": verbs}


def grant(api, user, rules):
    base = f"/apis/{RBAC}/v1/namespaces/{APP}"
    metadata = {"name": user}
    api.request(base + "/roles", "POST", {
        "kind": "Role", "apiVersion": RBAC + "/v1", "metadata": metadata, "rules": rules})
    api.request(base + "/rolebindings", "POST", {
        "kind": "RoleBinding", "apiVersion": RBAC + "/v1", "metadata": metadata,
        "subjects": [{"apiGroup": RBAC, "kind": "User", "name": user}],
        "roleRef": {"apiGroup": RBAC, "kind": "Role", "name": user}})


def access(api):
    # No standing cluster-wide permissions. Flux metadata watches on ConfigMaps
    # and Secrets run only in the isolated synthetic release namespace.
    groups = {"source-controller": (SOURCE, ("gitrepositories", "helmcharts")),
              "helm-controller": (HELM, ("helmreleases",)),
              "kustomize-controller": (KUSTOMIZE, ("kustomizations",))}
    for command, (group, managed) in groups.items():
        user = "lab-" + command
        grants = [rule(g, kinds, READ) for g, kinds in KINDS.items()]
        grants.extend([rule("", ["events"], ["create", "patch"]),
                       rule("events.k8s.io", ["events"], ["create", "patch"]),
                       rule("", ["configmaps", "secrets"], READ),
                       rule(group, [kind + suffix for kind in managed
                                    for suffix in ("", "/status", "/finalizers")], ["patch", "update"])])
        if group == KUSTOMIZE:
            grants.extend([rule(HELM, ["helmreleases"]), rule("", ["configmaps"])])
        if group == HELM:
            grants.extend([rule(SOURCE, ["helmcharts"]),
                           rule("", ["secrets", "services"]),
                           rule("apps", ["deployments"]), rule("gateway.networking.k8s.io", ["httproutes"])])
        grant(api, user, grants)
        for path in ("/api/v1/namespaces/kube-system/secrets", "/api/v1/secrets"):
            api.request(path, user=user, expect=(403,))
        api.request(f"/api/v1/namespaces/{APP}/serviceaccounts?dryRun=All", "POST",
                    {"kind": "ServiceAccount", "apiVersion": "v1", "metadata": {"name": "forbidden"}},
                    user=user, expect=(403,))


def prepare(api, tools):
    api.request("/api/v1/namespaces", "POST", {"kind": "Namespace", "apiVersion": "v1",
                                              "metadata": {"name": APP}})
    expected = {kind + "." + group for group, kinds in KINDS.items() for kind in kinds}
    actual = set()
    for obj in documents((tools.root / "flux.yaml").read_bytes()):
        if obj["kind"] == "CustomResourceDefinition" and obj["metadata"]["name"] in expected:
            api.request(RESOURCE, "POST", obj)
            actual.add(obj["metadata"]["name"])
    require(expected == actual, "missing pinned Flux resources")
    access(api)


@contextmanager
def git_server(repository):
    class ReadOnly(GitHandler):
        repo = str(repository.path)
        environment = repository.env

    with ThreadingHTTPServer(("127.0.0.1", 0), ReadOnly) as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}/review.git"
        finally:
            server.shutdown()
            thread.join(4)


@contextmanager
def controllers(api, folder, *, namespace=APP, names=tuple(PINS), directory=None):
    """No system kubeconfig, registry credentials, remote Git or HTTP proxies."""
    require(api.endpoint.startswith("https://127.0.0.1:"), "local API required")
    folder.mkdir(mode=0o700)
    storage = folder / "artifacts"
    storage.mkdir()
    listeners = iter(f"127.0.0.1:{p}" for p in ports(7))
    with ExitStack() as stack:
        children = {}
        for name in names:
            binary = verified(name, directory / name if directory else None)
            args = [binary, "--metrics-addr=" + next(listeners), "--health-addr=" + next(listeners),
                    "--enable-leader-election=false", "--log-level=error", "--concurrent=1",
                    "--watch-all-namespaces=false"]
            if name != "source-controller":
                args.extend(["--no-cross-namespace-refs=true", "--requeue-dependency=2s"])
            if name == "source-controller":
                addr = next(listeners)
                args.extend(["--storage-addr=" + addr, "--storage-adv-addr=" + addr,
                             "--storage-path=" + str(storage)])
            if name == "kustomize-controller":
                args.append("--no-remote-bases=true")
            root = folder / name
            root.mkdir(mode=0o700)
            env = {"KUBECONFIG": str(api.kubeconfig("lab-" + name)), "HOME": str(root),
                   "TMPDIR": str(root), "GOMAXPROCS": "2", "RUNTIME_NAMESPACE": namespace}
            log = stack.enter_context((root / "private.log").open("wb"))
            proc = subprocess.Popen(args, env=env, cwd=root, stdin=subprocess.DEVNULL,
                                    stdout=log, stderr=subprocess.STDOUT)
            stack.callback(stop, proc)
            children[name] = proc

        def alive():
            for name, proc in children.items():
                require(proc.poll() is None, f"{name} exited early")

        yield alive
        alive()
