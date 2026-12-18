# Shared profile publication and writer admission

Run **one protected journal for the entire canonical cluster profile**, including every preview. The journal serializes signed decisions and records pending operations. A separate checkpoint service witnesses each transition. Enforcement at the source, proxy, API and admission webhook is essential. A successful read cannot make a later API mutation atomic.

## Provisioning

Use an absolute local path on storage supporting SQLite WAL and full synchronization. Keep the journal, its `.clock` database and their WAL and shared-memory files under platform control. All callers must use the same files. Give the admission process read-only access to the main journal and the access needed to advance the dedicated clock. Pre-provision permissions for the WAL files. Keep the independent checkpoint file on a separate protected path that none of those processes can modify or roll back. Protect every parent directory, the time source, the cluster mapping and policy outside the application checkout.

The strict JSON [policy and command types](src/fence.rs) use camelCase. Provide a unique `instance`, `clusterBinding`, initial [cluster pins](src/profile.rs) in `cluster`, `maxTargets` from 1 through 128, and an absolute `checkpointPath`. Retired names count toward the bound. Each of the ten roles needs a distinct base64 Ed25519 public key.

| Key | Signed operations or evidence |
|---|---|
| `cluster.publisherKey` | Canonical snapshots and namespace projections |
| `checkpointKey` | Independent current head |
| `membershipKey` | Enroll or retire a specific lifecycle |
| `observerKey` | Refresh or suspend cluster evidence, verify a projection or report replacement |
| `reviewKey` | Approve a plan, binding and increasing generation |
| `activationKey` | Reserve a new activation |
| `writerKey` | Reserve a conditional write for the active generation |
| `publisherKey` | Freeze and publish exactly one stable change |
| `drainKey` | Verify predecessor quiescence, individual completion, cohort drain and retirement |
| `recoveryKey` | Pause, resume and attest delayed checkpoint recovery |

Use fresh keys in tests. Keep private keys off the CLI host except in a protected signer. Initialize once with both database paths absent. An open failure is a stop condition.

```sh
aps fleet fence --policy policy.json --database /var/lib/apsides/profile.db --initialize
printf '%s\n' '{"command":"status"}' > status.json
aps fleet fence --policy policy.json --database /var/lib/apsides/profile.db --command status.json
aps fleet fence --policy policy.json --database /var/lib/apsides/profile.db --command proposal.json
```

## Witness each transition

1. Independently compute `Witness::genesis(&policy)`. Confirm its head equals initialization output. Persist the witness under independent monotonic storage and sign that head. Never bootstrap trust from a status response.
2. Sign a `Checkpoint { head, issued_at, expires_at }` under `CHECKPOINT_PURPOSE`. Write the signed envelope to a private temporary file, sync it, atomically replace the protected checkpoint file and sync the directory. Renew the same head while idle. Checkpoints and commands use Unix seconds with `issuedAt <= now < expiresAt` and a maximum lifetime of 90 seconds.
3. Require an anchored status. Prepare `{"command":"apply","request":{"payload":{"expected":HEAD,"issuedAt":T,"expiresAt":END,"operation":OP},"signature":"..."}}`. The operation contains an `action` tag. Sign canonical bytes of `[COMMAND_PURPOSE,payload]` with that action's role. Archive signed proposals, evidence and receipts independently before relying on them. Use `fleet::decode` for strict inputs and `compiler_core::digest` for canonical SHA-256 commitments.
4. Submit and compare the result with the previous head. One transaction wins for each expected head. Its new head initially has `anchored=false`. No new admission or command can proceed until the new checkpoint arrives.
5. On the independent signer, run `witness.confirm(&policy, &signed_request, &reply.head, reply.accepted_at, trusted_now)`. Compare-and-swap the returned witness against the prior durable head and retain the corresponding evidence. Only then sign its checkpoint as in step 2. If a competing proposal won, review the new state before issuing a fresh command.

A status read exposes the current state for diagnosis, including when the checkpoint is missing or divergent. The local databases hold bounded state and a head commitment. The operator must retain the ordered signed requests externally for audit and recovery.

## Enroll and activate

- Submit `refresh` with a signed current snapshot. Enroll each `target` with `member` containing lifecycle, namespace, namespace UID, projection UID, domain and optional preview expiry `validUntil`. The protected catalog must independently match the deployment. Read back the live namespace and named projection, then submit `project` with `target`, `namespaceUid`, `objectUid` and the signed `projection`. Refresh telemetry independently of release approval. Hold on source drift with `suspend` and report replacement with `replace` for the exact lifecycle.
- For the protected fleet CLI, derive the reviewed plan from the wave ticket and resolved binding as shown below. Sign `approve` with the target and plan. Each approval must raise the generation. Even rollback requires a new review.
- Sign `reserve` with the target, kind `activation`, exact plan and operation digest. Read the permit ID from `targets[target].pending.id` after witnessing the request. The ID is the digest of the complete signed reservation.
- Before a successor can use its permit, fence every old writer, drain all outstanding proxy and upstream API requests, and verify termination of the predecessor. An independent verifier signs `quiesce` with `target`, `permitId` and `proof`. Keep that fence in place. This is a prerequisite for the protected deploy invocation. Repeat the deployment protocol's drain checks during transition. A fresh permit for a first activation has no journal predecessor. The operator must still establish that no unmanaged writer exists.

```rust
let plan = fleet::fence::Plan {
    generation: ticket.subject.revision,
    plan_digest: compiler_core::digest(&ticket.subject)?,
    binding_digest: compiler_core::digest(&binding)?,
};
let operation_digest = compiler_core::digest(&("apsides.dev/fleet-activation/v1", &ticket))?;
```

The review revision advances even when an abandoned reservation consumed no physical allocation. The registry sequence in `ticket.subject.release.sequence` comes from independent read-back. Never treat the two counters as interchangeable.

Use `check_permit_live` for the exact reserved operation and `check_writer_live` for ordinary active-generation writes. An explicit `write` reservation blocks other work on the same target. The enforcement point must also verify the authenticated caller, actual namespace and source, current signed projection, approved operation and sink preconditions. Require UID and resourceVersion checks, conditional creates and sink idempotency as applicable. These admission reads do not consume a reservation.

The verifier signs `finish` with `target`, `permitId`, `applied` and `proof` only after decisive read-back and drain. Use `applied=false` only for verified absence. Expiry blocks admission and **never clears pending work**. An ambiguous operation remains blocked. Every drain proof carries the exact `bindingDigest`, an independently retained `evidenceDigest`, `fenced=true` and `inFlight=0`. The verifier is responsible for the truth, scope and freshness of that evidence.

## Publish a stable profile change

1. Sign `freeze` with `publication` containing a unique `id`, higher `nextRevision` and exact `nextDigest` over the next stable profile. The fixed cohort includes idle, expired and delayed previews. No membership change, ordinary write, new reservation or competing publication is admitted.
2. Fence all instances, including disconnected and unready ones. Resolve pending permits through the independent verifier. Require a signed `drain` for **every** enrolled target with `target`, `publicationId` and fresh `proof`. Include old requests already accepted by the API. A lease timeout, vanished pod or empty local queue cannot prove this.
3. Recheck `check_publication_live(&publication)` immediately before the publisher's UID- and resourceVersion-conditional canonical update. Restrict the source API to this protocol. Maintain the external barrier across the write and read-back. Verify the newly collected signed snapshot at epoch plus one and submit `publish` with `publicationId` and `snapshot`. Renew expired drain certificates and collect a fresh snapshot after the last drain. On ambiguous source completion, stay frozen and read back the exact intended change before deciding whether to retry.
4. After the new head is witnessed, each member still needs its new projection and a fresh, higher approved generation. Old signatures and delayed approvals cannot authorize writes under the new binding. A retired preview needs a signed `Retirement` from the drain verifier under `RETIREMENT_PURPOSE` matching head, target, lifecycle, deadlines and proof, plus membership approval of its `closeDigest`. Re-enroll only with a higher lifecycle and fresh namespace and projection UIDs.

## Recovery and evidence

- Compare the independent head before every restore. Preserve committed WAL content and the maximum observed clock independently. Never restore the protected checkpoint and clock from the same stale backup. Missing files, corrupt state, a changed policy, regressing clock and unmatched heads block work. Reconcile externally before any key or storage migration.
- A lost response may leave one unanchored successor. Recover the retained proposal and confirm the exact committed head against the prior witness. If the command expired first, obtain an independent recovery signature under `RECONCILIATION_PURPOSE` over `Reconciliation { candidate, accepted_at, evidence_digest, issued_at, expires_at }` after verifying durable audit evidence and live state. Call `witness.reconcile(&policy, &signed_request, &certificate, trusted_now)` and follow the same witness persistence and publication procedure. This cannot create another successor, renew a permit or settle an uncertain effect.
- With an anchored journal, `pause` records an incident and revokes drain evidence. After independent investigation, `resume` requires the same incident and a recovery evidence digest. Re-establish necessary drain proofs. The freeze and pending permits survive restart. If a protected source, predecessor or checkpoint cannot be verified, keep external writers fenced and escalate.
- Run `cargo test --offline -p fleet --test fence`. [The tests](tests/fence.rs) replay [the shared Quint traces](../../verification/traces/profile.json), refine activation into reservation and predecessor checks, and exercise SQLite concurrency, restart, expiry and restored state. Cluster reads, proxy drain and the independent signer are simulated. A real deployment still needs independently tested source CAS, admission coverage, witness custody and complete proxy drain.
