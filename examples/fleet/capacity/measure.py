"""Per-process and Kubernetes metrics for one disposable local sample."""
from concurrent.futures import ThreadPoolExecutor
import math
import re
import resource
import time
from observer import require


def cpu(who):
    usage = resource.getrusage(who)
    return usage.ru_stime + usage.ru_utime


def elapsed(start):
    return (time.monotonic() - start) * 1000


def p95(values):
    return sorted(values)[math.ceil(len(values) * .95) - 1]


def metrics(server):
    # Count requests issued by Rust clients too. Scraping /metrics is non-resource traffic.
    values = {"watches": 0, "requests": 0, "writes": 0, "lists": 0, "streams": 0, "errors": 0}
    for line in server.request("/metrics").splitlines():
        if line.startswith("process_cpu_seconds_total "):
            values["cpu"] = float(line.split()[1])
        if line.startswith("process_resident_memory_bytes "):
            values["rss"] = float(line.split()[1]) / 1024**2
        if not line.startswith(("apiserver_request_total{", "apiserver_longrunning_requests{")):
            continue
        fields = dict(re.findall(r'(\w+)="([^"]*)"', line))
        if fields.get("resource") not in ("namespaces", "configmaps") or fields.get("group"):
            continue
        count = int(float(line.rsplit(" ", 1)[1]))
        verb = fields["verb"]
        if line.startswith("apiserver_longrunning_requests{"):
            if verb == "WATCH" and fields["resource"] == "configmaps":
                values["watches"] += count
            continue
        values["requests"] += count
        if int(fields["code"]) >= 400:
            values["errors"] += count
        if verb in ("UPDATE", "PUT", "PATCH", "DELETE", "CREATE", "POST"):
            values["writes"] += count
        if fields["resource"] == "configmaps":
            if verb == "LIST":
                values["lists"] += count
            if verb == "WATCH":
                values["streams"] += count
    require(values["requests"] and "cpu" in values and "rss" in values, "API metrics missing")
    return values


def await_watches(server, expected):
    end = time.monotonic() + 4
    while True:
        sample = metrics(server)
        if sample["watches"] == expected:
            return sample
        require(time.monotonic() < end, f"expected {expected} watches, got {sample}")
        time.sleep(.1)


def batch(items, workers, function):
    with ThreadPoolExecutor(max_workers=workers) as pool:
        return dict(zip(items, pool.map(function, items), strict=True))


def qualify(budget, row):
    n = row["domains"]
    cohorts = budget["cohorts"]
    failures = [key for key, maximum in budget["limits"].items()
                if type(row.get(key)) not in (int, float) or not 0 <= row[key] <= maximum]
    labels = {(i, "relist" if i == cohorts - 1 else "watch") for i in range(1, cohorts + 1)}
    labels.add((cohorts, "replay"))
    domains = {item["domain"] for item in row["trace"]}
    expected = {(domain, sample, kind) for domain in domains for sample, kind in labels}
    observed = {(item["domain"], item["sample"], item["decision"]) for item in row["trace"]
                if item["effect"] == "verified"}
    required = {
        "domains": n in budget["domains"],
        "kubernetes": row["kubernetes"] == budget["kubernetes"],
        "builds": row["builds"] == n,
        "trace": len(domains) == n and len(expected) == len(row["trace"]) and expected == observed,
        "lists": row["lists"] == cohorts * n,
        "streams": row["streams"] == cohorts * n,
        "peakWatches": row["peakWatches"] == n,
        "verified": row["verified"] == (cohorts - 1) * n,
        "lagRefusals": row["lagRefusals"] == cohorts,
        "outageAttempts": row["outageAttempts"] == budget["outageAttempts"],
        "peerGate": row["peerGate"] == "held",
        "recovered": row["recovered"] == n,
        "apiObserved": row["maxApiRequestsPerDomain"] >= 2 * cohorts,
    }
    return failures + [k for k in required if not required[k]]
