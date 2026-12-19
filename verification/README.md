# Fleet verification

Run from the repository root with Node 24, npm 11, Java 21, curl and tar.

```sh
npm ci --prefix verification --ignore-scripts --no-audit --no-fund
node verification/check.mjs
```

Quint 0.35.0 and its transitive dependencies are locked. The full check fetches Apalache 0.62.4 and verifies the release archive's SHA-256 before extraction. For offline use set `APALACHE_TGZ` to a local copy of [that archive](https://github.com/apalache-mc/apalache/releases/download/v0.62.4/apalache.tgz). Supply model names to select a subset. For example, `node verification/check.mjs --simulate profile waves` runs just the deterministic tests and seeded TypeScript simulations for those models. This fast path needs neither Java nor the archive.

Every run prints its own ignored directory under `verification/evidence/`. Archive the whole run in CI. It includes tool versions, test logs and Informal Trace Format (ITF) traces, simulation logs, compiled Quint JSON, checker logs and the deliberately broken model's counterexample under `_apalache-out`. The sources of record are the specifications and shared JSON command vectors. Regenerate test runs and traces from those inputs.

## What the checks mean

1. Deterministic tests exercise complete successful paths and expected denials. Broken-guard tests must violate a named safety property.
2. Simulation samples 500 traces per model with at most 30 transitions using seed `0xa551de5`. This is a repeatable sample.
3. Bounded verification compiles the original specification to Quint JSON and feeds it directly to Apalache's `check` with `--next=step --inv=safe`. This avoids an ambient RPC server. The runner requires a successful result at the specified depth. A separate run with `--next=mutantStep` must produce an invariant violation and a nonempty ITF counterexample. Timeout, unknown result, missing evidence and unexpected success of a mutant all fail the check.

| Model | Initial states and bounds | Safety claim | Normal / mutant depth |
|---|---|---|---|
| profile | PRs 142 and 143 installed at epoch 1, PR 144 arrives later. Two publishers, two epochs and up to two lifecycles per PR | Membership freezes before publication. No pending write crosses epochs. Admission needs current projection UID, approval and sample | 6 / 3 |
| waves | QA, EU, US, pre-production and production. Two reviews. Start from any healthy prefix through pre-production | Admission and completion require a current candidate, fresh matching evidence and drain of every superseded writer. Retained generations require fresh read-back and health. Production approval must still be valid for the exact pre-production observation | 5 / 1, 2, 3, 4 |
| recovery | One interrupted upgrade, three CI attempts, bounded registry versions and one immutable executor | Only a drained attempt can be replaced. Fresh independent approval must match the stored revision. Two competing claims cannot consume one resource version. | 8 / 1, 3, 3, 3, 5 |
| custody | One upgrade, two tickets, four reports, four ticks. Read-back expires after two ticks | Only an independently covered pair or approved rebuild may pass preflight. Dispatch requires the same unexpired proof and actual predecessor | 7 / 2, 2, 3, 5, 4, 4 |
| occurrence | One source lane with any completed prefix of IDs 1 through 3, two recent receipts and two attempts | A matching read-back is necessary for advancement. Neither restart nor cache eviction permits duplicate effects | 8 / 5 |
| routing | One routing owner, up to six revisions, blue-green or 5/25/50/100 percent progression | Sum of weights is 100. Forward shifts require readiness, acknowledged revision, matching traffic probe and a passing analysis window | 8 / 1 |
| failover | Two regions, two commits, two handoffs. Zero-loss simulated policy | A single writer survives. A handoff requires an enforced fence, drain, fresh assessment and final replication position | 8 / 1 |
| snapshot | One coalescing slot, one output and one Deployment. Up to two metrics observations | No redundant rollout, replacement mutation or promotion from expired or mismatched advice | 6 / 3 |

The custody model covers eligibility for a single protected dispatch. It assumes the ticket was issued by the delivery journal. Modes 0 and 5 represent a complete pair and an approved rebuild. Modes 1 through 4 and 6 through 10 vary the missing or short pin, stale trust or enrollment, source, review, release or custodian. Six mutations drop the rebuild, retention, ticket, expiry, physical baseline or preflight pin check. Storage durability, the registry CAS and actual successful deployment are outside this model.

For waves the revision counter abstracts the exact digest of all pre-production health fields. Every accepted refresh changes it, even with identical candidate and hostname. Expiry is a separate nondeterministic event. The model assumes verified signatures, monotonic timestamps and valid approval issuance. `mutantRefresh` permits an old approval after a fresh matching observation. `mutantExpiry` permits completion after the grant expires. Require counterexamples at depths 3 and 4 respectively. At depth 3, `mutantDrain` starts QA on a new review with a superseded EU writer. The shared replay holds QA across restart until both old staging writers have drained. The graph mutant fails at depth 1. At depth 2, `mutantService` accepts an otherwise matching result from a same-name Service with a different UID. At the same depth `mutantRetention` issues a new write on a retained target, and `mutantReadback` confirms an identity mismatch. The `candidate` index represents the whole review. One transition holds the image and source vector constant while changing EU placement alone. Only Rust models the full identity tuple, multiple re-reviews and renewed approval for retained production.

The two prefix initializers shorten paths to later gates, including after cache eviction. Full deterministic traces start at the beginning. The models assume trusted evidence verification, independently proved recovery and drain where specified, durable local transitions and an authenticated clock. Unknown results and network failures may delay progress indefinitely. No temporal proof or unconditional availability claim is made. Recovery traces assume stable inputs, fair retries, compatible writers and eventual service. They demonstrate selected recoveries. Measure latency, retry rate, capacity, scheduling, policy arithmetic, TLS, route behavior and actual admission on the declared runtime profile.

## Replaying against adapters

Each file under `traces/` maps a trace name to ordered commands from a fresh initial state. Arguments are decimal integers. A leading `!` requires a rejection without an effect. Each rejected action is tested from exactly the successful prefix preceding it. The generated Quint runs check `safe` at each accepted step. Run one model again to replay its vectors.

| Commands | Adapter event or observation |
|---|---|
| profile `write`, `activate`, `finish` | Reserve a dependent mutation or activation, then account for the previously accepted operation. Freeze blocks new work. `publish` requires complete drain under the same publisher identity. `project` refreshes a trusted projection. `replace` simulates a UID mismatch. `retire` includes authoritative close confirmation for the supplied lifecycle. |
| waves `retargetEu`, `revalidate t c`, `wrongRegistry t c` | Change only EU DNS after both staging targets are healthy. Reopen the journal and verify the retained QA and US receipts without a new activation. Refuse changed registry identity. The model abstracts an exact per-target digest, signatures and a matching observation to predicates. |
| waves `approve c`, `approveShort c`, `expireApproval` | Sign against the exact observed predecessor in the persistent [Rust replay](../crates/fleet/tests/waves.rs). A short grant lasts three seconds. The test waits for its signed deadline, denies stale starts and completions without journal mutation, then verifies fresh reapproval. |
| recovery `stop exited revoked pending`, `review`, `resume actor`, `authorize actor` | Revoke the previous attempt, review the exact interruption and verify matching signatures before a new attempt can resume. [Rust replay](../crates/fleet/tests/waves/replay_recovery.rs) checks restart, expiry, mismatched signatures, wrong revision, two interruptions and unchanged journal heads on denial. The model's additional claim actions abstract the [native registry CAS](../crates/platform/src/tests/recovery.rs). Provider revocation, real in-flight work and token expiry are environmental obligations. |
| waves `start t c`, `finish t c`, `health t c` | Record intent, commit activation, then observe candidate c and the expected effective configuration at target t. Target numbers follow the table above. A late report is recorded for diagnostics. `wrongConfig`, `replacedService` and `expire` invalidate evidence. The Service bit compares the observed UID to the independent activation receipt. `abandon` requires confirmed drain of a superseded executor. |
| custody `observe mode`, `preflight`, `renew`, `tick`, `replace`, `dispatch` | The [Rust adapter](../crates/fleet/tests/waves/replay_custody.rs) signs the case-specific reports, changes an external ticket or clock, substitutes the registry artifact and counts dispatches. Rejections leave the pin, journal head and effect count unchanged. |
| occurrence `accept`, `send`, `effect`, `confirm`, `absent` | Persist the input, reserve a dispatch, simulate the independent sink applying it, then verify a matching positive receipt. `absent` means conclusive proof of nonexecution and drain. An ambiguous timeout cannot substitute. |
| snapshot, routing, failover | Exercise handler checkpoints, independent expiry, route observations and hypothetical failback. These traces are model-only until an adapter replays them. |

A graph or implementation change needs corresponding replay and fault tests. Passing these models alone never qualifies live infrastructure, policy enforcement, an external sink, CI federation, or regional automation.
