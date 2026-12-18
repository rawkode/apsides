"""An opt-in local rehearsal with two API servers and disposable application containers."""
from contextlib import contextmanager
import json
import os
from pathlib import Path
import tempfile

from endpoint import authority, ingress, replicas, require, verify
from staging import EU, US, Staging
from journal import now
from exercise import ROOT, USERS, control_plane


@contextmanager
def route(drill, target, deployment, host, other):
    with replicas(deployment, target, host) as pool:
        with ingress(drill.secrets, host, pool) as port:
            yield lambda: verify(drill.secrets, port, target, host, pool, other)


def run(drill):
    # The previous US deployment is an isolated baseline, outside the test release journal.
    previous = drill.compile_us("previous", previous=True)
    equivalent = drill.compile_us("equivalent", equivalent=True)
    original = drill.output / "original"
    before = drill.apply(US, previous)
    eu_host, us_host = (drill.plan["targets"][t]["route"]["hostname"] for t in (EU, US))
    require(before["Deployment"]["metadata"]["generation"] == 1, "unexpected baseline")
    production = drill.waves.read()["progress"]["prod"]
    authority(drill.secrets)
    drill.activate("qa")
    eu, us = drill.reserve(EU), drill.reserve(US)
    drill.publish(EU, eu)
    drill.publish(US, us)
    region = drill.apply(EU, original / EU)
    with route(drill, EU, region["Deployment"], eu_host, us_host) as eu_probe:
        drill.probes[EU] = eu_probe
        drill.apply_effect(eu)
        drill.complete(eu)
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
        return {"mode": "local-containers-and-isolated-apis", "staging": drill.receipts,
                "previous": previous_reply, "productionTouched": False,
                "partialPromotion": "held", "completePromotion": "eligible", "outage": "held",
                "sameInput": "unchanged", "equivalentEdit": "unchanged", "restart": "unchanged",
                "approval": "test keys", "registry": "simulated", "qa": "simulated",
                "audit": drill.waves.audit()}


def main():
    os.umask(0o077)
    with tempfile.TemporaryDirectory() as root, control_plane(USERS) as eu, control_plane(USERS) as us:
        with Staging(ROOT / "target/debug/aps", Path(root) / "staging", {EU: eu, US: us}) as drill:
            result = run(drill)
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
