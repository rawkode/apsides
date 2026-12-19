# Reactive adapter lab

Run the [twelve locked decisions](../README.md) against disposable HTTPS services on IPv4
loopback. This lab exercises the [roadmap scenarios](../../../docs/ROADMAP.md)
with real TLS, HTTP requests, signed fixture records, isolated workers and SQLite transactions.
Everything runs under a single local test owner. No external registry, cluster, database, repository,
ticket system or production credential is required.

## Run from the repository root

For the full comparison run `cuenv task fleetTest`. It writes an unsigned report under
`work/fleet-evidence/contracts-*/https.json`. The [Rust driver](../../../crates/cli/tests/reactive_api.rs)
compiles the program once, checks the IR file digest and verifies each handler bundle. For
each worker decision, it verifies the event ID against the handler name and input. It then
feeds the same synthetic event to the production V8 engine with
the declared watchdog and memory limits. It compares the output before the adapter can act.
For both malformed checkout inputs the engine must report the expected validation error
and write nothing. The report's `engine.compared` includes those two rejections.
The [acceptance check](../../../scripts/fleet_replay.py) verifies case names and order,
command hashes, refusals, observed results and coverage of all 12 handlers. The pipe is
private to the test owner. Workers never get the pipe, the HTTPS client or its credentials.

### Standalone Deno replay

To inspect the services separately, run the following commands without the Rust comparison.
This mode omits the `engine` field.

Use a trusted checkout and the [local compiler prerequisites](../../../README.md#local-compiler).
The recorded run used Deno 2.9.5, OpenSSL 3 and jq. The runner needs permission to bind random
ports on `127.0.0.1`. The driver reads one private build directory and the worker entry point.
Keep the ephemeral key inside that private directory. Never supply a real certificate or a build
from an untrusted contributor.

```sh
cuenv task install
cuenv task build
set -eu
umask 077
LAB=$(mktemp -d)
printf '%s\n' "$LAB"
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc -days 1 \
  -subj '/CN=reactive-loopback.invalid' -addext 'subjectAltName=IP:127.0.0.1' \
  -addext 'basicConstraints=critical,CA:FALSE' \
  -keyout "$LAB/loopback.key" -out "$LAB/loopback.crt"
target/debug/aps compile --source examples/reactive/program.tsx --output "$LAB/compiled"
deno run --config examples/reactive/deno.json --no-lock --no-prompt --cached-only \
  --unstable-worker-options --allow-net=127.0.0.1 \
  --allow-read="$LAB,examples/reactive/adapters/handler.worker.ts" \
  examples/reactive/adapters/main.ts "$LAB" > "$LAB/report.json"
jq -e '
  .mode == "loopback-only" and .verified == 12 and
  .vectors == 8 and .steps == 133 and .denied == 39 and
  (.traces.routing | all(.observed.failedInFlight == 8 and .observed.observedGreenPer100[-1] == 0)) and
  .exercises.recoveryDeadline.epoch == 1 and
  .exercises.recoveryDeadline.assessments[-1].decision == "hold" and
  .exercises.incidents.freezes == 1 and
  .exercises.workflow.replaced.cleanups == 0
' "$LAB/report.json"
```

The driver closes every listener before printing one JSON report. A failed assertion exits
nonzero. Inspect `jq '.traces,.exercises' "$LAB/report.json"` for each observation. Keep only
the report as test evidence and dispose of the private temporary directory after review. The
`irSha256` field hashes the bytes of `compiled/ir.json` as written. The CLI calculates its
own canonical `irDigest`. The report is unsigned test output and confers no authority.

Run the offline checks separately. The [Rust test](../../../crates/cli/tests/reactive.rs)
exercises the production V8 engine. The [partner models](../partners/README.md) provide additional
fault schedules without listeners. The [durable inbox](../../../crates/fleet/INBOX.md) has separate
admission, receipt and recovery tests.

```sh
deno check --config examples/reactive/deno.json --no-lock examples/reactive/adapters/*.ts
deno lint --config examples/reactive/deno.json examples/reactive/adapters/
deno test --config examples/reactive/deno.json --no-lock examples/reactive/
cargo test --locked -p cli --test reactive
```

## What runs where

```text
program.tsx + source lock ── aps compile ──► IR + 12 bundles
                                                │
trusted fixture owner ── one observation ──► fresh worker
                                                │
local policy check ◄───────────────── one declared output map
        │
purpose-specific owner ── HTTPS ──► local service ──► read-back
        │
        └── assertions + trace outcomes ──► JSON report
```

- [The driver](main.ts) checks all fixture results, replays the three vector files, then runs
  the remaining exercises. [The lab](lab.ts) verifies the domain, binding, namespace, sole
  rollout, source lock, grants, limits and bundle hashes before running code. These are local
  consistency checks. Independent artifact authentication still belongs to protected CI.
- Each [worker](handler.worker.ts) receives one compiled module and one observation. It has no
  Deno permissions, writes only its declared result, and is terminated after the invocation.
  The lab checks that result against the source policy and uses the compiled output. Its
  three-second worker watchdog includes startup. Production heap and time limits are tested
  by the Rust runtime.
- Each listener uses a separate random bearer, a fixed local origin and an ephemeral TLS leaf.
  The client disallows redirects. The driver checks that untrusted TLS fails, missing credentials
  receive 403 and a write to a read-only service receives 405. Neither URLs nor credentials
  enter the handler. No owner accepts a handler-supplied command, SQL script or network target.
- [Replay](replay.ts) imports the same [snapshot](../../../verification/traces/snapshot.json),
  [routing](../../../verification/traces/routing.json) and
  [failover](../../../verification/traces/failover.json) command lists used by verification.
  A command prefixed with `!` must be refused without changing the adapter's logical state.
  Every vector starts with a fresh owner. The report includes the SHA-256 of the JSON encoding of
  each command array. This checks specific traces and does not establish equivalence for every
  possible interleaving.

## Recorded local run

All 12 bundles ran in 113 worker invocations. The lab counted 2,328 authenticated HTTPS requests,
including gateway forwarding, across eight traces and the separate exercises. Of 133 trace
commands, 39 were expected refusals. The service clocks use the historical timestamps in the
[fixtures](../fixtures.json). A 503 after a local commit deliberately represents an uncertain
acknowledgement. The receiver's independent read-back distinguishes a commit from a failed write.

| Scenario | Owner and evidence | Recovery boundary |
| --- | --- | --- |
| [1 · Configuration](snapshot.ts) | Local rollout model made two output checkpoints and one effective change. The storefront served the normalized flags. | A relist after restart produced no extra change. Invalid flags and replacement identities blocked writes. Kubernetes rollout and admission require a cluster run. |
| [2 · SLO](snapshot.ts) | Advisory dry run allowed fresh evidence and refused expired, burning and mismatched observations. | A stopped feed cannot extend the last approval. Refresh the release-bound observation. |
| [3 · Supply chain](delivery.ts) | Registry signed a summary with a per-run Ed25519 key. Corruption, revocation after review and expiry blocked proposals. | Obtain current signed evidence. This signature covers a synthetic summary. |
| [4 · Promotion](delivery.ts) | The local owner probed QA and both staging identities. SQLite recorded staging, pre-production and approved production proposals in order. | Partial staging, a wrong digest, a skipped wave and occurrence reuse failed. Read back each lost reply before replay. No deployment or Git write occurred. |
| [5 · Blue-green](routing.ts) | Local gateway measured 0, 100 and 0 green responses per 100 probes. The owner retained blue and refused rollback during backup failure. | The compiled policy selected rollback. Eight failing requests finished after route acknowledgement, then all 100 probes reached blue. |
| [6 · Canary](routing.ts) | The gateway measured 0, 5, 25, 50, 100 and 0 green responses per 100. Each revision required acknowledgement and a matching probe. | Expired evidence blocked advancement. Abort also overlapped eight requests and required a fresh all-blue probe. Dwell time and rate windows are synthetic. |
| [7 · Previews](operations.ts) | A restricted PR owner routed two distinct backends. Relisting removed a missed close. | A fork, stale close and replacement UID were refused. The peer route stayed available. Namespaces and platform policy are separate concerns. |
| [8 · Capacity](operations.ts) | The sole local owner changed an active listener pool from two to five and back to two. Five passed readiness before peak after a missed tick. | HPA mode blocked mutation. Retired listeners returned 410. This exercises the policy outside Git and Kubernetes. |
| [9 · Incident](recovery.ts) | A local SQLite sink recorded one case and one separately approved freeze despite two uncertain acknowledgements. | Verify the active release and read back each receipt. A release mismatch blocked the freeze. |
| [10 · Migration](recovery.ts) | SQLite restored sample rows in scratch at versions 7 and 8. Serialized expansion and contraction recorded checksums for 8 and 9 and preserved both orders. | A busy writer, unreadable ledger, active legacy reader and missing destructive approval stopped progress. An ambiguous outcome needs operator inspection. |
| [11 · Regional failover](failover.ts) | Research only. Two disposable journals simulated partition, fencing, drain, replication and failback to epoch 3. Refreshing a 60-second proof advanced elapsed time from 30 to 90 seconds. | With 120 seconds needed for recovery, an assessment at 180 seconds became unusable at 181. Reassessment at 181 and 330 held the original primary fenced at epoch 1. A stale writer failed after each successful transfer. |
| [12 · Workflow](workflow.ts) | Research only. A verified HMAC fixture started two fixed, overlapping jobs. Fresh workers recovered the test receipt while the scan was active. | A successful join needed one attempt per job. Three failed scans caused one cleanup for known ownership or manual review with zero cleanup for a replacement. |

The SQLite stores are in memory. The driver exercises worker replacement and uncertain replies
while the owning services survive. Host crashes, durable replay, real provider authorization,
database-specific restore, regional consensus and production workflow execution remain outside
this lab. An accepted occurrence must still pass through its protected inbox, receive an
independently authorized operation and produce a durable matching receipt. Keep regional transfer
and workflow execution isolated pending a separate design and threat review.
