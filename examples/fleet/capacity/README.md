# Projection capacity drill

This is a local operations gate for the fleet CLI and a separate snapshot observer.
It exercises the Kubernetes API with real signed profiles and target-specific
production-mode builds. The generated application controllers do not run here.

Use Linux, Python 3.10+, OpenSSL 3, the repository's Rust and Bun build dependencies,
Kubernetes v1.34.3 (`kube-apiserver` and `kubectl`) and etcd v3.6.5 on PATH.
Allow loopback sockets. No current kubeconfig, external cluster, OIDC provider or
application credentials are used. From the repository root run

```sh
cargo build --locked -p cli
python3 -m unittest discover -s examples/fleet/capacity -v
mkdir -p work
python3 examples/fleet/capacity/run.py --aps target/debug/aps > work/capacity.json
```

Check the exit code and `passed`. Preserve stdout and diagnostics together.
An interrupted run, failed sample or breached limit blocks qualification.
Each run uses temporary CA material, synthetic identities and isolated API state.
The output records source, lock, budget and CLI hashes plus per-domain decisions
and timings. It excludes token contents, watch bodies and command output. Keep
generated evidence outside version control.

## Fixed experiment

[budget.json](budget.json) defines the local profile and thresholds. Select the
budget before measuring. Change it only as a newly reviewed profile and repeat
the whole matrix. For each of 1, 4 and 8 preview domains the harness starts a fresh
[loopback API and etcd](../lab/control_plane.py), enrolls one protected profile
and creates a projection in each namespace. Actual domain UIDs and the pinned
source enter the Rust resolver. Two parallel workers compile the shop program.
Two workers also bound each publication and verification batch.

1. Apply profile admission and least-privilege roles. Each observer can list
   and watch only the named ConfigMap in its namespace. Broad list and watch
   must fail. Measure existing ConfigMap watches before opening test streams.
2. Run five synchronized subscription cycles. In each one a new child process
   starts a named LIST and WATCH per domain. Use the list's opaque
   resourceVersion to avoid a read gap. Require the API gauge to increase by
   the domain count and return to baseline after disconnection.
3. Change telemetry without changing stable configuration. Require the Rust
   verifier to reject a stale projection, then refresh all projections with
   `aps fleet project`. Use events only to enqueue checks. Every accepted
   observation requires `aps fleet verify` against the live source and exact
   destination UID and version. Drain the whole batch before the next cycle.
4. During cycle two, send a peer verifier to a reserved, non-listening loopback
   port using a separate synthetic binding and unusable test token. Limit that
   lane to three attempts with one-second timeouts and 100/200 ms backoff.
   Require refusal and a held result while the healthy lane finishes independently.
5. Kill the observer with all watches open during cycle four. Publish the update
   during the outage. After at least 100 ms, restart, relist and verify the
   missed revision on every domain before resuming. At convergence, repeat
   verification and require no new API writes.

## Reading the evidence

- **API** uses kube-apiserver counters for core Namespace and ConfigMap traffic
  from initial publication through final replay, excluding setup and metrics
  scrapes. Independent background traffic can count. Watch gauges subtract the
  initial baseline. A changing baseline or missing metric fails the sample.
- **Latency** uses monotonic clocks. Queue delay starts at the observer's event
  or relist and ends when a worker takes the item. It includes time waiting for
  the rest of the batch. Lag includes the source change, stale-read check,
  publication and subsequent verification. Recovery runs from interruption
  through verification of every missed update. P95 uses nearest rank. With
  few samples these values describe this run only.
- **CPU and RSS** use Linux process accounting. Client CPU includes capture,
  resolution, builds and verification, including waited-for child processes.
  API CPU covers the publication window. Both are divided by domain count.
  Harness and largest waited child RSS are individual high-water marks across
  the sample. Observer RSS is sampled at message delivery and API RSS at
  barriers. These are separate process measurements. There is no aggregate
  pod-memory or etcd budget.

## Local measurements

One Linux x86-64 sample per size with a shared four-CPU quota, 16 GiB memory
limit, Python 3.12.14, the earlier compiler and a development-profile CLI. The budget
was committed at `0422a49`. The CLI SHA-256 was
`676de2c12c3f6b00dfa613a773a238c93a04378b83b2ec1e05ca6568dfcf3d11`.
All three sizes passed. Times below are rounded to the nearest millisecond.

| Measure | 1 domain | 4 domains | 8 domains | Limit |
|---|---:|---:|---:|---:|
| Slowest target build (ms) | 2,805 | 3,546 | 3,418 | 30,000 |
| Whole build batch including capture and resolution (ms) | 2,879 | 6,870 | 11,581 | informational |
| Queue p95 / maximum (ms) | 38 / 38 | 140 / 141 | 437 / 522 | 12,000 max |
| Lag p95 / maximum (ms) | 537 / 537 | 663 / 663 | 888 / 954 | 18,000 max |
| Slowest reconnect (ms) | 257 | 203 | 491 | 12,000 |
| Kill through missed update verification (ms) | 537 | 664 | 955 | 25,000 |
| Healthy batch during peer outage (ms) | 65 | 172 | 288 | 15,000 |
| Peer retries including backoff (ms) | 325 | 329 | 331 | 4,500 |
| Peak active test watches | 1 | 4 | 8 | one per domain |
| LIST / WATCH counts | 5 / 5 | 20 / 20 | 40 / 40 | five each per domain |
| Core requests per domain | 140 | 110 | 105 | 180 |
| Mean core requests/s across the API | 43 | 110 | 131 | informational |
| Client CPU seconds per domain | 5.11 | 4.65 | 4.12 | 20 |
| API CPU seconds per domain | 0.88 | 0.34 | 0.32 | 20 |
| Harness / observer RSS (MiB) | 26.5 / 26.5 | 26.7 / 26.7 | 26.9 / 26.9 | 256 each |
| Largest child RSS (MiB) | 315 | 316 | 317 | 1,024 |
| API sampled peak RSS (MiB) | 314 | 325 | 290 | 768 |

Each batch held one queue entry per domain. Each size rejected all five stale
reads, recovered every domain by relisting and recorded zero core HTTP errors
or replay writes during measurement. All three intentionally failed requests
to the unavailable peer were outside the healthy server's counters.

## Response to a failed gate

Stop adding domains and hold dependent promotions. Identify the affected domain
and sample from the redacted trace. Check API saturation, queue age, observer
progress and the last accepted source and projection UIDs. Keep the retry cap.
On interruption, relist by exact name, check the protected enrollment and
reverify against the live source before resuming. A changed identity requires
fresh enrollment. For application rollback, reapprove the last known good
inputs at a new generation through the normal deployment path. Never restore
authority by replaying an old receipt.

This short, synchronized drill establishes no sustained throughput target.
The observer is a separate Python client. Measurements exclude production
controller reconciliation, the runtime proxy, full image builds, process-tree
aggregate memory, scheduling, network loss beyond local refusal, Kubernetes
watch-cache compaction and cross-cluster promotion. The peer test checks
verifier refusal and a local hold. It cannot establish external workflow
behavior. Repeat with full deployments, real service requests, independently
enforced identity, broader faults and an agreed soak duration before adopting
production limits.
