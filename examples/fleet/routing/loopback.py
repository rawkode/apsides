"""A one-record authoritative DNS fixture and a loopback TLS edge. No system resolver."""
from contextlib import contextmanager, ExitStack
from hashlib import sha256
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler
import json
import secrets
import socket
from socketserver import BaseRequestHandler, TCPServer, UDPServer
import ssl
import struct
from threading import Lock, Thread
import time

from endpoint import ADDRESS, LIMIT, authority, backend, endpoint, require

HOST = "shop.staging.apsides.test"
OTHER = "other.staging.apsides.test"
TTL = 60
RECORD = {"host": HOST, "type": "A", "address": ADDRESS, "ttl": str(TTL)}
QUESTION = b"".join(bytes([len(label)]) + label.encode() for label in HOST.split(".")) + b"\0\0\1\0\1"
RELEASES = {"shop-blue": "shop-v1", "shop-green": "shop-v2"}


def answer(query, record):
    # Fixed uncompressed IN A question, no recursion or additional records.
    if len(query) != 12 + len(QUESTION) or query[2:] != struct.pack("!5H", 0, 1, 0, 0, 0) + QUESTION:
        return None
    return (query[:2] + struct.pack("!5H", 0x8400, 1, 1, 0, 0) + QUESTION
            + struct.pack("!HHHIH", 0xC00C, 1, 1, int(record["ttl"]), 4)
            + socket.inet_aton(record["address"]))


def address(reply, transaction):
    require(len(reply) == 12 + len(QUESTION) + 16, "missing or extra DNS records")
    # QR | AA, no TC or error, exactly one question and one answer.
    require(struct.unpack("!6H", reply[:12]) == (transaction, 0x8400, 1, 1, 0, 0)
            and reply[12:-16] == QUESTION, "wrong DNS authority or question")
    name, kind, cls, ttl, size = struct.unpack("!HHHIH", reply[-16:-4])
    ip = socket.inet_ntoa(reply[-4:])
    require((name, kind, cls, ttl, size, ip) == (0xC00C, 1, 1, TTL, 4, ADDRESS),
            "unexpected DNS target or TTL")
    return ip


def lookup(port):
    transaction = secrets.randbits(16)
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as channel:
        channel.settimeout(3)
        channel.connect((ADDRESS, port))
        channel.send(struct.pack("!6H", transaction, 0, 1, 0, 0, 0) + QUESTION)
        return address(channel.recv(513), transaction)


@contextmanager
def serve(server):
    with server:
        thread = Thread(target=server.serve_forever, args=(.05,), daemon=True)
        thread.start()
        try:
            yield server.server_address[1]
        finally:
            server.shutdown()
            thread.join(4)
            require(not thread.is_alive(), "loopback listener did not stop")


def dns(record):
    require(record == RECORD, "unapproved zone")
    zone = dict(record)  # no reference to an Ingress, HTTPRoute or controller status

    class Authority(BaseRequestHandler):
        def handle(self):
            query, listener = self.request
            reply = answer(query, zone)
            if reply:
                listener.sendto(reply, self.client_address)

    return serve(UDPServer((ADDRESS, 0), Authority))


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def body(self, value):
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(value)))
        self.end_headers()
        self.wfile.write(value)


def application(name, revision, hits):
    class Shop(Handler):
        def do_GET(self):
            hits.append(name)
            self.body(json.dumps({"service": name, "revision": revision}).encode())

    return serve(TCPServer((ADDRESS, 0), Shop))


def leaf_sha256(folder):
    pem = (folder / (HOST + ".crt")).read_text()
    return sha256(ssl.PEM_cert_to_DER_cert(pem)).hexdigest()


class Edge:
    """Only a verified backend name can select a pre-bound local socket."""

    def __init__(self, folder):
        self.folder = folder
        authority(folder)
        self.tls = endpoint(folder, HOST)
        # Each probe uses a new handshake. A client rejecting the pin closes
        # immediately, without waiting for any TLS 1.3 session tickets.
        self.tls.num_tickets = 0
        self.fingerprint = leaf_sha256(folder)
        self.active = None
        self.hits = []
        self.lock = Lock()

    def select(self, name):
        require(name in RELEASES, "unapproved backend")
        with self.lock:
            self.active = name

    @contextmanager
    def listen(self, record):
        edge = self

        class Server(TCPServer):
            def get_request(self):
                raw, addr = super().get_request()
                raw.settimeout(4)
                return edge.tls.wrap_socket(raw, server_side=True), addr

        class Forward(Handler):
            def do_GET(self):
                if self.path != "/" or self.headers.get_all("Host") != [HOST]:
                    self.send_error(421)
                    return
                with edge.lock:
                    name = edge.active
                if name is None:
                    self.send_error(503)
                    return
                self.body(backend(ports[name]))

        with ExitStack() as stack:
            ports = {name: stack.enter_context(application(name, rev, self.hits))
                     for name, rev in RELEASES.items()}
            self.dns_port = stack.enter_context(dns(record))
            self.tls_port = stack.enter_context(serve(Server((ADDRESS, 0), Forward)))
            yield self

    def request(self, sni=HOST, host=HOST):
        ip = lookup(self.dns_port)
        tls = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        tls.hostname_checks_common_name = False
        tls.load_verify_locations(cafile=str(self.folder / "ca.crt"))
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as raw:
            raw.settimeout(4)
            raw.connect((ip, self.tls_port))
            with tls.wrap_socket(raw, server_hostname=sni) as channel:
                cert = channel.getpeercert()
                require(cert["subjectAltName"] == (("DNS", HOST),)
                        and ssl.cert_time_to_seconds(cert["notAfter"]) > time.time() + TTL
                        and sha256(channel.getpeercert(binary_form=True)).hexdigest() == self.fingerprint,
                        "wrong certificate identity")
                http = HTTPConnection(ip, self.tls_port, timeout=4)
                http.sock = channel
                try:
                    http.request("GET", "/", headers={"Host": host})
                    response = http.getresponse()
                    data = response.read(LIMIT + 1)
                    require(len(data) <= LIMIT, "unbounded reply")
                    return response.status, data
                finally:
                    http.close()

    def probe(self, expected):
        before = len(self.hits)
        code, raw = self.request()
        require(code == 200 and json.loads(raw) == {"service": expected, "revision": RELEASES[expected]}
                and self.hits[before:] == [expected], "unexpected routed application")
        return {"backend": expected, "revision": RELEASES[expected]}

    def negative_controls(self):
        require(self.request()[0] == 503, "unapproved route served")
        try:
            self.request(sni=OTHER)
        except ssl.SSLCertVerificationError as error:
            require(error.verify_code == 62, "wrong TLS error")
        else:
            raise AssertionError("wrong SNI accepted")
        require(self.request(host=OTHER)[0] == 421 and not self.hits, "wrong host reached application")
