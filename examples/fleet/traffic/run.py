"""An opt-in local rehearsal with two API servers and disposable application containers."""
from contextlib import ExitStack, contextmanager
from copy import deepcopy
import json
import os
from pathlib import Path
import tempfile

from endpoint import StaleConfiguration, authority, endpoint, ingress, instance, replicas, require, verify, workload
from staging import EU, US, Staging, NAMES, url
from demo import write
from journal import load, now
from exercise import ROOT, USERS, control_plane
from control_plane import ports
from recheck import retarget


@contextmanager
def route(drill, target, deployment, host, other, *, tls=None):
    with replicas(deployment, target, host) as pool:
        with ingress(drill.secrets, host, pool, tls=tls) as port:
            yield lambda: verify(drill.secrets, port, target, host, pool, other)


@contextmanager
def rolling_us(drill, current, host, other, tls):
    """Keep two live replicas while replacing the last member of the routed pool."""
    deployment = current["Deployment"]
    count, values, identity = workload(deployment, US, host)
    with ExitStack() as stack:
        retained = dict(stack.enter_context(instance(values, identity)) for _ in range(count - 1))
        require(len(retained) == count - 1, "ambiguous retained replicas")

        @contextmanager
        def pool(source=deployment, source_host=host):
            with (replicas(source, US, source_host, retained=retained) as members,
                  ingress(drill.secrets, host, members, tls=tls) as port):
                drill.probes[US] = lambda: verify(drill.secrets, port, US, host, members, other)
                yield members

        yield pool


def shared_certificate(drill, us, members, host, other):
    """A certificate accepted for the peer must revoke existing health immediately."""
    valid = drill.probes[US]
    before = drill.waves.read()
    require("preprod" in before["eligible"], "certificate drill needs fresh health")
    tls = endpoint(drill.secrets, host, shared_test=True)
    with ingress(drill.secrets, host, members, tls=tls) as port:
        drill.probes[US] = lambda: verify(drill.secrets, port, US, host, members, other)
        try:
            drill.observe(us)
        except ValueError as error:
            if str(error) != "cross-target certificate accepted":
                raise
        else:
            raise AssertionError("certificate spanning both staging sites accepted")
        finally:
            drill.probes[US] = valid
    denied = drill.waves.read()
    prior = before["progress"][US]["health"]
    latest = denied["progress"][US]["health"]
    require(prior["expiresAt"] > now() and not latest["healthy"]
            and latest["sequence"] == prior["sequence"] + 1
            and latest["evidenceDigest"] == drill.receipts[US]["evidenceDigest"]
            and denied["progress"][EU] == before["progress"][EU]
            and "preprod" not in denied["eligible"], "cross-target TLS did not withdraw health")
    drill.waves.submit(drill.start_command("preprod"), reject="predecessor evidence stale")


def stale_config(drill, pool, previous, us):
    start = drill.waves.read()
    before = drill.receipts[US]
    require("preprod" in start["eligible"], "missing healthy baseline")
    with pool(previous["Deployment"], "previous.us.staging.example.com"):
        try:
            drill.observe(us)
        except StaleConfiguration:
            pass
        else:
            raise AssertionError("stale replica was accepted")
        denied = drill.waves.read()
        negative = denied["progress"][US]["health"]
        bad = drill.receipts[US]
        require(not negative["healthy"] and negative["evidenceDigest"] == bad["evidenceDigest"]
                and before["expiresAt"] > now() and "preprod" not in denied["eligible"]
                and denied["progress"][EU] == start["progress"][EU], "stale replica did not withdraw health")
        drill.waves.submit(drill.start_command("preprod"), reject="predecessor evidence stale")
    with pool():
        drill.observe(us)
        recovered = drill.waves.read()
        require("preprod" in recovered["eligible"] and recovered["progress"][EU] == start["progress"][EU]
                and recovered["progress"][US]["committed"] == start["progress"][US]["committed"],
                "replacing the stale replica did not restore health")
    return {"before": before, "stale": bad, "after": drill.receipts[US],
            "whileStale": "refused", "afterReplacement": "eligible"}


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
    previous, equivalent = drill.previous[0], drill.equivalent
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
        us_tls = endpoint(drill.secrets, us_host)
        with rolling_us(drill, current, us_host, eu_host, us_tls) as pool:
            with pool() as members:
                drill.apply_effect(us)
                drill.complete(us)
                first = drill.waves.read()
                require("preprod" in first["eligible"] and saved == first["progress"][EU]["committed"],
                        "promotion did not recover from partial staging")
                require(drill.receipts[US]["certificateSha256"] != drill.receipts[EU]["certificateSha256"],
                        "shared staging certificate")
                shared_certificate(drill, us, members, us_host, eu_host)
                # Same bytes, then a separate edit that explicitly requests the inherited count.
                for folder in (original / US, equivalent):
                    require(drill.apply(US, folder) == current and drill.apply(EU, original / EU) == region,
                            "replay changed stored state")
                drill.observe(eu)
                drill.observe(us)
                require("preprod" in drill.waves.read()["eligible"], "fresh evidence was not retained")
            stale = stale_config(drill, pool, before, us)
        # Reuse the ordinary observer for an unresponsive route, too.
        try:
            drill.observe(us)
        except ConnectionRefusedError:
            pass
        else:
            raise AssertionError("stopped endpoint did not refuse connections")
        require("preprod" not in drill.waves.read()["eligible"]
                and drill.receipts[US]["failure"] == "probe", "route outage failed to withdraw eligibility")
        with route(drill, US, current["Deployment"], us_host, eu_host, tls=us_tls) as restarted:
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
                "previous": previous_reply, "mixedReplicas": stale, "productionTouched": False,
                "sharedCertificate": "refused", "editedIR": "rejected",
                "partialPromotion": "held", "completePromotion": "eligible", "outage": "held",
                "sameInput": "unchanged", "equivalentEdit": "unchanged", "restart": "unchanged",
                "approval": "test keys", "registry": "simulated", "qa": "simulated",
                "audit": drill.waves.audit()}


def main():
    os.umask(0o077)
    port, = ports(1)
    with (tempfile.TemporaryDirectory() as root, control_plane(USERS, webhook_port=port) as eu,
          control_plane(USERS) as us):
        with Staging(ROOT / "target/debug/aps", Path(root) / "staging", {EU: eu, US: us},
                     rotation=(EU, "next.eu.staging.example.com")) as drill:
            result = run(drill, port)
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
