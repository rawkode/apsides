# Resume an interrupted fleet deployment

Before restarting the job, restore the approved release and any predecessor for the new ticket and obtain [fresh rollback availability](../../../crates/fleet/RETENTION.md). The retired attempt's report cannot be reused.

Use this procedure for an **existing, unfinished native transition**. A CI retry has a new identity. The namespace registry must keep the original executor, allocation, approved identity, permission surface and stored transition. Application code cannot name a replacement.

| Independent read-back | Coordinator decision |
|---|---|
| No native allocation or effect, predecessor unchanged | After proof of drain, use `abandon` and review the observed next sequence. |
| Exact committed successor, acknowledgement lost | Use `reconcile` with independent receipt and drain. This sets a baseline only. Review the observed next sequence with the recovered generation as predecessor. Activate that new allocation, obtain an independent receipt and collect fresh health. |
| Planned, Staged, Quiesced, Activated or Cleaning on the same protected allocation | Stop, re-review and claim as described below. |
| Blocked, contradictory, missing after allocation, expired preview, changed identity or lost witness | Hold. Investigate using the last trusted journal heads, registry, provider and independent audit. Never reset the journal to release a reservation. |

The platform's recovery officer must be able to stop the job, prevent further issuance to that attempt, retire its outstanding credentials and prove every prior request has settled. Expiry alone does not establish drain. A Kubernetes TokenRequest can remain usable after the CI process exits. If the required fencing mechanism replaces the approved ServiceAccount, binding Secret or identity approval, this protocol refuses takeover. An operator must recover that platform separately.

This is a new fleet journal contract. Provision new journals for this release. Earlier experimental tickets without `targetDigest` do not replay. Keep prior journals and witnesses with the matching reader, settle outstanding work and independently verify each baseline before re-enrollment. There is no in-place migration or safe empty-journal fallback.

## Before a replacement job

1. Freeze scheduling for the affected work. Inspect the independently witnessed wave and profile heads. Confirm the exact pending ticket and activation permit. Preserve registry and audit evidence first. If either journal is behind its witness, use the [restore exercise](../restore/README.md) before attempting recovery.
2. Fence the old process and provider, wait for all outstanding calls, then reread the protected registry and controller state. Confirm the original generation, transition and executor binding. Verify the current phase by replay. Resolve the old profile reservation with a signed `finish` and its own drain evidence. For an unfinished activation use `applied: false` only when the profile authority can truthfully withhold promotion of the plan. Keep any partial native effects and the predecessor fence intact. If the result is uncertain, hold.
3. Submit `interrupt` to `aps fleet waves` with `interruption` signed by the recovery key for `apsides.dev/interrupt-activation/v1`. Include the pending ticket, positive process stop and access revocation, zero operations in flight, evidence digest and [exact recovery point](../../../crates/deploy/src/model.rs). Sample within the last 60 seconds. The pending ticket can be superseded or expired. An accepted stop retires that attempt, clears its approval and preserves the allocation. Witness this and every subsequent mutation.
4. Obtain a fresh signed review. Its `interruptions` map must name **every** interrupted target and the canonical digest of its interruption payload. Preserve the original source vector, signed release and complete per-target resolution. A newer review on a peer cannot silently change these inputs. Revalidate retained predecessors with fresh health and renew production approval. If a second interrupted job was superseded before its stop, record that stop and review all interrupted targets together.
5. Have an observer read the registry again. A different resource version from unrelated work is allowed only if the recorded transition, phase, revision and complete digest still match. Request the new subject with `preview`. The observer and recovery officer separately sign the same [recovery payload](../../../crates/fleet/src/waves/recovery.rs) for `apsides.dev/observe-interrupted-transition/v1` and `apsides.dev/authorize-transition-recovery/v1`. Include the new GitHub run and attempt, interruption digest, current predecessor health digest and production approval digest where applicable. Observe after all prerequisites, submit within 60 seconds and set an exclusive expiry within five minutes and the review lifetime.
6. Submit `resume` with both signatures. Use `continue` for normal recovery. The explicit `resize` action is restricted to a Planned or Staged upgrade before quiescence begins. Provision a fresh activation permit bound to the new ticket and review, renewed predecessor drain, current projection and placement report. Use the [protected launcher](../ci/README.md) on the separately authorized run. A normal `start` cannot take an interrupted allocation.

## What the replacement can do

The provider exchange authenticates the new attempt. The deployment session rechecks the original approved identity, policy, release, review metadata and record replay. Before any lifecycle action or resize it writes the recovery ticket digest to the registry ConfigMap annotation `apsides.dev/recovery-ticket` using the observed UID and resource version. It requires an advanced version, identical registry data and a successful authenticated read-back. The marker is evidence of claim consumption only. It grants no rights and provides no health evidence.

On conflict, lost reply, changed evidence, drift or another crash, inspect the state again. A consumed claim cannot be retried at its old version. Stop the new attempt before authorizing another. Never clear native progress or bypass a missing binding. Continue to require an independent activation receipt, confirmed profile completion and fresh application health before promotion.

## Reproduce locally

```sh
python3 -B examples/fleet/drill/activation.py
python3 -B examples/fleet/drill/registry.py
```

The [activation rehearsal](recovery.py) uses a synthetic CI issuer, test-signed release and actual Kubernetes bootstrap checks. It exercises the **hold** when an approved resize cannot find its native allocation. Its drain and interrupted record are simulated. The [registry race](registry.py) independently stages a test transition under an API-assigned registry UID. Two workers read the same version. Exactly one conditional update succeeds and the other receives HTTP 409. Check the stored digest, the marker and the preserved platform metadata. The test uses in-memory claim, audit and review stores, a test-issued identity and no workload. The [outage exercise](../outage/README.md) separately covers process loss and missed monitoring deadlines. These checks do not qualify a hosted provider, real writer revocation, application availability or recovery of an arbitrary blocked transition.
