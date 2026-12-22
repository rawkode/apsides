"""Capped HTTP measurements against the two preselected loopback applications."""
from contextlib import contextmanager, ExitStack
from dataclasses import dataclass, field
from http.client import HTTPConnection
import json
import math
import sys
import time

from objects import ROOT, check
sys.path.insert(0, str(ROOT / "examples" / "fleet" / "traffic"))
from endpoint import ADDRESS, LIMIT, NGINX, PODINFO, instance, local_container, validate

IMAGES = {"blue": PODINFO, "green": NGINX}
STABLE = PODINFO.split("@")[1]
HOST = "shop.example.com"
BLUE = {"target": "blue", "image": PODINFO, "url": "http://" + HOST}


@dataclass
class Samples:
    durations: list = field(default_factory=list)
    errors: int = 0

    @property
    def count(self):
        return len(self.durations)

    def summary(self):
        check(self.count > 0, "no traffic evidence")
        p95 = sorted(self.durations)[math.ceil(.95 * self.count) - 1]
        # Report upper histogram bounds to the integer-millisecond policy.
        return {"requests": self.count, "errors": self.errors,
                "p95Micros": math.ceil(p95 / 1000), "p95BucketMs": 10 * max(1, math.ceil(p95 / 10_000_000))}


class Requests:
    def __init__(self, addresses):
        self.uid = addresses["blue"][0]
        self.conn = {key: HTTPConnection(ADDRESS, port, timeout=3)
                     for key, (_, port) in addresses.items()}
        self.deadline = time.monotonic() + 180

    def close(self):
        for conn in self.conn.values():
            conn.close()

    def send(self, slot, measurements, fault=False):
        check(time.monotonic() < self.deadline and measurements.count < 20_000,
              "traffic budget exceeded")
        check(not fault or slot == "green", "only the candidate may fail")
        conn = self.conn[slot]
        start = time.perf_counter_ns()
        conn.request("GET", "/apsides-missing" if fault else "/",
                     headers={"Host": HOST, "Accept": "application/json"})
        response = conn.getresponse()
        body = response.read(LIMIT + 1)
        elapsed = time.perf_counter_ns() - start
        check(len(body) <= LIMIT and response.status == (404 if fault else 200),
              "unexpected request result")
        if slot == "blue":
            validate(body, BLUE, [self.uid])
        else:
            check((b"404 Not Found" if fault else b"Welcome to nginx!") in body,
                  "unexpected candidate response")
        measurements.errors += int(response.status >= 400)
        measurements.durations.append(elapsed)

    def window(self, weight, *, faults=False, midpoint=None):
        check(weight in (0, 5, 25, 50, 100), "unsupported traffic share")
        # At 5% use 20,000 requests to obtain 1,000 candidate samples. At
        # full cutover keep the reference on a separate non-live probe path.
        total = {0: 1000, 5: 20_000, 25: 4000, 50: 2000, 100: 1000}[weight]
        blue, green = Samples(), Samples()
        for i in range(total):
            if midpoint and i == total // 2:
                midpoint()
            if (i * 37) % 100 < weight:
                self.send("green", green, fault=faults and green.count % 50 == 0)
            else:
                self.send("blue", blue)
        live = blue.count
        check(live + green.count == total and green.count * 100 == weight * total,
              "traffic distribution mismatch")
        if not live:
            for _ in range(1000):
                self.send("blue", blue)
        return {"weight": weight, "liveStableRequests": live, "stable": blue.summary(),
                "candidate": green.summary() if green.count else None}


@contextmanager
def applications():
    values = {"PODINFO_PORT": "8080", "PUBLIC_URL": BLUE["url"], "PODINFO_UI_MESSAGE": json.dumps(BLUE)}
    with ExitStack() as stack:
        addresses = {"blue": stack.enter_context(instance(values, BLUE)),
                     "green": stack.enter_context(local_container(NGINX, {}))}
        reader = Requests(addresses)
        stack.callback(reader.close)
        deadline = time.monotonic() + 20
        while True:
            try:
                reader.send("green", Samples())
                break
            except OSError:
                reader.close()
                if time.monotonic() >= deadline:
                    raise
                time.sleep(.1)
        yield addresses, reader
