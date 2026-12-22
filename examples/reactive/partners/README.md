# Downstream acceptance simulations

These tests exercise the [twelve example policies](../README.md) against small, in-memory models
of the systems responsible for acting on each decision. Run from the repository root with Deno.

```sh
deno test --config examples/reactive/deno.json --no-lock examples/reactive/partners/
```

**Recorded local result** · 23 simulation tests passed. The full `examples/reactive/` suite
also includes 27 policy tests. No deployment, traffic, operations or production access is required.

Every model imports its actual [policy](../handlers/) and uses [captured observations](../fixtures.json).
The tests control time, identities, acknowledgements and failure ordering explicitly. The
[review helper](observations.ts) compares a frozen observation and decision with a fresh
recomputation and checks the deadline. The model assumes its local facts come from the trusted owner.
A real consumer needs authenticated evidence, an independent policy check, current authorization
and an audit trail. No test helper, credential or external action enters the controller bundle.

| Test source | Fault injected | Assertion |
| --- | --- | --- |
| [1–4 · Delivery](delivery.test.ts) | Equivalent edits, lagging replica, restart and malformed settings | A single effective change increments the simulated Deployment write count once. A revision checkpoint can advance independently. |
| [2–4 · Release gates](delivery.test.ts) | Collector stops, signature revoked, exception expires, branch or generation changes, partial staging, commit reply lost | Recheck evidence before merge. The Git owner records the approved waves in order and detects the previous commit before retry. |
| [5–6 · Routing](traffic.test.ts) | Acknowledgement arrives before traffic, wrong release or TLS failure, latency regression | Check actual modeled service identity after cutover. Require a second acknowledgement and probe for rollback. Canary checks 5%, 25%, 50% and 100% separately. |
| [7–8 · Operations](operations.test.ts) | Missing page from 101 PRs, missed close, replacement UID, reopen, fork, missed warmup and HPA handoff | Preserve unrelated objects. Reconcile only verified identities. Check readiness before demand and avoid writing delegated replicas. |
| [9–10 · Recovery](recovery.test.ts) | Lost case, freeze and database replies, unavailable ledger, restarted reader, conflicting checksum | Read back before retrying. Require an approved freeze, a matching scratch restore, serialized expansion and separate contraction approval. |
| [11–12 · Research](research.test.ts) | Partition, pending write, stale writer after failback, lost worker after one parallel result, unobservable job | Require storage fencing and drain. Resume from a branch checkpoint. Stop on ambiguity and compensate only known reversible work after exhausting retries. |

## Limits of the evidence

- The deployment model compares local fingerprints and simulated replica observations. Kubernetes
  server-side apply, actual admission, application-reported configuration and readiness require a
  separate cluster run. Gateway acknowledgement, TLS status and request counts are controlled inputs.
- A lost reply leaves a test object alive while its caller recovers. This exercises the read-back
  protocol. Process loss, storage durability, independent signatures and the actual occurrence inbox
  require their own tests. The migration model assumes atomic application and ledger update, with a
  tiny serialized dataset for scratch restore. A real database needs database-specific locking,
  migration and restore drills.
- Regional transfer assumes an exclusive, storage-enforced epoch check at commit. Workflow jobs are
  local promises and fixed checkpoints. Both scenarios remain research exercises. The tests issue no
  network requests and grant no authority to execute a handler's recommendation.
