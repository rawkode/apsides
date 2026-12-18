"""Evidence from the running operator or application. Secrets stay in memory."""
import base64
import json
from http.client import HTTPConnection
from urllib.parse import urlencode

from cluster import until
from fixtures import target
from lab import require, run


def b64(value):
    return base64.b64encode(value.encode()).decode()


def result(chart, revision, body):
    if chart == "prometheus":
        matches = body["data"]["result"]
        if body["status"] == "success" and len(matches) == 1:
            metric = matches[0]
            if (metric["metric"] == {"__name__": "up", "instance": "localhost:9090", "job": revision}
                    and metric["value"][1] == "1"):
                return {"selfScrape": revision, "up": True}
    else:
        dashboard = body["dashboard"]
        if body["meta"]["provisioned"] and dashboard["uid"] == "lab-probe" and dashboard["title"] == revision:
            return {"provisionedDashboard": revision}


def http_probe(c, chart, revision, password):
    path = "/api/dashboards/uid/lab-probe"
    headers = {}
    if chart == "grafana":
        headers["Authorization"] = "Basic " + b64("admin:" + password)
    else:
        path = "/api/v1/query?" + urlencode({"query": 'up{job="' + revision + '"}'})

    def query():
        client = HTTPConnection("127.0.0.1", port, timeout=10)
        try:
            client.request("GET", path, headers=headers)
            response = client.getresponse()
            if response.status == 404 and chart == "grafana":
                return None
            require(response.status == 200, "application API failed")
            return result(chart, revision, json.loads(response.read(1024 * 1024)))
        finally:
            client.close()

    with c.forward(chart, "svc/" + target(chart), 80) as port:
        return until(query, "application never reported approved configuration", 120)


def operator_result(chart, revision, resource, secret):
    md = resource.get("metadata")
    ready = resource.get("status", {}).get("conditions", [])
    if not md or not any(r["type"] == "Ready" and r["status"] == "True" for r in ready):
        return None
    if not any(ref["uid"] == md["uid"] and ref["kind"] == resource["kind"]
               for ref in secret.get("metadata", {}).get("ownerReferences", [])):
        return None
    data = secret.get("data", {})
    if chart == "external-secrets":
        if data == {"version": b64("public-" + revision)}:
            return {"ready": True, "syncedFakeKey": revision}
    elif secret.get("type") == "kubernetes.io/tls":
        cert = base64.b64decode(data["tls.crt"], validate=True)
        key = base64.b64decode(data["tls.key"], validate=True)
        expected = "DNS:" + revision + ".example.test"
        san = run(["openssl", "x509", "-noout", "-ext", "subjectAltName"], cert)
        if san.decode().strip().splitlines()[-1].strip() == expected:
            pub = run(["openssl", "x509", "-noout", "-pubkey", "-checkend", "60"], cert)
            require(pub.startswith(run(["openssl", "pkey", "-pubout"], key)), "mismatched public key")
            return {"ready": True, "subjectAltName": expected, "matchingKey": True}


def probe(c, chart, revision, password):
    if chart in ("prometheus", "grafana"):
        return http_probe(c, chart, revision, password)
    resource = "certificates.cert-manager.io" if chart == "cert-manager" else "externalsecrets.external-secrets.io"
    return until(lambda: operator_result(chart, revision, c.get(chart, resource + "/sample"),
                                         c.get(chart, "secret/sample")), "missing operator output", 180)
