"""Drive locked blue-green and canary handlers from actual loopback responses."""
from concurrent.futures import ThreadPoolExecutor
from threading import Event
import time

from effects import Analysis, image, ready, revision, verify_ready
from objects import check, identity, refused
from requests_lab import HOST, IMAGES, STABLE, Requests, Samples, applications


def bindings(owners):
    for slot, digest in (("blue", owners.stable), ("green", owners.release)):
        slot_object = owners.workloads[slot]
        verify_ready(slot_object, digest)
        deployment = slot_object.read()
        service = owners.services[slot].read()
        labels = {"slot": slot}
        port, = service["spec"]["ports"]
        check(image(deployment) == IMAGES[slot] and deployment["spec"]["replicas"] == 1
              and deployment["spec"]["template"]["metadata"]["labels"] == labels
              and deployment["spec"]["selector"]["matchLabels"] == labels
              and service["spec"]["selector"] == labels and port["targetPort"] == 8080
              and port["port"] == 80, "unexpected backend binding")
    return owners.backend_versions()


def cutover(owners, addresses, record, before, after):
    """Keep a reader sampling the actual Service selector throughout the write."""
    front = owners.services["front"]
    uid, version = identity(front.read())
    armed, stop = Event(), Event()

    def probe():
        http = Requests(addresses)
        samples = {key: Samples() for key in IMAGES}
        deadline = time.monotonic() + 15
        try:
            while not stop.is_set() and time.monotonic() < deadline:
                service = owners.api.request(front.path, user="review")
                name = service["spec"]["selector"]["slot"]
                check(identity(service)[0] == uid and service["spec"]["selector"] == {"slot": name}
                      and not service["metadata"].get("deletionTimestamp")
                      and (identity(service)[1] == version) == (name == before),
                      "unknown Service revision")
                for _ in range(10):
                    http.send(name, samples[name])
                if name == after:
                    check(armed.is_set(), "unobserved initial selector")
                    return {k: s.count for k, s in samples.items()}
                armed.set()
                stop.wait(.02)
            raise RuntimeError("selector did not converge")
        finally:
            http.close()

    with ThreadPoolExecutor(max_workers=1) as pool:
        stream = pool.submit(probe)
        try:
            check(armed.wait(6), "traffic failed to start")
            owners.selector(record, before, after)
            return stream.result(timeout=15)
        finally:
            stop.set()


def blue_green(owners, addresses, reader):
    front = owners.services["front"]
    steps, probes, samples = ["blue"], [], []
    for before, after in (("blue", "green"), ("green", "blue")):
        prior = (identity(front.read()), bindings(owners))
        check(front.live["spec"]["selector"] == {"slot": before}, "wrong active slot")
        # Mirror a probe window to each backend. Only the candidate receives
        # requests for the deliberately missing path during rollback.
        window = reader.window(50, faults=before == "green")
        blue, green = window["stable"], window["candidate"]
        check(prior == (identity(front.read()), bindings(owners)), "moving smoke evidence")
        record = owners.smoke_test(
            active=before, blueRequests=str(blue["requests"]), greenRequests=str(green["requests"]),
            blueErrors=str(blue["errors"]), greenErrors=str(green["errors"]),
            smokePassed="false" if green["errors"] else "true")
        check(owners.smoke_tests[record.pin] == prior, "stale smoke evidence")
        probes.append(cutover(owners, addresses, record, before, after))
        steps.append(front.read()["spec"]["selector"]["slot"])
        samples.append(window)
    check(front.writes == 2 and samples[1]["candidate"]["errors"] == 20, "missing rollback")
    return {"switches": steps, "inFlightProbes": probes, "mirrored": samples}


def canary(owners, reader):
    route = owners.route
    samples = []
    for current, expected in ((5, 25), (25, 50), (50, 100), (100, 100), (100, 0)):
        owners.acknowledge(route)
        owners.lab.now += 300
        ack = owners.acknowledgements[route.name]
        refs = bindings(owners)
        observed = owners.current_weight(route, current)
        check(route.live["spec"]["hostnames"] == [HOST], "wrong route hostname")
        window = reader.window(observed, faults=expected == 0)
        check(ack.route == revision(route.read()) and refs == bindings(owners),
              "route changed during measurements")
        blue, green = window["stable"], window["candidate"]
        record = owners.lab.issue(
            "canary", weight=str(observed), stableWeight=str(100 - observed),
            routeAcknowledged="true", dwellSeconds=str(owners.lab.now - ack.at),
            liveStableRequests=str(window["liveStableRequests"]), stableRequests=str(blue["requests"]),
            stableErrors=str(blue["errors"]), stableP95Ms=str(blue["p95BucketMs"]),
            candidateRequests=str(green["requests"]), candidateErrors=str(green["errors"]),
            candidateP95Ms=str(green["p95BucketMs"]))
        owners.analyses[record.pin] = Analysis(ack.route, ack, refs, owners.lab.now)
        check(owners.change_weight(route, record) == expected, "unexpected canary action")
        samples.append({**window, "decision": record.result["decision"], "reason": record.result["reason"]})
    owners.acknowledge(route)

    def observe_recovery(interrupt=None):
        previous = owners.acknowledgements[route.name]
        before = bindings(owners)
        measured = reader.window(owners.current_weight(route, 0), midpoint=interrupt)
        check(previous == owners.acknowledgements[route.name]
              and previous.route == revision(route.read()) and before == bindings(owners),
              "moving recovery evidence")
        owners.current_weight(route, 0)
        return measured

    def refresh_route():
        # Even an identical decision with a newer status version needs a
        # fresh observation window. The actual API stores both status writes.
        owners.lab.now += 1
        owners.acknowledge(route)

    def refresh_backend():
        ready(owners.workloads["blue"], False)
        ready(owners.workloads["blue"])

    refused(lambda: observe_recovery(refresh_route), "moving recovery evidence")
    refused(lambda: observe_recovery(refresh_backend), "moving recovery evidence")
    recovery = observe_recovery()
    check(route.writes == 4 and recovery["liveStableRequests"] == 1000 and not recovery["candidate"]
          and samples[-1]["candidate"]["errors"] == 20, "unverified canary recovery")
    return {"weights": [item["weight"] for item in samples[:-1]] + [recovery["weight"]],
            "measurements": samples, "abort": samples[-1]["reason"], "dwell": "simulated",
            "recovery": recovery, "routeDrift": "held", "backendDrift": "held"}


def exercise(owners):
    bindings(owners)
    with applications() as (addresses, reader):
        return {"blueGreen": blue_green(owners, addresses, reader), "canary": canary(owners, reader),
                "productionTouched": False, "routing": "client-side loopback", "images": IMAGES}
