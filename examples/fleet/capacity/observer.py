"""A disposable snapshot consumer. Observations schedule verification, never authorize effects."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import http.client
import json
import multiprocessing
import resource
import ssl
import threading
import time
from urllib.parse import urlencode


def require(ok, reason):
    if not ok:
        raise RuntimeError(reason)


def check(obj, key, ns, uid):
    metadata = obj["metadata"]
    require(obj.get("kind", "ConfigMap") == "ConfigMap" and metadata["uid"] == uid
            and metadata["name"] == key and metadata["namespace"] == ns
            and not metadata.get("deletionTimestamp"), "unexpected projection identity")
    return metadata["resourceVersion"]


def observe(port, ca, timeout, bindings, pipe):
    """One LIST followed by one short-lived watch per namespace."""
    lock = threading.Lock()
    tls = ssl.create_default_context(cafile=str(ca))

    def send(target, phase, version):
        with lock:
            pipe.send((target, phase, version, time.monotonic(),
                       resource.getrusage(resource.RUSAGE_SELF).ru_maxrss / 1024))

    def watch(target):
        ns, uid, token = bindings[target]
        key = "apsides-environment"
        path = f"/api/v1/namespaces/{ns}/configmaps?"
        headers = {"Authorization": "Bearer " + token, "Accept": "application/json"}
        query = {"fieldSelector": "metadata.name=" + key}
        client = http.client.HTTPSConnection("127.0.0.1", port, timeout=timeout, context=tls)
        step = "LIST"
        try:
            client.request("GET", path + urlencode(query), headers=headers)
            response = client.getresponse()
            step = f"LIST-{response.status}"
            require(response.status == 200, "LIST denied")
            snapshot = json.loads(response.read(131072))
            # Typed list entries can omit kind and apiVersion.
            require(snapshot["kind"] == "ConfigMapList", "unexpected list type")
            item, = snapshot["items"]
            version = check(item, key, ns, uid)
            query.update(watch="true", resourceVersion=snapshot["metadata"]["resourceVersion"],
                         timeoutSeconds=timeout)
            step = "WATCH"
            client.request("GET", path + urlencode(query), headers=headers)
            stream = client.getresponse()
            step = f"WATCH-{stream.status}"
            require(stream.status == 200, "WATCH denied")
            send(target, "ready", version)
            event = json.loads(stream.readline(131072))
            require(event["type"] == "MODIFIED" and event["object"]["kind"] == "ConfigMap",
                    "unexpected event")
            send(target, "update", check(event["object"], key, ns, uid))
            stream.close()
        except Exception as error:
            # Do not propagate response bodies or request details across processes.
            send(target, "hold-" + step + "-" + type(error).__name__, None)
        finally:
            client.close()

    with ThreadPoolExecutor(max_workers=len(bindings)) as workers:
        list(workers.map(watch, bindings))
    pipe.close()


class Batch:
    def __init__(self, pipe, process, timeout):
        self.pipe, self.process, self.timeout = pipe, process, timeout
        self.max_rss = 0
        self.stopped = False

    def collect(self, phase, published):
        deadline = time.monotonic() + self.timeout
        samples = {}
        for _ in published:
            require(self.pipe.poll(max(0, deadline - time.monotonic())), "observer deadline")
            target, event, version, at, rss = self.pipe.recv()
            require(event == phase, f"observer expected {phase} but received {event}")
            require(target not in samples and target in published
                    and version == published[target]["projectionVersion"], "missing or stale observation")
            samples[target] = at
            self.max_rss = max(self.max_rss, rss)
        return samples

    def stop(self):
        require(self.process.is_alive(), "observer exited before interruption")
        self.process.kill()
        self.process.join(timeout=5)
        require(self.process.exitcode == -9, "observer kill unconfirmed")
        self.stopped = True


@contextmanager
def subscriptions(server, bindings, timeout):
    ctx = multiprocessing.get_context("spawn")
    receiver, sender = ctx.Pipe(duplex=False)
    port = int(server.endpoint.rsplit(":", 1)[1])
    process = ctx.Process(target=observe, args=(port, server.ca, timeout, bindings, sender))
    process.start()
    sender.close()
    try:
        group = Batch(receiver, process, timeout)
        yield group
        process.join(timeout=5)
        require(process.exitcode == (-9 if group.stopped else 0), "observer exit failure")
    finally:
        if process.is_alive():
            process.kill()
        process.join(timeout=5)
        receiver.close()
        process.close()
