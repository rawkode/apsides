"""Run one signed, two-target review against independent loopback Flux installations."""
import argparse
from contextlib import ExitStack, contextmanager
import json
import os
from pathlib import Path
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[2]
sys.path[:0] = [str(ROOT / name) for name in
                ("compatibility", "examples/fleet/traffic", "examples/reactive/kubernetes")]
from staging import EU, US, Staging, objects
from demo import digest
from exercise import USERS, control_plane
from endpoint import PODINFO_CHART_COMMAND, authority, ingress, instance, verify
from objects import install_route
from git_owner import MAIN, Repository
from lab import Hold, lab, require
from flux_local.binaries import PINS
from flux_local.controllers import controllers, git_server, grant, prepare
from flux_local.reconcile import APPS, CHART, DEPLOYMENT, RELEASE, ROUTE, SERVICE, REVIEW, SYNC, get, observe, point, until
from flux_local.review import APP, sync_spec
from contracts import ready
from flux_local.overlay import SITES, SOURCE, check_workload, proposal, review

RESOURCES = {"Deployment": DEPLOYMENT, "HTTPRoute": ROUTE, "Service": SERVICE}
READER = "lab-probes"


def reader(api):
    rules = [{"apiGroups": [group], "resources": [resource], "verbs": ["get"], "resourceNames": ["podinfo"]}
             for group, resource in (("apps", "deployments"), ("gateway.networking.k8s.io", "httproutes"),
                                     ("", "services"))]
    grant(api, READER, rules)
    api.request(DEPLOYMENT + "?dryRun=All", "PATCH", {}, user=READER, expect=(403,),
                content_type="application/merge-patch+json")
    return READER


class FluxStaging(Staging):
    """Flux alone writes the partner resources. The release registry remains a fixture."""

    def __init__(self, output, servers, repo):
        super().__init__(ROOT / "target/debug/aps", output, servers, account=reader)
        self.repo = repo

    def compile(self, name, catalog):
        catalog["sources"]["flux"] = SOURCE
        plan, reviews = super().compile(name, catalog)
        self.commit = proposal(self.repo, self.artifacts, plan, reviews)
        for site in SITES:
            pin = reviews[site]["irDigest"]
            self.applied[site] = (self.artifacts / site, pin)
            proof, _ = review(self.repo, self.commit, site, plan["targets"][site], objects(*self.applied[site]))
            # This becomes part of the signed release digest in Fixture.review.
            reviews[site]["flux"] = proof
        return plan, reviews

    def live(self, target, kind):
        return self.servers[target].request(RESOURCES[kind], user=self.users[target])

    def pending_deadline(self, site, reservation):
        self.check_profile(site)
        wave = self.waves.read()
        fence = self.fence(site).read()
        target = fence["targets"][site]
        permit = target["pending"]
        ticket = reservation["ticket"]
        require(wave["progress"][site].get("pending") == ticket and wave["revision"] == ticket["subject"]["revision"]
                and "qa" in wave["verified"] and not fence["incident"] and not fence["frozen"]
                and not target["replaced"] and permit and permit["id"] == reservation["permitId"]
                and permit["kind"] == "activation" and permit["plan"] == target["approved"]
                and permit["operationDigest"] == digest(["apsides.dev/fleet-activation/v1", ticket]),
                "missing staging permit")
        qa = wave["progress"]["qa"]["health"]
        return min(permit["expiresAt"], target["projectionUntil"], fence["sampleUntil"],
                   qa["expiresAt"], qa["tlsValidUntil"])

    def approved(self, site):
        ticket = self.ticket(site)
        entry = self.plan["targets"][site]
        proof, values = review(self.repo, self.commit, site, entry, objects(*self.applied[site]))
        artifact = self.original[1][site]
        subject = ticket["subject"]
        require(proof == artifact["flux"] and subject["release"]["releaseDigest"] == digest(artifact)
                and subject["release"]["irDigest"] == self.applied[site][1], "wrong partner authority")
        self.check_profile(site)
        return proof, values


class Admission:
    """Remember the earliest deadline even when a later read is delayed."""

    def __init__(self, drill, pending, clock=time.time, elapsed=time.monotonic):
        self.drill, self.pending = drill, pending
        self.clock, self.elapsed = clock, elapsed
        self.start, self.tick = clock(), elapsed()
        self.last = self.start
        self.limits = {}

    def require_current(self, *sites):
        for site in sites:
            current = self.drill.pending_deadline(site, self.pending[site])
            self.limits[site] = min(self.limits.get(site, current), current)
        # No more network or journal reads between this check and dispatch.
        deadline = min(self.limits[site] for site in sites)
        issued = max(self.pending[site]["ticket"]["issuedAt"] for site in sites)
        now = self.clock()
        age = self.elapsed() - self.tick
        require(issued <= self.last <= now < deadline and 0 <= age < deadline - self.start,
                "staging authority expired or clock regressed")
        self.last = now

    def publish(self):
        repo = self.drill.repo
        self.require_current(*SITES)
        repo.git("update-ref", MAIN, self.drill.commit, repo.base)


def stable_probe(receipt, readback, request):
    """Discard an entire sample on an inconclusive read. Never retry a changed identity."""
    before = readback()
    if before is None:
        return None
    require(before == receipt, "controller identity changed before the probe")
    observed = request()
    after = readback()
    if after is None:
        return None
    require(after == receipt, "controller identity changed during the probe")
    return observed


@contextmanager
def serving(drill, site, url, running, admission):
    api = drill.servers[site]
    repo = drill.repo
    review_data, values = drill.approved(site)
    revision = review_data["commit"]
    require(repo.head() == revision, "branch moved")
    pair = point(api, url, revision, site=site, authorize=lambda: admission.require_current(site))

    def flux_readback():
        status = observe(api, repo, url, revision, values, False, site=site)
        if status:
            require(pair == (revision, get(api, REVIEW)["metadata"]["uid"], get(api, APPS)["metadata"]["uid"])
                    and status["values"] == review_data["values"]
                    and status["configDigest"] == review_data["configDigest"], "wrong Flux generation")
        return status

    try:
        receipt = until(running, flux_readback, "Flux staging did not converge")
    except TimeoutError:
        # Never include controller messages, rendered resources or values in diagnostics.
        readiness = [ready(get(api, path)) for path in (REVIEW, APPS, CHART, RELEASE)]
        correct = get(api, RELEASE).get("status", {}).get("lastAttemptedConfigDigest") == review_data["configDigest"]
        print(f"{site} ready (source, overlay, chart, release) {readiness}, values match {correct}", file=sys.stderr)
        raise
    resources = {kind: drill.live(site, kind) for kind in RESOURCES}
    require([resources[k]["metadata"]["uid"] for k in ("Deployment", "Service", "HTTPRoute")] == receipt["uids"],
            "partner identity changed")
    drill.stored[site] = resources
    entry = drill.plan["targets"][site]
    values_env, identity = check_workload(site, entry, resources)
    host = entry["route"]["hostname"]
    other = drill.plan["targets"][US if site == EU else EU]["route"]["hostname"]
    with ExitStack() as stack:
        pool = dict(stack.enter_context(instance(values_env, identity, argv=PODINFO_CHART_COMMAND))
                    for _ in range(receipt["replicas"]))
        require(len(pool) == receipt["replicas"], "duplicate replica")
        port = stack.enter_context(ingress(drill.secrets, host, pool))

        def request():
            return verify(drill.secrets, port, site, host, pool, other)

        def probe():
            observed = until(running, lambda: stable_probe(receipt, flux_readback, request),
                             "inconclusive Flux observations", timeout=10)
            require(drill.approved(site)[0] == review_data, "review changed during the probe")
            running()
            return {**observed, "overlay": review_data, "flux": receipt}

        drill.probes[site] = probe
        yield


def reject_orphan(api, url, revision):
    """Without a source, the wrong overlay is dormant. Do not make it runnable."""
    orphan = api.request(SYNC, "POST", {
        "apiVersion": "kustomize.toolkit.fluxcd.io/v1", "kind": "Kustomization",
        "metadata": {"name": "apps", "namespace": APP}, "spec": sync_spec(US)})
    try:
        point(api, url, revision, site=EU)
    except Hold as error:
        require(str(error) == "refusing to adopt an existing Flux source or overlay" and not get(api, REVIEW)
                and get(api, APPS) == orphan, "wrong overlay was activated")
    else:
        raise AssertionError("accepted a foreign Kustomization")
    # No controller has started. Only retire the exact synthetic object we created.
    before = {k: orphan["metadata"][k] for k in ("uid", "resourceVersion")}
    api.request(APPS, "DELETE", {"kind": "DeleteOptions", "apiVersion": "v1", "preconditions": before},
                expect=(200, 202))
    require(not get(api, APPS), "orphan has not retired")


def exercise(drill, folder):
    authority(drill.secrets)
    drill.activate("qa")
    pending = {site: drill.reserve(site) for site in SITES}
    for site in SITES:
        drill.publish(site, pending[site])
        drill.approved(site)
    repo = drill.repo
    admission = Admission(drill, pending)
    admission.publish()
    with git_server(repo) as url, ExitStack() as stack:
        reject_orphan(drill.servers[EU], url, drill.commit)
        for site in SITES:
            running = stack.enter_context(controllers(drill.servers[site], folder / site))
            stack.enter_context(serving(drill, site, url, running, admission))
            admission.require_current(site)
            drill.apply_effect(pending[site])
            drill.complete(pending[site])
            if site == EU:
                drill.waves.submit(drill.start_command("preprod"), reject="no predecessor health")
                first = drill.waves.read()["progress"][EU]
                require(not get(drill.servers[US], DEPLOYMENT), "US reconciled before it was enrolled")
        after = drill.waves.read()
        require(first == after["progress"][EU] and "preprod" in after["eligible"],
                "unexpected staging progress")
        for site in SITES:
            drill.observe(pending[site])
        current = drill.waves.read()
        require("preprod" in current["eligible"] and "prod" not in current["eligible"]
                and not current["progress"]["prod"] and not drill._effect("prod").exists()
                and not drill._effect("preprod").exists() and repo.head() == drill.commit,
                "unexpected downstream transition")
        for site in SITES:
            health = current["progress"][site]["health"]
            require(health["healthy"] and health["evidenceDigest"] == drill.receipts[site]["evidenceDigest"],
                    "journal and partner receipt disagree")
        return {"mode": "flux-staging-loopback", "commit": drill.commit, "staging": drill.receipts,
                "audit": drill.waves.audit(), "productionTouched": False, "qa": "simulated",
                "registry": "simulated", "approval": "test keys", "traffic": "local TLS containers",
                "orphan": "refused", "partial": "refused", "peerReceipt": "retained", "preprod": "eligible"}


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cache", type=Path, required=True)
    args = parser.parse_args()
    users = [*USERS, READER, *("lab-" + name for name in PINS)]
    with tempfile.TemporaryDirectory() as tmp, lab(args.cache, live=True) as tools, ExitStack() as stack:
        folder = Path(tmp)
        repo = Repository(folder / "review.git", tools)
        servers = {}
        for site in SITES:
            api = stack.enter_context(control_plane(users))
            install_route(api, tools.root / "envoy.yaml")
            prepare(api, tools)
            servers[site] = api
        with FluxStaging(folder / "proof", servers, repo) as drill:
            report = exercise(drill, folder)
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
