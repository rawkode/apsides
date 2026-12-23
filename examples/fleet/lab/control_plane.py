"""Disposable loopback-only Kubernetes API and etcd. Never uses the current kubeconfig."""
import contextlib
import json
import os
from pathlib import Path
import secrets
import socket
import ssl
import subprocess
import tempfile
import time
from urllib.error import HTTPError, URLError
from urllib.request import HTTPSHandler, ProxyHandler, Request, build_opener


def ports(count):
    with contextlib.ExitStack() as stack:
        sockets = [stack.enter_context(socket.socket()) for _ in range(count)]
        for sock in sockets:
            sock.bind(("127.0.0.1", 0))
        return [sock.getsockname()[1] for sock in sockets]


def openssl(folder, *args):
    subprocess.run(["openssl", *args], cwd=folder, check=True, capture_output=True)


def tls(folder):
    openssl(folder, "req", "-x509", "-new", "-newkey", "rsa:2048", "-nodes", "-days", "1",
            "-subj", "/CN=ephemeral-lab", "-keyout", "ca.key", "-out", "ca.crt",
            "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign")
    openssl(folder, "req", "-newkey", "rsa:2048", "-nodes", "-keyout", "server.key",
            "-out", "server.csr", "-subj", "/CN=localhost")
    (folder / "server.ext").write_text("basicConstraints=critical,CA:FALSE\n"
        "subjectAltName=IP:127.0.0.1,DNS:localhost\nextendedKeyUsage=serverAuth\n")
    openssl(folder, "x509", "-req", "-in", "server.csr", "-CA", "ca.crt", "-CAkey", "ca.key",
            "-CAcreateserial", "-days", "1", "-extfile", "server.ext", "-out", "server.crt")
    openssl(folder, "genpkey", "-algorithm", "RSA", "-out", "sa.key")
    openssl(folder, "pkey", "-in", "sa.key", "-pubout", "-out", "sa.pub")


def stop(proc):
    if proc.poll() is None:
        proc.terminate()
    try:
        proc.wait(timeout=8)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=5)


class Api:
    """Authenticated paths only, no proxies and a private test CA per server."""

    def __init__(self, folder, endpoint, identities, *, request_timeout=5):
        self.folder = folder
        self.endpoint = endpoint
        self.ca = folder / "ca.crt"
        self.identities = identities
        self.request_timeout = request_timeout
        self.client = build_opener(ProxyHandler({}), HTTPSHandler(
            context=ssl.create_default_context(cafile=str(self.ca))))

    def request(self, path, method="GET", data=None, user="lab-admin", expect=(200, 201, 202),
                content_type="application/json"):
        if not path.startswith("/") or path.startswith("//"):
            raise ValueError("expected an absolute Kubernetes API path")
        headers = {"Authorization": "Bearer " + self.identities[user], "Content-Type": content_type}
        request = Request(self.endpoint + path, method=method, headers=headers,
                          data=None if data is None else json.dumps(data).encode())
        try:
            response = self.client.open(request, timeout=self.request_timeout)
        except HTTPError as exc:
            response = exc
        with response:
            body = response.read()
            if response.code not in expect:
                message = json.loads(body).get("message") if body.startswith(b"{") else ""
                raise AssertionError(f"{method} {path} got {response.code}, expected {expect}. {message}")
            return json.loads(body) if body.startswith(b"{") else body.decode()

    def kubeconfig(self, user="lab-admin"):
        # For local components of this disposable control plane only.
        config = self.folder / ("kube-" + str(list(self.identities).index(user)) + ".json")
        config.write_text(json.dumps({
            "kind": "Config", "apiVersion": "v1", "current-context": "lab",
            "clusters": [{"name": "lab", "cluster": {"server": self.endpoint,
                         "certificate-authority": str(self.ca)}}],
            "contexts": [{"name": "lab", "context": {"cluster": "lab", "user": "lab"}}],
            "users": [{"name": "lab", "user": {"token": self.identities[user]}}]}))
        config.chmod(0o600)
        return config

    def apply(self, filename):
        subprocess.run(["kubectl", "--kubeconfig", self.kubeconfig(), "apply", "-f", filename],
                       check=True, stdout=subprocess.DEVNULL, timeout=45)


def webhook_client(folder, port):
    """An exclusive client CA and a single API-server client certificate."""
    openssl(folder, "req", "-x509", "-new", "-newkey", "rsa:2048", "-nodes", "-days", "1",
            "-subj", "/CN=admission-only", "-keyout", "client-ca.key", "-out", "client-ca.crt",
            "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign")
    openssl(folder, "req", "-newkey", "rsa:2048", "-nodes", "-keyout", "client.key",
            "-out", "client.csr", "-subj", "/CN=lab-api-server")
    (folder / "client.ext").write_text("basicConstraints=critical,CA:FALSE\nextendedKeyUsage=clientAuth\n")
    openssl(folder, "x509", "-req", "-in", "client.csr", "-CA", "client-ca.crt", "-CAkey", "client-ca.key",
            "-CAcreateserial", "-days", "1", "-extfile", "client.ext", "-out", "client.crt")
    key = folder / "webhook-client.json"
    key.write_text(json.dumps({"apiVersion": "v1", "kind": "Config", "users": [
        {"name": f"127.0.0.1:{port}", "user": {
            "client-certificate": str(folder / "client.crt"), "client-key": str(folder / "client.key")}}
    ]}))
    config = folder / "admission.json"
    config.write_text(json.dumps({"apiVersion": "apiserver.config.k8s.io/v1",
        "kind": "AdmissionConfiguration", "plugins": [{"name": "ValidatingAdmissionWebhook",
        "configuration": {"apiVersion": "apiserver.config.k8s.io/v1",
                          "kind": "WebhookAdmissionConfiguration", "kubeConfigFile": str(key)}}]}))
    return ["--admission-control-config-file=" + str(config)]


def deployment_audit(folder):
    """Metadata only. Record attempts, including unchanged applies and refusals."""
    policy = folder / "deployments-audit.json"
    policy.write_text(json.dumps({
        "apiVersion": "audit.k8s.io/v1", "kind": "Policy",
        "omitStages": ["RequestReceived", "ResponseStarted"],
        "rules": [{"level": "Metadata", "verbs": ["create", "patch", "update", "delete"],
                   "resources": [{"group": "apps", "resources": ["deployments"]}]}]}))
    return ["--audit-policy-file=" + str(policy), "--audit-log-mode=blocking",
            "--audit-log-path=" + str(folder / "deployments.log")]


@contextlib.contextmanager
def control_plane(users=(), *, webhook_port=None, audit_deployments=False, network_bootstrap=False,
                  request_timeout=5):
    """Local fixture only. No kubelets, scheduler or workload dataplane.

    The Cilium manifest rehearsal needs the same PodSpec validation a cluster
    installing its CNI uses. Keep the stricter default for all other labs.
    """
    with contextlib.ExitStack() as stack:
        folder = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="apsides-api-")))
        tls(folder)
        identities = {user: secrets.token_urlsafe(32) for user in ["lab-admin", *users]}
        records = []
        for number, (user, token) in enumerate(identities.items()):
            group = "system:masters" if user == "lab-admin" else "system:authenticated"
            records.append(f"{token},{user},lab-{number},{group}\n")
        (folder / "tokens.csv").write_text("".join(records))
        secure, client, peer = ports(3)
        url = f"http://127.0.0.1:{client}"
        peer_url = f"http://127.0.0.1:{peer}"
        api = Api(folder, f"https://127.0.0.1:{secure}", identities, request_timeout=request_timeout)
        log = stack.enter_context((folder / "startup.log").open("w"))
        procs = []

        def launch(*args):
            proc = subprocess.Popen(args, cwd=folder, stdout=log, stderr=subprocess.STDOUT,
                                    env={**os.environ, "GOMAXPROCS": "2"})
            stack.callback(stop, proc)
            procs.append(proc)

        launch("etcd", "--data-dir=state", "--listen-client-urls=" + url,
               "--advertise-client-urls=" + url, "--listen-peer-urls=" + peer_url,
               "--initial-advertise-peer-urls=" + peer_url, "--initial-cluster=default=" + peer_url,
               "--log-level=error")
        launch("kube-apiserver", "--bind-address=127.0.0.1", "--advertise-address=127.0.0.1",
               f"--secure-port={secure}", "--etcd-servers=" + url, "--authorization-mode=RBAC",
               "--service-account-issuer=https://kubernetes.default.svc",
               "--service-account-key-file=sa.pub", "--service-account-signing-key-file=sa.key",
               "--service-cluster-ip-range=10.96.0.0/12", "--token-auth-file=tokens.csv",
               "--tls-cert-file=server.crt", "--tls-private-key-file=server.key",
               "--profiling=false", "--anonymous-auth=false", "--v=0",
               *(["--allow-privileged=true"] if network_bootstrap else []),
               *(deployment_audit(folder) if audit_deployments else []),
               *(webhook_client(folder, webhook_port) if webhook_port else []))
        # A cold etcd and apiserver can take over a minute on a shared
        # builder. Still require readyz and fail immediately if either exits.
        deadline = time.monotonic() + 180
        while time.monotonic() < deadline and all(p.poll() is None for p in procs):
            try:
                if api.request("/readyz") == "ok":
                    break
            except (URLError, OSError, AssertionError):
                pass
            time.sleep(.15)
        else:
            log.flush()
            raise RuntimeError("private API did not become ready\n" + (folder / "startup.log").read_text()[-1600:])
        yield api


if __name__ == "__main__":
    with control_plane() as server:
        print(server.request("/version")["gitVersion"])
