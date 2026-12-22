"""Measure signed preview publication and recovery against disposable loopback API servers."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
from hashlib import sha256
import json
import os
from pathlib import Path
import resource
import socket
import subprocess
import sys
import threading
import time

from installation import CLUSTER, Installation, USERS, demo, watcher
from measure import await_watches, batch, cpu, elapsed, metrics, p95, qualify
from observer import require, subscriptions
from control_plane import control_plane

BUDGET = Path(__file__).with_name("budget.json")


def outage(site, started):
    # Separate local binding and dummy credential. The held port has no listener.
    policy = site.budget
    start = time.monotonic()
    denied = 0
    with socket.socket() as reserved:
        reserved.bind(("127.0.0.1", 0))
        registry = json.loads(site.platform.read_bytes())
        peer = registry["clusters"].pop(CLUSTER)
        peer.update(endpoint="https://127.0.0.1:" + str(reserved.getsockname()[1]),
                    kubeSystemUid="unavailable-system")
        registry["clusters"]["peer"] = peer
        for binding in registry["targets"].values():
            binding["clusterBinding"] = "peer"
        preview, dummy = site.dir / "unavailable.json", site.dir / "dummy"
        demo.write(preview, registry)
        dummy.write_text("unusable-lab-placeholder")
        started.set()
        for attempt in range(policy["outageAttempts"]):
            if attempt:
                time.sleep(policy["outageBackoffMs"][attempt - 1] / 1000)
            result = subprocess.run([site.aps, "fleet", "verify", "--cluster", "peer",
                                     "--platform", preview, "--target", site.keys[0],
                                     "--ca", site.server.ca, "--token-file", dummy],
                                    timeout=policy["outageTimeoutSeconds"], capture_output=True,
                                    env={**os.environ, "TOKIO_WORKER_THREADS": "2"})
            require(result.returncode and b"cannot read target namespace" in result.stderr,
                    "unexpected verifier response on unavailable peer")
            denied += 1
    return {"outageAttempts": denied, "maxOutageMs": elapsed(start),
            "peerGate": "held" if denied == policy["outageAttempts"] else "unknown"}


def verify(site, published, queued, generation, kind, started):
    require(published.keys() == queued.keys() == site.targets.keys(), "incomplete batch")

    def task(target):
        delay = elapsed(queued[target])
        observed = site.live("verify", target)
        require(observed == published[target], "verification differs from observed publication")
        return {"domain": site.targets[target][0], "sample": generation, "decision": kind,
                "batchDepth": len(queued),
                "effect": "verified", "queueMs": delay, "lagMs": elapsed(started)}

    return list(batch(site.keys, site.budget["workers"], task).values())


def exercise(site):
    server, policy = site.server, site.budget
    n = len(site.keys)
    cpu_start = cpu(resource.RUSAGE_SELF) + cpu(resource.RUSAGE_CHILDREN)
    started = time.monotonic()
    builds = site.builds()
    build_wall = elapsed(started)
    first = metrics(server)
    watch_start = time.monotonic()
    published = site.publish()
    samples, events, connects, observers = [first], [], [], []
    interrupted = recovery = healthy = None
    for generation in range(1, policy["cohorts"] + 1):
        start = time.monotonic()
        if generation > 1:
            time.sleep(policy["reconnectDelayMs"] / 1000)
        with subscriptions(server, site.targets, policy["watchTimeoutSeconds"]) as group:
            queued = group.collect("ready", published)
            connects.append(elapsed(start))
            samples.append(await_watches(server, first["watches"] + n))
            if generation == policy["cohorts"]:
                # The previous observer was killed before the update. Only LIST can recover it.
                events += verify(site, published, queued, generation - 1, "relist", interrupted)
                recovery = elapsed(interrupted)
            if generation == policy["cohorts"] - 1:
                interrupted = time.monotonic()
                group.stop()
                samples.append(await_watches(server, first["watches"]))
                published = site.change(generation)
            else:
                changed = time.monotonic()
                published = site.change(generation)
                queued = group.collect("update", published)
                if generation == 2:
                    with ThreadPoolExecutor(max_workers=1) as peer:
                        ready = threading.Event()
                        failure = peer.submit(outage, site, ready)
                        require(ready.wait(timeout=2), "peer worker unavailable")
                        healthy_start = time.monotonic()
                        events += verify(site, published, queued, generation, "watch", changed)
                        healthy = elapsed(healthy_start)
                        held = failure.result()
                else:
                    events += verify(site, published, queued, generation, "watch", changed)
            observers.append(group.max_rss)
        samples.append(await_watches(server, first["watches"]))
    stable = metrics(server)
    replay = time.monotonic()
    events += verify(site, published, dict.fromkeys(site.keys, replay), generation, "replay", replay)
    final = metrics(server)
    samples.append(final)
    window = time.monotonic() - watch_start
    requests = final["requests"] - first["requests"]
    seconds = cpu(resource.RUSAGE_SELF) + cpu(resource.RUSAGE_CHILDREN) - cpu_start
    queue = [item["queueMs"] for item in events]
    lag = [item["lagMs"] for item in events]
    durations = [item["durationMs"] for item in builds.values()]
    peak = max(m["watches"] for m in samples) - first["watches"]
    return {
        "domains": n, "kubernetes": server.request("/version")["gitVersion"],
        "technicalFailures": final["errors"] - first["errors"],
        "staleAccepted": site.refused.count(False), "lagRefusals": site.refused.count(True),
        "unchangedWrites": final["writes"] - stable["writes"], **held,
        "builds": len(builds), "buildsByTarget": builds, "wallBuildMs": build_wall,
        "maxBuildMs": max(durations), "maxQueueMs": max(queue), "p95QueueMs": p95(queue),
        "maxLagMs": max(lag), "p95LagMs": p95(lag), "maxReconnectMs": max(connects),
        "maxRecoveryMs": recovery, "maxHealthyBatchMs": healthy,
        "maxHarnessMiB": resource.getrusage(resource.RUSAGE_SELF).ru_maxrss / 1024,
        "maxObserverMiB": max(observers), "maxChildMiB": resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss / 1024,
        "maxApiMiB": max(m["rss"] for m in samples),
        "maxClientCpuSecondsPerDomain": seconds / n, "maxApiCpuSecondsPerDomain": (final["cpu"] - first["cpu"]) / n,
        "requests": requests, "maxApiRequestsPerDomain": requests / n, "requestsPerSecond": requests / window,
        "lists": final["lists"] - first["lists"], "streams": final["streams"] - first["streams"],
        "backgroundWatches": first["watches"], "peakWatches": peak, "maxWatchesPerDomain": peak / n,
        "maxQueuePerDomain": max(item["batchDepth"] for item in events) / n,
        "verified": sum(item["decision"] == "watch" for item in events),
        "recovered": sum(item["decision"] == "relist" for item in events),
        "trace": events,
    }


def sample(n, aps, policy):
    keys = ["pr-" + str(142 + i) for i in range(n)]
    with control_plane([*USERS, *map(watcher, keys)]) as server:
        require(server.request("/version")["gitVersion"] == policy["kubernetes"], "wrong API version")
        site = Installation(server, keys, aps, policy)
        result = exercise(site)
        result["failures"] = qualify(policy, result)
        return result


def checksum(path):
    result = sha256()
    with path.open("rb") as data:
        for block in iter(lambda: data.read(1024**2), b""):
            result.update(block)
    return result.hexdigest()


def run(aps, policy):
    rows = []
    started = datetime.now(timezone.utc).isoformat()
    inputs = [BUDGET, aps, demo.CATALOG, demo.EXAMPLE / "program.tsx", demo.EXAMPLE / "apsides.lock.json"]
    pins = [checksum(path) for path in inputs]
    for n in policy["domains"]:
        print(f"Measuring {n} domain(s)", file=sys.stderr, flush=True)
        # Isolate each high-water RSS measurement and dispose of its API stack before the next one.
        process = subprocess.run([sys.executable, Path(__file__).resolve(), "--aps", aps,
                                  "--sample", str(n)], stdout=subprocess.PIPE)
        if process.returncode:
            rows.append({"domains": n, "failures": ["sample interrupted or failed"]})
            continue
        row = json.loads(process.stdout)
        require([checksum(path) for path in inputs] == pins, "input changed during measurements")
        require(row["domains"] == n and row["failures"] == qualify(policy, row), "invalid sample")
        rows.append(row)
    return {"profile": policy["profile"], "startedAt": started, "budgetSha256": pins[0],
            "apsSha256": pins[1], "inputs": {p.name: h for p, h in zip(inputs[2:], pins[2:], strict=True)},
            "samples": rows,
            "passed": all(not row["failures"] for row in rows)}


if __name__ == "__main__":
    budget = json.loads(BUDGET.read_bytes())
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--aps", type=Path, default=os.environ.get("APS", demo.ROOT / "target/debug/aps"))
    parser.add_argument("--sample", type=int, choices=budget["domains"], help=argparse.SUPPRESS)
    args = parser.parse_args()
    binary = args.aps.resolve()
    if args.sample:
        print(json.dumps(sample(args.sample, binary, budget)))
    else:
        result = run(binary, budget)
        print(json.dumps(result, indent=2))
        if not result["passed"]:
            sys.exit(1)
