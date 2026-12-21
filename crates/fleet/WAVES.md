# Deployment waves

A protected coordinator authorizes one delivery graph. The reviewed application source and same immutable image advance through QA, **both** staging clusters, pre-production and production. Per-target IR, routes and credentials differ. Each preview has its own lifecycle, deadline and candidate. A preview never satisfies a promotion edge.

## Run a drill

```sh
cuenv task build
cuenv task install
python3 examples/fleet/drill/fixture.py --output work/delivery-01
cd work/delivery-01/delivery
aps="$OLDPWD/target/debug/aps"
"$aps" fleet waves --policy "$PWD/policy.json" --database "$PWD/state.db"
"$aps" fleet propose-checkpoint --policy "$PWD/policy.json" --database "$PWD/state.db"
"$aps" fleet audit-waves --policy "$PWD/policy.json" --database "$PWD/state.db"
```

Use a fresh output directory. The test checkpoint expires after 85 seconds. After expiration the audit command must refuse to report a current, witnessed head. The retained history is still available to `propose-checkpoint`. The [drill](../../examples/fleet/drill/README.md) uses synthetic registry effects and brings signing roles together for testing. It cannot be used as a production witness.

## Set up independent authority

The protected [policy and messages](src/waves.rs) use strict camelCase JSON. Keep the policy outside the application checkout. Give it the fleet ID, application, repository, complete independent target enrollments, maximum parallelism, health lifetime and rollback retention window. Use separate Ed25519 keys for release review, production approval, observation, recovery, [rollback custody](RETENTION.md) and the independent checkpoint. Set `retentionKey` independently from every cluster publisher. Sign the canonical purpose-separated payloads in [signature.rs](src/signature.rs). Clocks are Unix seconds. Never store a private key, ID token or API bearer in the ledger or logs.

1. Use `aps fleet waves --initialize --database ABSOLUTE_PATH --policy POLICY` once on private, local storage supporting SQLite WAL, locking and synchronous durability. Preserve the database, WAL, clock and checkpoint authority across runner replacement. Restrict direct database access and the ability to submit unsigned starts to the trusted coordinator. Never put the journal on shared network storage.
2. Keep an independent append-only log of intended commands, trusted acceptance intervals, last signed head and backups. For genesis the expected parent is the fleet ID, sequence 0 and canonical digest of the pair `["delivery-v1", policy]`. Expect command `{"command":"status"}`, sequence 0 and acceptance time 0. Subsequent changes advance by one.
3. Submit each operation with `--command FILE`. A successful mutation returns an **unwitnessed** head. Before signing, run `aps fleet propose-checkpoint` against a consistent copy in the independent trust domain. It verifies the entire signature and state history. Compare its parent, sequence, command digest, acceptance time and head to independently retained intent. Require exact equality, a fresh command and a successful compare-and-swap of the witness store. A new witness must never trust a database head merely because it replays.
4. Only after the independent commit, sign `{head, issuedAt, expiresAt}` under `apsides.dev/delivery-checkpoint/v1` for at most 300 seconds. Atomically replace the protected checkpoint file. Renew only the last independently confirmed head. A crash between commit and checkpoint publication requires matching retained intent and proof, never a blind reset. Use `audit-waves` after restoration. Stop on rollback, divergence, an unreadable database or an unaccounted-for effect.
5. The [profile fence](FENCE.md) has separate keys, a separate monotonic witness and a separate checkpoint per physical cluster. Both gates must pass. Keep an out-of-band probe for stale checkpoints, runner death and pending execution. A healthy workload may continue serving while the delivery gate is held.

## Operate and recover

| Command | Caller and required evidence |
|---|---|
| `review` | Review signer. Freeze the full resolution and exact signed release, IR, surface, trust and policy digests. Read the current registry UID, generation and next sequence independently. Retain all inputs through the rollback window. An unchanged, unallocated target keeps its sequence across reviews. |
| `preview` | Read the requested subject for one target. This yields no permission. Review the graph and effective diff independently. |
| `approve` | Production approver. Sign the exact subject and `predecessorDigest`, the canonical digest of a JSON object mapping each required target ID to the accepted health payload from the witnessed head. New observations invalidate the old approval. |
| `start` | Coordinator. Supply the review revision, target and executor, e.g. `github-812-1`. A pending ticket consumes a parallel slot. The per-profile activation permit binds its nonce, subject and executor. Use the [protected workflow](../../examples/fleet/ci/README.md) only after independent authorization. |
| `complete` | Independent observer. Read the protected registry after activation and commit its exact generation, revision, release and evidence digest. Pin `serviceUid` from the applied Service inventory and live read-back. The executor's exit code is insufficient. |
| `observe` | Independent probe. Record increasing sample sequences, including failures. Confirm routed service identity, UID, DNS, TLS validity, effective inputs and candidate. A replaced Service invalidates the prior observation even when the hostname and certificate match. Record the replacement as newer evidence and hold until the reviewed identity is re-established or a fresh activation enrolls the new UID. Only targets in the current anchored `verified` set pass. The `eligible` set also applies graph and concurrency checks. |
| `abandon` | Independent recovery authority. Fence the executor, drain all in-flight writes and confirm absence of its effect. Bind the original ticket, observed generation and actual registry `observedNextSequence`. Re-review if the allocation changed. |
| `reconcile` | Independent recovery authority and observer. If a late success actually committed, supply both signed drain and receipt. A new review must use that generation as baseline. It does not provide healthy predecessor evidence. |

A lost response, expired permit or process exit leaves the ticket pending. Check the exact transition and native registry before deciding whether to resume. Never clear a pending writer, reissue an irreversible step or advance another wave on uncertainty. Supersession blocks the old ticket and waits for independent drain. Rollback uses retained inputs, a new review, a new allocation for each previously committed target and fresh evidence. Do not rewind any counter.

The [activation guard](../cli/src/commands/fleet/activation.rs) checks the live named source and projection, signed ticket and independent permit before each subordinate Kubernetes request. It rechecks evidence deadlines after blocking work. A command for another target moves the shared head, so a running activation sends nothing more until the witness signs that head. Each check waits up to 30 seconds, within the original deadline, then stops and leaves the ticket pending. Already-dispatched operations still require drain and read-back. Serve [Kubernetes admission](../../examples/fleet/platform/ADMISSION.md) for workload generation and stable publication enforcement. This deployment profile deliberately has no automated delete or emergency bypass.

## Diagnose without changing coordination state

Use [`aps fleet diagnose`](../../examples/fleet/README.md#diagnose-a-blocked-promotion) for a read-only comparison of fresh discovery evidence with the latest independently witnessed snapshot. Keep normal SQLite WAL and shared-memory access available for concurrent reads. It refuses stale checkpoints. When a write has yet to be witnessed, use the protected proposal and checkpoint procedure above. Status reports cannot replace an independent checkpoint or authorize recovery.
