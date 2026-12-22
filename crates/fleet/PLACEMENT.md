# Preflight a pending deployment

Use `aps fleet preflight --context /protected/context.json` after [reserving a ticket](WAVES.md) and acquiring a [writer permit](FENCE.md). It reads the same protected inputs as [deployment](../../examples/fleet/ci/README.md), verifies the review, ticket, permit and released plan, and checks headroom. It does not request a token, open a connection or change a workload. It advances the local delivery clock watermark to prevent clock rollback. Run it in the trusted deployment environment.

Preflight prints `assessment` and `validUntil` as JSON. The deadline includes the earliest delivery, fence and [rollback availability](RETENTION.md) expiry. Preflight also returns `retentionDigest`. A nonempty `assessment.holds` list exits unsuccessfully. Invalid inputs also fail. Never infer success from output alone. Pass both `--placement-digest` with `assessment.evidenceDigest` and `--retention-digest` with `retentionDigest` to `aps fleet deploy --context /protected/context.json`. The reusable launcher enforces this across its two invocations. A direct deploy without those flags still checks both signed samples and freezes their digests for the attempt.

The CLI repeats authorization and sample checks, including the exact canonical release digest and source, before exchanging a credential and during the guarded transition. It compares the live projected and canonical observations with the signed input, and bounds the attempt by both wall-clock and monotonic deadlines. Changing the sample, revoking policy or crossing an expiry stops progress. Preserve any pending ticket for independent observation and drain. A successful attempt records the assessment. It still needs a separate receipt and fresh, generation-specific health.

## Issuing evidence

The platform collector supplies a private regular file named by the descriptor's `placement` field. Keep the signing key outside CI and application namespaces. Use the cluster's enrolled Ed25519 publisher key and the [signed envelope](src/signature.rs) with purpose `apsides.dev/placement/v1`. Sign canonical bytes of the two-element array containing that purpose and the [payload](src/placement.rs). Hashes are `sha256:` followed by lowercase hex over canonical JSON. Do not send raw node or queue data to TypeScript.

On the trusted collector, put the measured JSON payload in `measured.json` and run

```sh
umask 077
aps fleet attest-placement --platform platform.json --target qa --cluster qa-01 \
  --snapshot snapshots/qa-01.json --ticket ticket.json --sample measured.json \
  --signing-key qa-01.der > placement.json
```

Only publish successful output to a new protected path. The collector must produce the sample itself using the protected target, independent observations and ticket handed off by the coordinator. It must never accept data, paths or commands from an application workflow. This command verifies enrollment, the signed source, ticket binding, node inventory and timestamps. It has no deployment authority and cannot establish that supplied measurements are truthful. A signed negative observation is useful for explaining a hold.

| Payload | Required interpretation |
| --- | --- |
| `schemaVersion`, `ticketDigest` | Integer 1 and digest of the exact reserved ticket, including executor, target, revision, release and nonce. |
| `snapshotDigest`, `sourceVersion`, `observationDigest` | Digest of the complete signed cluster snapshot, its opaque resource version and the digest of its observation. This binds cluster, source UID, capture, epoch and stable profile even under shared signing keys. |
| `observedAt`, `expiresAt` | Integral Unix seconds sampled at or after issuance and capture. Expiry is exclusive, at most 120 seconds later. The earlier cluster evidence deadline also applies. |
| `nodes` | One entry per observed node, up to 4,096, including unschedulable nodes. Use a unique per-sample SHA-256 pseudonym for `id`, a zone label, `readySchedulable`, `blockingTaint`, workload-specific `eligible` and `resources`. Counts must match the observation. |
| `minZones` | Positive minimum number of distinct eligible zones with at least one slot. This checks available pools. It does not guarantee spreading. |
| `resources`, `quota` | Each contains `remaining` and `pending` objects, each with nonnegative integral `cpuMilli`, `memoryMi` and `pods`. Use conservative lower bounds for available capacity and upper bounds for pending demand. |

Subtract already committed requests, node and daemon overhead, other reservations and any admission overhead when reporting remaining node capacity. Account for outstanding work separately under pending. Mark a node ineligible if constraints cannot be established. Supply the smallest applicable namespace headroom over all request and limit quotas. Withhold the signature when the collector cannot bound costs, other constraints or pending work. Collection and trust in its accuracy are platform responsibilities. The deployment and runtime identities need no node-list permission.

## Supported calculation

One fixed-size Deployment with one container, explicit positive integer `m` CPU and `Mi` memory requests and limits, and Kubernetes' default rolling strategy is supported. Unsupported shapes or quantities fail closed. Count whole slots **per eligible node** after subtracting pending work, constrained by CPU, memory and pod count. Charge limits against namespace quota. Reserve all desired replicas plus rounded-up 25% surge, taking no credit for predecessor reclamation. The three holds are `insufficient-slots`, `insufficient-zones` and `insufficient-quota`. This conservative policy can reject a feasible rollout.

[The test collector](../../examples/fleet/drill/placement.py) signs synthetic alternatives for a single QA ticket. Run `cuenv task fleetApiTest` to see fragmentation, taints, pending work, topology, quota and stale evidence stop an unchanged release. The report excludes node IDs and zone names. [The scheduling comparison](../../examples/fleet/scheduling/README.md) independently exercises kube-scheduler and the Deployment and ReplicaSet controllers with known synthetic Nodes. No placement is reserved. The scheduler, admission webhooks, actual readiness and independent traffic checks remain decisive.
