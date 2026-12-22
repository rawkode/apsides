# Reactive decisions on a Kubernetes API

This test connects the [locked shop handlers](../program.tsx) to a disposable
Kubernetes v1.34.3 API and etcd. It checks the production V8 bundles, actual
admission, server-side apply, authorization and stored state. No Pods run.
Health, route-controller status, incident evidence, clock and approvals are
explicit test fixtures. No change reaches a real deployment environment.

## Run

Use Linux, Git, the repository's compiler prerequisites, Python 3.12+, PyYAML 6,
OpenSSL 3, kube-apiserver v1.34.3 and etcd v3.6.5. Allow IPv4 loopback sockets.
Prepare the existing [compatibility cache](../../../compatibility/README.md)
once. This uses the SHA-256 pinned `envoy.yaml` and offline cache including
Flux, kubectl, Podinfo and Helm. For a new
cache the following preparation downloads the public fixtures.

```sh
export APSIDES_COMPAT_CACHE="$PWD/work/compatibility-cache"
python3 compatibility/fetch.py --cache "$APSIDES_COMPAT_CACHE" --live
```

With an existing cache, set the variable and skip the fetch. From the repository
root run

```sh
cargo test --locked -p cli --test reactive_api locked_bundles_reach_the_kubernetes_api -- --ignored --exact --nocapture
```

The [Rust integration test](../../../crates/cli/tests/reactive_api.rs) compiles
the source, validates the IR and verifies each bundle against its digest. It
executes the embedded JavaScript with the same V8 watchdog and declared limits
used by the runtime. Handlers receive only the trigger and observed ConfigMap
data. They have a single output grant and no network resolver. Their buffered
result is returned only on success.

The [API driver](reactive_lab.py) runs in a separate process with an empty temporary home.
It selects only the HTTPRoute CRD from the pinned Envoy Gateway 1.8.1 manifest,
which contains Gateway API 1.5.1. It installs neither Envoy nor an ingress
controller. The test owner creates the initial objects before granting
named privileges. It also injects faults and synthetic monitor updates. The
private [control plane](../../fleet/lab/control_plane.py) uses disposable
identities without consulting a kubeconfig.

## Evidence and ownership

- [The object adapter](objects.py) retains each enrolled UID and opaque
  resourceVersion. The Rust platform helper builds strict, conditional
  server-side apply payloads with force disabled. The writer submits a
  server dry run, confirms the original is unchanged and checks the decision
  again before applying. A separate reader compares admitted and stored data
  and checks the field manager. Losing a reply requires independent read-back.
  An unverified replacement, competing field manager or stale version stops
  the operation.
- All twelve [fixture decisions](../fixtures.json) are written to their
  individual `<id>-result` ConfigMaps, compared with the expected data and
  replayed without a second write. The output checkpoint binds the input
  revision. Receivers also check the pinned input and output UIDs, complete
  data, sequence, subject, policy and evidence window for advisory effects.
- The configuration path uses `compiler_core::evaluate_rollout` on the live
  `config-result` data and applies the resulting Pod-template annotation to
  the compiled Deployment. A distinct normalized edit changes one generation.
  Identical replay and an equivalent spelling leave the Deployment's
  resourceVersion unchanged.
- [Routing](effects.py) switches a Service selector to green and back to blue.
  Withdrawing reader RBAC after preview blocks cutover. An unavailable blue
  reference blocks rollback and recovery requires a fresh smoke test.
- The canary monitor records the HTTPRoute UID, generation, acknowledged
  resourceVersion, Service and Deployment revisions alongside each input and
  output pair. The synthetic clock starts each dwell on confirmed
  `Accepted` and `ResolvedRefs` status. An advance proposed before the
  25 percent acknowledgement stays invalid after acknowledgement. At every
  weight the test denies a 299-second sample and a false 300-second claim,
  even if retried later. Only a new 300-second observation allows progression
  or completion. At 5, 25, 50 and 100 percent a latency regression allows
  immediate abort to verified blue. If blue is unavailable the route stays
  unchanged and recovery requires fresh analysis. Separate named HTTPRoutes
  exercise the intermediate abort branches. The monitor, clock and traffic
  samples are fixtures. No traffic, DNS or TLS behavior is measured.
- [Delivery](delivery.py) holds pre-production on revoked provenance, stale US
  staging health or evidence expiring after dry run. The fixture approver
  verifies each predecessor's readiness, UID, generation and resourceVersion
  before issuing a grant on a later clock tick. The grant binds the exact
  input and output versions for the request, metrics and provenance.
  Changing pre-production status during dry run, refreshing metrics or
  revoking and restoring provenance independently invalidates production
  approval, even with an unchanged request. Neither delivery role can alter
  staging or peer evidence.
  A high-burn observation and incident create a freeze. Only a separate
  rollback grant permits returning to the reviewed stable image at a new
  generation. A fixed-size test Deployment scales from two replicas to five.
  A subsequently observed HPA blocks another change.
- Preview, migration, regional failover and workflow results stay advisory.
  See the [isolated preview lab](../../fleet/previews/README.md) for real
  namespace lifecycle tests and the [adapter lab](../adapters/README.md) for
  separate simulated services. This test sends no pages, changes no databases
  and triggers no external jobs.

## From a signed occurrence to a single Git promotion

[The occurrence adapter](promotion.py) starts a fresh `aps fleet inbox` process
per command. A temporary publisher signs a Podinfo request. The API stores the
exact authenticated data and the locked promotion handler proposes pre-production.
The inbox rejects an edited destination. It records the uncertain ticket before
the owner sees it. A simulated admission change to an unused approval field
is rejected before V8 runs, even if the policy would return the same result.
Replaying the event cannot advance the next wave.

[The Git owner](git_owner.py) uses an isolated bare repository with no remote.
It derives a pre-production overlay from the pinned upstream Flux staging
example. The owner pins the chart, Podinfo image and hostname and disables
Redis for this exercise. It compares Kustomize output and Helm runtime objects.
The approval digest includes the exclusion of randomized Helm test hooks.
The [compatibility suite](../../../compatibility/README.md) records the
unstable full render separately.

A second domain advances staging and a shared replica count on the same
branch. The stale ref update fails. An overlapping patch is held. Rerendering
the winning base changes the plan and requires a fresh fixture approval.
One local Git transaction checks the old head, installs the new commit and
creates a unique receipt ref. The owner checks time again after the last
namespace read. Advancing the clock to expiry or moving it backwards during
that read leaves both refs unchanged. Git cannot enforce an external deadline
atomically once the local operation is submitted. The harness discards the success response,
reopens the uncertain inbox, verifies the commit, parent, paths and rendered
objects, then settles it with an independent receipt key. It rejects a
different ticket, a receipt from the ingress signer and repeated settlement.
No status query authorizes redispatch.

The test controls all keys and the exact approval commitment. Production
needs an independent approver, protected refs, retained owner evidence and
access controls. A Git receipt confirms the change to desired state. A
separate [Flux drill](../../../compatibility/flux_local/README.md) runs the
three real reconcilers against a copy of the reviewed Git change. Use
`cuenv task fleetFluxTest` to require current config and chart digests,
a prune, a field conflict, repair after restart and rollback. This API-only
test leaves application health for the cluster suite.

For Argo CD, use the [private guestbook drill](../../../compatibility/argo_local/README.md)
on an isolated Linux runner that permits unprivileged network namespaces.
`cuenv task fleetArgoTest` exercises the capacity handler, then runs
the partner's repository server and application controller through a
missing-values rejection, promotion, prune and automatic drift repair.
A separate status writer simulates Pod readiness.

## Blue-green and canary probes with real application responses

Use the [traffic prerequisites and pinned images](../../fleet/traffic/README.md)
and run `cuenv task fleetTrafficTest`. The API-only command above never starts
a container. The separate [routing exercise](routed.py) binds one non-root
Podinfo and one unprivileged Nginx instance to random loopback ports. The
[HTTP client](requests_lab.py) verifies the selected response on every
request. It checks Podinfo's version, message and replica identity, or the
Nginx welcome page and specific 404 body. It limits each response and
window and reports p95 latency in microseconds. The TypeScript policy gets
upper bounds from a 10 ms histogram.

A reader samples the stored Service selector throughout each conditional
cutover and confirms both backends answer. The test mirrors 1,000 requests
per backend before each switch. On a deliberate regression, 20 of the 1,000
candidate requests return HTTP 404 and the handler recommends blue again.
The canary client reads acknowledged HTTPRoute weights and sends 20,000
requests at 5% and 4,000 at 25%, then 2,000 at 50%. At 100% it takes a
separate 1,000-request stable reference. Healthy full traffic completes the
rollout. A subsequent failing window drives a return to 0% candidate traffic.
The owner checks the acknowledged zero weight and enrolled backend revisions
before and after sampling. It discards two 1,000-request windows interrupted
by a refreshed route acknowledgement or a change in blue health. Only the
fresh, uninterrupted 1,000 requests may confirm recovery, all on blue with
no errors.

These are real loopback requests routed by the lab client. The status writer,
300-second clock advances and Gateway acknowledgement are simulated.
This exercise measures neither production performance nor Kubernetes
networking. Gateway implementation, DNS, certificates and real dwell time
require a separate cluster run. The [staging drill](../../fleet/traffic/README.md)
exercises TLS with a local test CA.

## Local result and recovery

The API run completed 70 watchdog invocations. All twelve initial results and
their replays matched. It recorded three configuration checkpoints, one
effective change after initialization, two selector changes and route weights
of 5, 25, 50, 100 and 0 percent. The pre-production fixture changed once.
Production moved to generation 2 and rollback to generation 3. One incident
freeze persisted. The API refused stale resourceVersion, conflicting field
ownership and a mismatched UID even with a fresh resourceVersion.

For a failed check, hold its dependent action. Re-establish read access,
verify the original bindings, re-read source and effect state and acquire
fresh evidence and approval before retry. Treat ambiguous outcomes as pending
until the actual owner confirms completion or absence and drain. Never force
field ownership or adopt a new UID during recovery.

This is an isolated integration harness. The test substitutes its own authority
and output adapter for a running controller, activation journal and runtime
proxy. Its fixture approvals, health samples and read-back checks cannot
replace protected signed evidence, durable inbox settlement, exclusive writer
fencing, Pod readiness or externally measured service identity and traffic.
