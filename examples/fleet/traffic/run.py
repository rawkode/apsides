"""An opt-in local rehearsal with two API servers and disposable application containers."""
from contextlib import ExitStack, contextmanager
from copy import deepcopy
import json
import os
from pathlib import Path
import tempfile

from endpoint import authority, ingress, replicas, require, verify
from staging import EU, US, Staging, NAMES, url
from demo import write
from journal import load, now
from exercise import ROOT, USERS, control_plane
from control_plane import ports
from recheck import retarget


@contextmanager
def route(drill, target, deployment, host, other):
    with replicas(deployment, target, host) as pool:
        with ingress(drill.secrets, host, pool) as port:
            yield lambda: verify(drill.secrets, port, target, host, pool, other)


def reject_change(drill, folder, kind, action):
    """A modified artifact must neither reach the API nor establish health."""
    path = folder / "artifact/ir.json"
    original = path.read_bytes()
    ir = load(path)
    desired = next(r["desired"] for r in ir["resources"] if r["kind"] == kind)
    if kind == "Service":
        desired["spec"]["selector"] = {"app": "substitute"}
    else:
        desired["data"]["binding.json"] = "{}"
    head = drill.waves.read()["head"]
    try:
        write(path, ir)
        action()
    except ValueError as error:
        if str(error) != "IR differs from approved digest":
            raise
    else:
        raise AssertionError("edited IR was trusted")
    finally:
        path.write_bytes(original)
    require(drill.waves.read()["head"] == head, "tampering changed the journal")


def run(drill, port):
    # The previous US deployment is an isolated baseline, outside the test release journal.
    previous = drill.compile_us("previous", previous=True)
    equivalent = drill.compile_us("equivalent", equivalent=True)
    original = drill.output / "original"
    reject_change(drill, previous, "Service", lambda: drill.baseline(previous))
    before = drill.baseline(previous)
    eu_host, us_host = (drill.plan["targets"][t]["route"]["hostname"] for t in (EU, US))
    require(before["Deployment"]["metadata"]["generation"] == 1, "unexpected baseline")
    production = drill.waves.read()["progress"]["prod"]
    authority(drill.secrets)
    drill.activate("qa")
    eu, us = drill.reserve(EU), drill.reserve(US)
    drill.publish(EU, eu)
    drill.publish(US, us)
    for kind in ("Service", "ConfigMap"):
        reject_change(drill, original / EU, kind, lambda: drill.apply(EU, original / EU))
    for kind in NAMES:
        drill.servers[EU].request(url(kind), user=drill.users[EU], expect=(404,))
    region = drill.apply(EU, original / EU)
    with ExitStack() as old_site:
        eu_probe = old_site.enter_context(route(drill, EU, region["Deployment"], eu_host, us_host))

        def retire():
            old_site.close()
            try:
                eu_probe()
            except ConnectionRefusedError:
                return
            raise AssertionError("old EU listener did not retire")

        drill.probes[EU] = eu_probe
        drill.apply_effect(eu)
        drill.complete(eu)
        reject_change(drill, original / EU, "ConfigMap", lambda: drill.observe(eu))
        with route(drill, US, before["Deployment"], "previous.us.staging.example.com", us_host) as old:
            previous_reply = old()
            require(previous_reply["hostname"] != us_host, "expected different US hostname")
            drill.waves.submit(drill.start_command("preprod"), reject="no predecessor health")
            saved = drill.waves.read()["progress"][EU]["committed"]
        # Reopen the journal on every command. No European action needs replay.
        current = drill.apply(US, original / US)
        require(current["Deployment"]["metadata"]["generation"] == 2 and
                current["Service"] == before["Service"], "expected a single rollout and stable Service")
        with route(drill, US, current["Deployment"], us_host, eu_host) as us_probe:
            drill.probes[US] = us_probe
            drill.apply_effect(us)
            drill.complete(us)
            first = drill.waves.read()
            require("preprod" in first["eligible"] and saved == first["progress"][EU]["committed"],
                    "promotion did not recover from partial staging")
            require(drill.receipts[US]["certificateSha256"] != drill.receipts[EU]["certificateSha256"],
                    "shared staging certificate")
            # Same bytes, then a separate edit that explicitly requests the inherited count.
            for folder in (original / US, equivalent):
                require(drill.apply(US, folder) == current and drill.apply(EU, original / EU) == region,
                        "replay changed stored state")
            drill.observe(eu)
            drill.observe(us)
            require("preprod" in drill.waves.read()["eligible"], "fresh evidence was not retained")
        # A stopped route cannot supply new evidence. Replace green with a signed negative result.
        try:
            us_probe()
        except ConnectionRefusedError:
            pass
        else:
            raise AssertionError("stopped endpoint did not refuse connections")
        at = now()
        failed = {**drill.waves.read()["progress"][US]["health"], "healthy": False,
                  "observedAt": at, "expiresAt": at + 120,
                  "sequence": drill.samples[US] + 1, "evidenceDigest": drill.evidence({"routeDown": us_host})}
        drill.waves.submit({"command": "observe",
                            "health": drill.waves.sign("observer", "target-health", failed)})
        require("preprod" not in drill.waves.read()["eligible"], "route outage failed to withdraw eligibility")
        drill.samples[US] += 1
        with route(drill, US, current["Deployment"], us_host, eu_host) as restarted:
            drill.probes[US] = restarted
            drill.observe(us)
            final = drill.waves.read()
            require("preprod" in final["eligible"] and final["progress"]["prod"] == production and
                    not drill._effect("prod").exists(),
                    "wrong recovered state")
            require(current == drill.apply(US, equivalent), "route restart caused another rollout")
            before_rotation = deepcopy(drill.receipts)
            rotation = retarget(drill, eu, port, route, retire)
        return {"mode": "local-containers-and-isolated-apis", "staging": before_rotation, "retarget": rotation,
                "previous": previous_reply, "productionTouched": False,
                "editedIR": "rejected", "partialPromotion": "held", "completePromotion": "eligible", "outage": "held",
                "sameInput": "unchanged", "equivalentEdit": "unchanged", "restart": "unchanged",
                "approval": "test keys", "registry": "simulated", "qa": "simulated",
                "audit": drill.waves.audit()}


def main():
    os.umask(0o077)
    port, = ports(1)
    with (tempfile.TemporaryDirectory() as root, control_plane(USERS, webhook_port=port) as eu,
          control_plane(USERS) as us):
        with Staging(ROOT / "target/debug/aps", Path(root) / "staging", {EU: eu, US: us}) as drill:
            result = run(drill, port)
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
