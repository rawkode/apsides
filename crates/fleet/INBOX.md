# Durable occurrence bridge

Use one protected absolute SQLite path per tenant, domain, generation, source and subject. One outstanding occurrence per lane provides backpressure. A separate owner must authorize and execute any real operation. The inbox never runs a handler, contacts a service, performs a migration, sends a page or changes a release.

## Enroll a lane

Provision the private directory and protect the database, WAL, shared-memory file, clock and policy independently of application code. Never allow an untrusted caller to choose a path or policy. Below is an illustrative policy for the promotion fixture. Replace the key placeholders with three distinct base64-encoded 32-byte Ed25519 public keys.

```json
{
  "scope": {
    "tenant": "shop",
    "domain": "cart",
    "generation": 42,
    "scenario": "promotion",
    "subjectDigest": "sha256:9b87ad3dd9f431c733f19dfb278c7eb3dba9dca381942c79818bb42f1a566a83"
  },
  "firstSequence": 37,
  "receiptLimit": 32,
  "maxAttempts": 2,
  "ingressKey": "<publisher key>",
  "receiptKey": "<independent owner key>",
  "recoveryKey": "<operator key>"
}
```

```sh
aps fleet inbox --policy policy.json --database /var/lib/apsides/lane.db --initialize
aps fleet inbox --policy policy.json --database /var/lib/apsides/lane.db --command accept.json
```

Initialization requires an absent file. Ordinary opens require the same complete policy digest and supported schema. Pin the next authenticated sequence in the initial policy. The first sequence must be positive and within JavaScript's safe integer range. The receipt window holds 1–64 entries. The ordinary attempt budget is 1–8. Re-enrollment or key rotation requires an independently authorized migration of the cursor, pending state and receipts. Never recover by creating a blank database.

## Commands and signatures

Read the full input and decision shapes from [the reactive fixtures](../../examples/reactive/fixtures.json). Every field in their flat maps must be a string. The source is fixed for each scenario.

| Scenario | Source | Decision bound to the occurrence |
|---|---|---|
| promotion | release-inbox | Exact next wave, predecessor digests, tests, SLO and production approval |
| incident | alert-inbox | Case fingerprint, severity and fixed remediation advice |
| migration | migration-inbox | Phase, version, checksum, compatibility, ledger and recovery gates |
| workflow | webhook-inbox | Checkpoint, branch, join state, retry or compensation advice for simulation only |

Every signed value is `{"payload": T, "signature": "..."}`. Sign canonical JSON bytes of the array `[purpose, payload]` using the matching protected Ed25519 identity. Use standard base64 for the signature. The constants and payload structs are in [inbox.rs](src/inbox.rs).

| JSON command | Meaning |
|---|---|
| `{"command":"accept","input":signedInput}` | Sign `{scope,data}` using `INPUT_PURPOSE`. Acknowledge only after success. Require the exact next sequence and a unique source-scoped occurrence ID. |
| `{"command":"publish"}` | Read the one eligible input from `publication`. A narrow publisher may project this map for its static handler. Repeated reads are safe. |
| `{"command":"dispatch","key":key,"decision":result}` | Use `outstanding.key` and the complete flat result map. The bridge independently recomputes the expected result. Holds, manual reviews, waits and mismatches cannot dispatch. Success persists an uncertain ticket before returning it. |
| `{"command":"status"}` | Read the durable cursor, receipt summaries, checkpoint, outstanding ticket and deadlines. Poll independently for expiry even if events stop. |
| `{"command":"resolve","receipt":signedSettlement}` | Sign `{ticket,outcome,observedAt,expiresAt}` using `RECEIPT_PURPOSE`. Echo the exact ticket. Only `applied` advances the cursor. Only `absent-and-drained` permits retry. |
| `{"command":"checkpoint","ack":signedCheckpoint}` | A workflow owner signs `{key,inputDigest,decision,observedAt,expiresAt}` under `CHECKPOINT_PURPOSE` with the receipt key. Only a matching unattempted `wait` result advances this way. It records a waiting receipt with no effect. The next engine checkpoint uses a new sequence and occurrence ID. |
| `{"command":"recover","order":signedRecovery}` | Sign `{key,inputDigest,attempts,resolution,observedAt,expiresAt}` using `RECOVERY_PURPOSE`. Copy the dead letter's identity and attempt count. `retire` records an explicit skip. `replay` grants one additional attempt after exhaustion while the original evidence remains fresh. |

A Rust publisher can prepare a command from its approved policy and typed data. Keep the signing key out of the handler and command file.

```rust
use fleet::{inbox::{Command, Data, Input, Policy, INPUT_PURPOSE}, signature::Signer};

fn accept_command(policy: &Policy, data: Data, key: &Signer) -> fleet::Result<Command> {
    let payload = Input { scope: policy.scope.clone(), data };
    Ok(Command::Accept { input: key.sign(INPUT_PURPOSE, payload)? })
}
```

Serialize this command with `serde_json::to_vec`. The trusted consumer calls `Inbox::open(path, policy)?.execute_live(command)` with the clock sampled after SQLite grants the writer lock. Validate the ticket and current evidence independently before any effect. A ticket alone grants no authority. The owner must enforce idempotency for the supplied key and refuse reuse for different input. Retain signed evidence by digest independently of SQLite.

## Recovery

- Fail closed on any ambiguous dispatch. Query the owner by ticket and key. A status response containing a ticket is evidence for lookup. Never resend from that response. No timeout or process death proves drain.
- Time fields are Unix seconds. Inputs require `observedAt <= asOf <= now < expiresAt`. Signed statements are valid for at most 300 seconds. A fresh read-back can settle an old uncertain ticket after its input expires. No new dispatch is allowed then.
- A conclusive negative receipt schedules exponential delay with stable per-key jitter. Inspect `readyAt` before retrying. Failed or expired items become dead letters. Early operator orders and attempts to retire uncertainty fail closed.
- Keep one non-reusing sequence issuer per lane. The cursor blocks replay after bounded receipt eviction. Recent ID reuse is rejected. The sink must remember IDs beyond this window if a producer can reissue an old ID under a new sequence. The sink key binds tenant, domain, source, scenario and ID across generation changes.
- Each transition uses an immediate SQLite transaction, WAL and full synchronization. Even rejected commands persist the trusted clock watermark and newly observed expiry. Clock regression, checksum failure or incompatible state holds work. The local checksum detects corruption. An independently protected checkpoint is required to detect rollback of an entire database. Back up the consistent SQLite state, including committed WAL content. Before restoring, fence writers and reconcile pending tickets and the last cursor with the external owner.

Run `cargo test --offline -p fleet --test inbox`. The tests use ephemeral keys, the four handler fixtures, a concurrent writer race, abrupt process exit and [shared Quint traces](../../verification/traces/occurrence.json). The Rust unit tests simulate the sink. The [Kubernetes and Git integration exercise](../../examples/reactive/kubernetes/README.md#from-a-signed-occurrence-to-a-single-git-promotion) runs the CLI, a locked V8 handler and a local transactional Git sink. Remote storage and partner convergence need separate qualification.
