# C6 · CI disappears after predecessor quiescence

Run from the checkout on Linux with Python 3.10+, OpenSSL 3 and the [fleet drill prerequisites](../drill/README.md). The tests inject an observer clock. The full drill uses 12-second activation permits, a temporary workspace and no scheduled jobs.

```sh
cargo build --locked -p cli --bin aps
python3 -B -m unittest discover -s examples/fleet/outage -v
python3 -B examples/fleet/outage/run.py
```

Use `--aps PATH` for another local build. A successful run prints JSON with two incidents and an anchored, replayed delivery audit. Any failed assertion exits nonzero.

1. Reserve a QA successor while a disposable controller holds a local writer lock. Wait for its exit, confirm exclusion and witness a signed quiescence proof via `aps fleet fence`.
2. Arm a separate one-shot observer against the two witnessed journal heads, ticket and permit. Kill only the blocked test worker with SIGKILL. Skip the next audit and recovery run. The observer independently reopens both journals and reports `missed-scheduled-audit` and `overdue-activation`. Workload health remains unknown.
3. Verify that the expired permit cannot deploy, the unresolved reservation persists and staging stays blocked. With the writer lock held, compare the registry generation, artifact digest, revision and next sequence against the original and exact successor. Stop on ambiguity. Reject a divergent signed observation, incomplete drain, expired drain authorization and wrong signer.
4. Settle the old work using separate signed fence and delivery evidence. Recheck both witnessed journals and sample the simulated QA profile again. Require the same resolved inputs, then obtain a fresh review, executor, ticket and permit before restoring the controller. Reject reuse of the previous invocation and a duplicate conditional write. Run `aps fleet audit-waves` against the signed checkpoint.

| Interruption | Required observation | Recovery |
|---|---|---|
| Before effect | Original state unchanged | Abandon the reservation and retain the unused allocation sequence. |
| After effect, before receipt | Exact successor | Reconcile with a signed receipt. Require fresh health before promotion and advance to the next allocation. |

The process exits, local locks, CLI signatures, SQLite journals, deadlines and replay checks are real. The controller, conditional file registry, probes and remote drain are test stand-ins. One harness controls the temporary signing keys and heartbeat. The observer runs separately on the same host. No external scheduler, paging system or independent key custody is exercised.

`aps fleet deploy` checks the real reservation and activation permit. A deliberately empty identity policy stops live requests before token exchange. This exercises expired deployment authority without a provider token, cluster or workload deployment. Production recovery also needs independently protected monitoring, fresh scoped credentials and proof covering every writer and outstanding API call. A local process exit or elapsed deadline alone cannot establish remote drain.
