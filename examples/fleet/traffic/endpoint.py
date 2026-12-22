"""Ephemeral local probes. Never inherit an operator's Docker context or use public DNS."""
from contextlib import ExitStack, contextmanager
from hashlib import sha256
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, HTTPServer
from itertools import cycle
import json
import os
import re
import secrets
import socket
import ssl
import subprocess
from threading import Thread
import time

PODINFO = "ghcr.io/stefanprodan/podinfo@sha256:fa2f27c1a8561097e5144bfc0853eba6054d743b68b03de4cad4675616ddefb0"
NGINX = "docker.io/nginxinc/nginx-unprivileged@sha256:9b87ad3dd9f431c733f19dfb278c7eb3dba9dca381942c79818bb42f1a566a83"
# Only the flags in the reviewed, isolated Flux staging overlay may override
# the diagnostic image's default command. Never run arbitrary manifest argv.
PODINFO_CHART_COMMAND = ("./podinfo", "--port=8080", "--prefix=/", "--cert-path=/data/cert",
                         "--port-metrics=9797", "--grpc-port=9999", "--grpc-service-name=podinfo",
                         "--level=info", "--random-delay=false", "--random-error=false")
ADDRESS = "127.0.0.1"
LABEL = "dev.apsides.traffic"
LIMIT = 8192


def require(test, message):
    if not test:
        raise ValueError(message)


def command(args, **kwargs):
    process = subprocess.run(args, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                             text=True, timeout=45, **kwargs)
    if process.returncode:
        raise RuntimeError(f"{args[0]} {args[1]} failed (exit {process.returncode})")
    return process.stdout.strip()


def docker(*args):
    env = {k: v for k, v in os.environ.items() if k in ("PATH", "HOME", "DOCKER_CONFIG")}
    return command(["docker", "--host=unix:///var/run/docker.sock", *args], env=env)


def expected(target, host):
    require((target, host) in {
        ("stg-us", "shop.us.staging.example.com"),
        ("stg-us", "previous.us.staging.example.com"),
        ("stg-eu", "shop.eu.staging.example.com"),
        ("stg-eu", "shop.next.eu.staging.example.com"),
    }, "unexpected test route")
    return {"target": target, "image": PODINFO, "url": "https://" + host}


def settings(container, identity):
    require(container["image"] == PODINFO and container["ports"][0]["containerPort"] == 8080,
            "unapproved container")
    env = container["env"]
    values = {item["name"]: item["value"] for item in env}
    require(len(values) == len(env) == 3 and values["PODINFO_PORT"] == "8080" and
            values["PUBLIC_URL"] == identity["url"] and
            json.loads(values["PODINFO_UI_MESSAGE"]) == identity, "unexpected application settings")
    return values


def backend(port):
    conn = HTTPConnection(ADDRESS, port, timeout=3)
    try:
        conn.request("GET", "/", headers={"Accept": "application/json"})
        res = conn.getresponse()
        data = res.read(LIMIT + 1)
        require(res.status == 200 and len(data) <= LIMIT, "application unavailable")
        return data
    finally:
        conn.close()


def application(body, names):
    def unique(pairs):
        obj = dict(pairs)
        require(len(obj) == len(pairs), "ambiguous application response")
        return obj

    app = json.loads(body, object_pairs_hook=unique)
    require(isinstance(app, dict) and app.get("version") == "6.17.0"
            and isinstance(app.get("message"), str) and isinstance(app.get("hostname"), str)
            and app["hostname"] in names, "application response from wrong release or replica")
    return app


def validate(body, identity, names):
    app = application(body, names)
    require(json.loads(app["message"]) == identity, "unexpected application config")
    return app["hostname"]


def config_digest(message):
    return sha256(message.encode("utf-8")).hexdigest()


class StaleConfiguration(ValueError):
    """Only expose the digests, never the unreviewed application message."""

    def __init__(self, report):
        super().__init__("application configuration mismatch")
        self.report = report


@contextmanager
def local_container(image, values, *, argv=()):
    require(image in (PODINFO, NGINX), "unapproved application")
    require(set(values) <= ({"PODINFO_PORT", "PUBLIC_URL", "PODINFO_UI_MESSAGE"} if image == PODINFO else set()),
            "unexpected application setting")
    require(argv == () or (image == PODINFO and argv == PODINFO_CHART_COMMAND), "unreviewed command")
    options = ("--tmpfs", "/tmp:rw,nosuid,nodev,noexec,size=16m,mode=1777") if image == NGINX else ()
    key = secrets.token_hex(16)
    name = "aps-traffic-" + key
    created = False
    try:
        uid = docker("create", "--pull=never", "--name", name, "--label", LABEL + "=" + key,
                     "--user", "101:101", "--read-only", "--cap-drop=ALL",
                     "--security-opt=no-new-privileges", "--publish", ADDRESS + "::8080",
                     *options, *(arg for k, v in values.items() for arg in ("-e", k + "=" + v)), image, *argv)
        created = True
        require(re.fullmatch("[a-f0-9]{64}", uid), "invalid local container ID")
        docker("start", uid)
        mapping = docker("port", uid, "8080/tcp")
        require(re.fullmatch(r"127\.0\.0\.1:[0-9]+", mapping), "unexpected bind address")
        port = int(mapping.split(":")[1])
        yield uid[:12], port
    finally:
        # Include a lost response from create. Never identify a victim just by its name.
        owned = docker("ps", "-aq", "--no-trunc", "--filter", "label=" + LABEL + "=" + key).splitlines()
        require(len(owned) <= 1 and (not created or owned == [uid]), "ambiguous container ownership")
        if owned:
            docker("rm", "-f", owned[0])


@contextmanager
def instance(values, identity, *, argv=()):
    with local_container(PODINFO, values, argv=argv) as (uid, port):
        until = time.monotonic() + 20
        while True:
            try:
                validate(backend(port), identity, [uid])
                break
            except OSError:
                if time.monotonic() >= until:
                    raise
                time.sleep(.2)
        yield uid, port


def workload(deployment, target, host):
    identity = expected(target, host)
    spec = deployment["spec"]
    require(spec["replicas"] == {"stg-us": 3, "stg-eu": 2}[target], "unexpected scale")
    container, = spec["template"]["spec"]["containers"]
    return spec["replicas"], settings(container, identity), identity


@contextmanager
def replicas(deployment, target, host, *, retained=None):
    count, values, identity = workload(deployment, target, host)
    with ExitStack() as stack:
        pool = dict(retained or {})
        require(len(pool) < count, "expected at least one new replica")
        for _ in range(count - len(pool)):
            uid, port = stack.enter_context(instance(values, identity))
            pool[uid] = port
        require(len(pool) == count, "duplicate replica")
        yield pool


def authority(folder):
    command(["openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256",
             "-noenc", "-days", "1", "-subj", "/CN=traffic-lab", "-keyout", "ca.key",
             "-out", "ca.crt", "-addext", "basicConstraints=critical,CA:TRUE"], cwd=folder)


def endpoint(folder, host, *, shared_test=False):
    def openssl(*args):
        command(["openssl", *args], cwd=folder)

    san = "DNS:" + host
    if shared_test:
        require(host == "shop.us.staging.example.com", "unexpected shared certificate")
        san += ",DNS:shop.eu.staging.example.com"
    spec = folder / (host + ".ext")
    spec.write_text("basicConstraints=critical,CA:FALSE\nextendedKeyUsage=serverAuth\n"
                    "subjectAltName=" + san + "\n")
    openssl("req", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-noenc",
            "-subj", "/CN=" + host, "-out", host + ".csr", "-keyout", host + ".key")
    openssl("x509", "-req", "-in", host + ".csr", "-CA", "ca.crt", "-CAkey", "ca.key",
            "-CAcreateserial", "-extfile", spec.name, "-days", "1", "-out", host + ".crt")
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(folder / (host + ".crt"), folder / (host + ".key"))
    return context


@contextmanager
def ingress(folder, host, pool, *, tls=None):
    """A local route owner, not an emulation of any Kubernetes ingress implementation."""
    ports = cycle(pool.values())
    if tls is None:
        tls = endpoint(folder, host)

    class Server(HTTPServer):
        def get_request(self):
            channel, address = super().get_request()
            channel.settimeout(4)
            return tls.wrap_socket(channel, server_side=True), address

    class Forward(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            if self.path != "/" or self.headers.get_all("Host") != [host]:
                self.send_error(421)
                return
            try:
                data = backend(next(ports))
            except (ValueError, OSError):
                self.send_error(503)
                return
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    with Server((ADDRESS, 0), Forward) as server:
        thread = Thread(target=server.serve_forever, args=(.05,), daemon=True)
        thread.start()
        try:
            yield server.server_port
        finally:
            server.shutdown()
            thread.join(5)
            require(not thread.is_alive(), "route still serving")


def request(folder, port, sni, host):
    tls = ssl.create_default_context(cafile=str(folder / "ca.crt"))
    with socket.create_connection((ADDRESS, port), timeout=4) as raw:
        with tls.wrap_socket(raw, server_hostname=sni) as channel:
            expiry = int(ssl.cert_time_to_seconds(channel.getpeercert()["notAfter"]))
            fingerprint = sha256(channel.getpeercert(binary_form=True)).hexdigest()
            conn = HTTPConnection(ADDRESS, port, timeout=4)
            conn.sock = channel
            try:
                conn.request("GET", "/", headers={"Host": host, "Accept": "application/json"})
                response = conn.getresponse()
                data = response.read(LIMIT + 1)
                require(len(data) <= LIMIT, "unbounded response")
                return response.status, data, expiry, fingerprint
            finally:
                conn.close()


def verify(folder, port, target, host, pool, other):
    identity = expected(target, host)
    try:
        request(folder, port, other, host)
    except ssl.SSLCertVerificationError as error:
        require(error.verify_code == 62, "expected hostname mismatch")
    else:
        raise ValueError("cross-target certificate accepted")
    require(request(folder, port, host, other)[0] == 421, "cross-target Host accepted")
    seen, fingerprints, expiries = {}, set(), []
    for _ in range(len(pool)):
        code, data, expiry, fingerprint = request(folder, port, host, host)
        require(code == 200, "route failed")
        app = application(data, pool)
        seen[app["hostname"]] = config_digest(app["message"])
        fingerprints.add(fingerprint)
        expiries.append(expiry)
    require(seen.keys() == pool.keys() and len(fingerprints) == 1, "incomplete route coverage")
    report = {"hostname": host, "certificateSha256": fingerprints.pop(), "tlsValidUntil": min(expiries),
              "version": "6.17.0", "replicasVerified": len(seen), "replicaConfigSha256": seen}
    # program.tsx emits a JSON.stringify string. Do not reserialize a replica's response before hashing it.
    if set(seen.values()) != {config_digest(json.dumps(identity, separators=(",", ":")))}:
        raise StaleConfiguration(report)
    return {**report, "reported": identity}
