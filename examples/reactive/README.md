# Twelve decisions for one shop

Start with [the TSX program](program.tsx) and [the input and expected output for each handler](fixtures.json).
The program compiles one example domain, `shop-reactive`, for the illustrative `stg-eu` binding and
`shop-staging` workload namespace. Each `<On>` declaration resolves to a locked
`handlers/<id>.ts#handle` export. Each export calls its pure `decide` function and writes one
ConfigMap. Only `config-result` feeds a native rollout.

## Run locally

From the repository root with the [compiler prerequisites](../../README.md#local-compiler), use a fresh
output path. None of these commands deploys resources or contacts a cluster.

```sh
cuenv task install
cuenv task build
deno check --config examples/reactive/deno.json --no-lock examples/reactive/program.tsx examples/reactive/policies.test.ts
deno test --config examples/reactive/deno.json --no-lock examples/reactive/policies.test.ts
cargo test --locked -p cli --test reactive
target/debug/aps compile --source examples/reactive/program.tsx --output work/reactive-compiled
jq '{handlers, egress, secretsRead, reactions}' work/reactive-compiled/surface.json
```

The [Deno tests](policies.test.ts) exercise policy boundaries and capture the SDK writes. The
[Rust test](../../crates/cli/tests/reactive.rs) compiles the source, checks the surface and bundle
digests, then invokes the exact JavaScript embedded in the controller through its watchdog-protected
V8 engine. It uses a memory sink. Each handler runs twice on its fixture, once with a malformed
source and once with its output grant removed. Both failures must leave the sink and logs empty.

**Local results** · All 27 Deno policy tests passed. The Rust test passed for all 12 handlers and 48
invocations. These checks cover the compiled policy and its declared authority. Kubernetes writes,
Pod readiness, network traffic, release approvals and partner effects require separate live evidence.
`aps test --cluster` in fixture mode skips handler execution.

After editing the program or a handler, review the entire module list and refresh the source lock.
Keep the test program and captured data outside the production lock.

```sh
target/debug/aps lock --source examples/reactive/program.tsx \
  --modules "$(printf '%s\n' examples/reactive/handlers/*.ts | paste -sd, -)"
```

## Inspect the first two decisions

```sh
jq '{config, slo}' examples/reactive/fixtures.json
deno test --config examples/reactive/deno.json --no-lock --filter 'stopped publisher' examples/reactive/policies.test.ts
```

The configuration input `{"schemaVersion":"1","source":"settings","checkout":" On ","recommendations":"OFF"}`
produces `FLAGS_SCHEMA=1`, `FEATURE_CHECKOUT=true` and `FEATURE_RECOMMENDATIONS=false`.
Changing the spelling to `TRUE` and `false` preserves these exact keys and values. Changing checkout to
`off` changes the rollout input. The pinned nginx container starts only with schema 1 and two
booleans. It snapshots the three public values and its own Pod UID to a file in a private,
memory-backed `/tmp`. Request `/flags` on port 8080 for those four lines in UID, schema,
checkout and recommendations order. The application serves the startup snapshot even if the
ConfigMap changes later. Check every replica after a rollout. An unchanged output can still get
a new input checkpoint. This fixture demonstrates configuration delivery. It has no checkout logic.

On an isolated [acceptance host](../../docs/reference/ACCEPTANCE.md), run
`cuenv task acceptancePrepare` and then `cuenv task acceptanceReactiveTest`.
The test deploys the signed program, checks twelve decisions, reads both Pod responses,
replays equivalent settings, changes the checkout flag and restarts the controller.
Once the original process has stopped, the replacement must process a new spelling
of the disabled flag. Only the input and its checkpoint may change.
The generic Bash fixture cannot run the nginx workload or supply the handler-owned keys.

The SLO fixture contains 2 errors in 5,000 requests over five minutes and 20 in 50,000 over an hour.
At a 99.9% objective both windows consume 0.4× budget, below this release's 0.5× reference. The result
is `proceed` after the five-minute dwell. Both windows at 14.4× freeze the proposal. Missing samples,
mixed or excessive burn, a mismatched baseline or insufficient dwell hold it. The adapter supplies
coherent windows and the duration of continuous healthy evidence.

[The dry-run consumer](dry-run.ts) recomputes and compares the entire SLO result for each attempt.
The same captured result passes at Unix second `1767355499` and fails at `1767355500` even if no
new event arrives. The example assumes its caller verified the active input and output identities.
It cannot authorize a deployment.

## Ownership and recovery

```text
Settings owner       → config-input → config → config-result → native rollout of shop-reactive
Observation adapter  → <id>-input   → handler → <id>-result → independent verifier → decision owner
Durable inbox        → <id>-input   → handler → <id>-result → matching durable receipt → next request
```

Each ID below names the corresponding pair of ConfigMaps. The fixture result is the locally verified
decision. The owner column identifies who would perform an effect after separate verification.
No partner credentials, automatic promotion, routing action, remediation, migration, failover or
workflow execution are enabled by this domain.

| ID and delivery | Boundary and fixture result | Prerequisite and effect owner | Negative case and recovery |
| --- | --- | --- | --- |
| [config](handlers/config.ts) · snapshot | Native rollout input, checkout on | Settings owner supplies flags. Runtime owns the named Deployment. | Invalid settings throw before writes. Correct the source and verify the last good flags until convergence. |
| [slo](handlers/slo.ts) · snapshot | Advisory · proceed | Metrics collector and external promotion gate | Stop the collector. Hold at expiry and resume only with fresh matching windows. |
| [supply-chain](handlers/supply-chain.ts) · snapshot | Advisory · eligible | Verifier authenticates signatures, builder, revocation and exceptions | Revocation overrides a valid exception. Reverify the artifact before a new review. |
| [promotion](handlers/promotion.ts) · occurrence | Advisory · propose pre-production | Git owner checks QA, both staging targets, pre-production and separate production approval for one digest | Missing US staging holds the wave. Resume that target, recheck both and retain the original requested wave on replay. |
| [blue-green](handlers/blue-green.ts) · snapshot | Advisory · switch to green | Route owner probes both backends and retains blue | Reject a failed smoke test. After a bad cutover, verify blue before routing back and check actual DNS, TLS and service identity. |
| [canary](handlers/canary.ts) · snapshot | Advisory · advance from 5% to 25% | Rollout owner confirms route totals, traffic and baseline at 5%, 25%, 50% and 100% | Mismatched traffic holds. On regression verify abort to 0% and stable recovery before retrying. |
| [preview](handlers/preview.ts) · snapshot | Advisory · restricted profile present for PR 142, lifecycle 3 | Provisioner fetches current PR state and checks quota and protected identity | Missing pages, forks and stale close events hold. Relist, recheck the head and lifecycle and require UID-safe retirement. |
| [capacity](handlers/capacity.ts) · snapshot | Advisory · propose five replicas | Scaling owner reviews the EU fixed policy, two to six replicas at 100 requests/s each | HPA ownership blocks changes. Recompute across a missed tick and respect cooldown before scaling down. |
| [incident](handlers/incident.ts) · occurrence | Advisory · page and propose a promotion freeze | Case owner checks sanitized failure rates, release and fingerprint | Lost acknowledgement requires case read-back. A recorded case suppresses another freeze. |
| [migration](handlers/migration.ts) · occurrence | Advisory · propose expansion to version 8 | Database runner owns the lock, checksum ledger, compatibility checks and tested restore | Ambiguous completion requires manual ledger inspection. Contract requires completed expansion, zero old readers and separate checksum approval. |
| [failover](handlers/failover.ts) · snapshot | Tabletop advisory · recommend failover | SRE independently verifies quorum, fencing, drain, 30-second loss limit and 300-second recovery deadline | Hold during partitions. Simulate failback only with synchronized data and confirmed drain. |
| [workflow](handlers/workflow.ts) · occurrence | Research · compensate | External engine authenticates the webhook, runs two fixed branches and stores join checkpoints | Wait for both checks. After three failed attempts compensate only known reversible work. Inspect uncertain state manually. |

## Before enabling any consumer

- Each fixture contains the complete flat `data` maps for one observed input and one expected
  output. Input fields must match the exact schema. Values are printable ASCII strings up to 128
  characters. Numbers use canonical decimal notation. Publishers reject duplicate keys before
  constructing a map. Keep sensitive data, arbitrary instructions and infrastructure credentials out.
- Every advisory result includes the schema and policy versions, source, sequence, subject digest,
  scenario, decision, reason and observation times. Times are Unix seconds. Require
  `observedAt <= asOf <= now < expiresAt <= observedAt + 300`. A handler sees the publisher's
  `asOf` time. Recheck against an independent clock at consumption. The historical fixtures are
  intentionally expired for real use. Verify the writer, domain, namespace UID, generation,
  subject, input revision, policy and allowed operation outside the handler. Reject missing,
  replaced, unknown, rolled-back or stale evidence even when an old result remains visible.
- Snapshot delivery coalesces changes. For the four occurrence scenarios, the inbox durably accepts
  each authenticated request, serializes one outstanding request per lane and checks the echoed
  `source`, `occurrenceId`, `subjectDigest` and `sequence`. The runtime event ID cannot substitute
  for an occurrence ID. Require a durable matching receipt before advancing. Preserve ordering
  across restarts, bound retries, quarantine ambiguous completions and demand sink idempotency or
  conclusive read-back. Each workflow checkpoint is a separate request to the policy.
- This example combines twelve handlers for local review. It has one namespace, no handler HTTPS
  egress or Secret inputs, one second and 8 MiB of V8 heap per invocation and a 16 KiB object budget.
  Use separate domains for different trust boundaries. Review actual additive RBAC. Kubernetes
  top-level create permission covers every name of that kind in the namespace. Protect reserved
  input and output identities through admission, including creation, replacement and deletion.
  A stale or malformed observation may leave a previous output in place. Alert on handler errors,
  restore verified inputs and let the original owner reconcile.
