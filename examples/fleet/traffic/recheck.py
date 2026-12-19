"""Rotate the EU DNS zone, requiring new evidence on both staging sites."""
from copy import deepcopy
import json
import subprocess

from admission import (CONTROL, configure, deny_stale_projection, generation, held, patch_current,
                       publish_epoch, refresh_projection, register, replace_writer, stop)
from exercise import cm_url
from endpoint import require
from journal import load
from staging import APP, EU, US, NAMES, PATHS, objects


def retarget(drill, eu, port, route, retire):
    api = drill.servers[EU]
    prior, writer = generation(api, eu, drill.artifacts)
    path = api.folder / "writer.json"
    replace_writer(path, writer)
    cutover = configure(api, port, eu, {APP: path})
    proc = subprocess.Popen([drill.aps, "fleet", "admission", "--config", api.folder / "config.json"],
                            stdout=subprocess.DEVNULL)
    try:
        register(api, port, proc, [APP])
        return exercise(drill, prior, cutover, path, route, retire)
    finally:
        stop(proc)


def exercise(drill, prior, cutover, path, route, retire):
    api = drill.servers[EU]
    before = drill.waves.read()
    previous = deepcopy(drill.stored)
    previous_plan = drill.plan
    service = objects(*drill.applied[EU])["Service"]
    patch_current(api, PATHS["Service"], service, drill.users[EU], deny=True)
    source = cm_url(CONTROL)
    cm = api.request(source)
    profile = json.loads(cm["data"]["profile.json"])
    profile["routing"]["dnsZone"] = "next.eu.staging.example.com"
    profile["profileRevision"] += 1
    observation = json.loads(cm["data"]["observations.json"])
    observation["profileRevision"] = profile["profileRevision"]
    cm["data"] = {"profile.json": json.dumps(profile), "observations.json": json.dumps(observation)}
    held(api.request(source, "PUT", cm, cutover, (403,)))
    drill.freeze(EU, profile)
    patch_current(api, PATHS["Service"], service, prior, deny=True)
    drill.fence(EU).apply("drain", "drain", target=EU, publicationId="drill-cutover",
                          proof=drill.proof(EU, ["profile", "drill-cutover"]))
    published = api.request(source, "PUT", cm, cutover)
    publish_epoch(api, drill, EU, published)
    patch_current(api, PATHS["Service"], service, prior, deny=True)
    reviewed = drill.compile("rotated", load(drill.artifacts / "catalog.json"))
    drill.review(reviewed, retain=["qa", US])
    # Renew the review before independent read-back. Both receipts must
    # still identify the original deployment, never the intermediate review.
    intermediate = drill.waves.read()
    drill.review(reviewed, retain=["qa", US])
    for target in ("qa", US):
        require(intermediate["progress"][target]["retained"] ==
                drill.waves.read()["progress"][target]["retained"] == before["progress"][target]["committed"],
                "lost a retained generation between reviews")
    drill.artifacts = drill.output / "rotated"
    changed = [t for t, entry in drill.plan["targets"].items() if previous_plan["targets"][t] != entry]
    require(changed == [EU] and previous_plan["candidateDigest"] == drill.plan["candidateDigest"],
            "EU profile affected another target or changed the release candidate")
    deny_stale_projection(drill, EU)
    refresh_projection(api, drill, EU)
    patch_current(api, PATHS["Service"], service, prior, deny=True)
    state = drill.waves.read()
    require(state["revalidatable"] == ["qa"] and not state["verified"],
            "prior evidence crossed reviews")
    drill.revalidate("qa")
    drill.waves.submit(drill.start_command(US), reject="already started")
    drill.revalidate(US)
    require("preprod" not in drill.waves.read()["eligible"], "EU gates opened early")
    active = drill.reserve(EU)
    user, writer = generation(api, active, drill.artifacts)
    replace_writer(path, writer)
    patch_current(api, PATHS["Service"], service, user, deny=True)
    drill.apply_effect(active)
    drill.finish(active, True)
    drill.users[EU] = user
    patch_current(api, PATHS["Service"], service, prior, deny=True)
    stored = drill.apply(EU, drill.artifacts / EU)
    new_host = drill.plan["targets"][EU]["route"]["hostname"]
    old_host = previous_plan["targets"][EU]["route"]["hostname"]
    require(new_host != old_host and stored["Deployment"]["metadata"]["generation"] ==
            previous[EU]["Deployment"]["metadata"]["generation"] + 1,
            "expected one EU rollout")
    require(stored["Service"] == previous[EU]["Service"], "changed the stable Service")
    with route(drill, EU, stored["Deployment"], new_host, old_host) as probe:
        probe()
        retire()
        drill.probes[EU] = probe
        drill.record_activation(active, drill.readback(active), observe=True)
        drill.probes[US]()
        require(all(drill.live(US, kind) == previous[US][kind] for kind in NAMES),
                "the US target was rewritten")
        final = drill.waves.read()
        require("preprod" in final["eligible"] and "prod" not in final["eligible"]
                and final["progress"]["prod"] == before["progress"]["prod"]
                and not drill._effect("prod").exists(), "promotion gates changed unexpectedly")
        for key in ("qa", US):
            old = before["progress"][key]
            current = final["progress"][key]
            require(old["committed"] == current["committed"] and current["health"]["subject"] ==
                    current["revalidation"]["subject"] and current["health"] != old["health"],
                    "missing fresh approval and observation for retained target")
        return {"oldListener": "refused", "changed": changed, "retained": ["qa", US], "candidate": "unchanged",
                "euHost": new_host, "euGeneration": stored["Deployment"]["metadata"]["generation"],
                "usGeneration": previous[US]["Deployment"]["metadata"]["generation"],
                "usObjects": "unchanged", "preprodBeforeReadback": "held", "preprod": "eligible",
                "newEvidence": deepcopy(drill.receipts)}
