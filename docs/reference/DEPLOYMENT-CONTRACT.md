# Provider-neutral deployment protocol: deterministic core

Registry schema v8 stores compact transition inputs, immutable metadata references,
capacity admission and the issued-executor binding. Selected sessions reconstruct
the complete plan from the freshly verified release. Missing or inconsistent
claims, review metadata, inventory, audit records or writer checkpoints block.

`deploy` is the trusted deployment planner and transition reducer. It does not obtain credentials, run hooks, contact Kubernetes, verify signatures, or perform mutations. The `platform` executor runs this protocol with protected Kubernetes state and short-lived credentials; `aps fleet transition` verifies the release before invoking it. The protocol has no cloud-provider dependency.

Managed-resource creation and reconciliation support Server-Side Apply only, with strict server validation and a stable domain field manager. There is no client-side apply, merge-patch, strategic-merge-patch, full-object replacement or delete/recreate fallback. Force defaults to false. `<Controller force={...}>` supplies the controller default and each resource component can override it with its `force` prop. Compilation records the effective resource setting and derives an exact `force-apply:<Kind>/<namespace>/<name>` risk that the independent platform ceiling must accept. Force uses SSA ownership takeover while retaining strict validation and UID/resourceVersion preconditions; it never enables a replacement or deletion fallback. Kubernetes records no field manager for an apply that sets no field, so a resource that declares nothing beyond its identity (a bare `ServiceAccount`, for example) is applied with the annotation `apsides.dev/managed: "true"`; ownership is proved from that record. Explicit lifecycle deletion remains UID/resourceVersion-preconditioned. Protected protocol records use conditional state updates to serialize transitions; these are deployment coordination, not an alternative resource reconciliation engine.

The public boundary is `plan_transition(&DeploymentRequest) -> Result<TransitionPlan>`, `begin(&TransitionPlan, executor_id) -> Result<TransitionRecord>`, and `advance(&TransitionPlan, &TransitionRecord, expected_revision, executor_id, Event) -> Result<TransitionRecord>`. All serialized records deny unknown fields and use camelCase. The output is a model-level plan, never a claim that a deployment was executed.

The required `registry.generationHistory` now contains only the domain/cluster/revision and optional committed `activeAllocation`. The registry owns one `nextSequence` counter shared by all domains. Snapshots bind its UID, counter and resourceVersion; each reservation atomically consumes one sequence with the pending transition and claims. Generation, transition and ServiceAccount names encode all registry UUID bits plus the sequence. Failed reservations never release their identities. Counters serialize as canonical decimal strings so the complete unsigned 64-bit range survives strict JSON; the exhausted sentinel rejects further allocation. Only the final committed CAS promotes `activeAllocation`.

The namespace registry schema is `apsides.dev/namespace-registry/v8`; canonical plans use `apsides.dev/transition-plan/v4`. Other registry schemas require explicit administrative recovery and are not accepted by normal deployment. Missing allocation authority also requires explicit recovery. The separately administered `apsides-platform` namespace holds `apsides-registry-authority.{control}.{workload}`. The deployer receives exact GET access to that anchor, whose payload binds cluster, control namespace, workload namespace and registry UID. Registry state also binds its enclosing ConfigMap UID. Platform provisioning creates an empty registry, reads its UID/resourceVersion, provisions the matching anchor, then publishes and verifies the empty claim snapshot before conditionally initializing state. Incomplete initialization or an absent/mismatched anchor cannot authorize deployment. Authority administration is a trusted recovery operation: it must not run concurrently with deployments and may rebind only after old writers are independently quiesced. The two objects do not have a shared Kubernetes transaction; coordinated etcd rollback is not detectable by this local authority.

A `GenerationPlan` combines `{generationId, artifactDigest, compiled}`. Build/artifact identity and generation identity remain separate. Generation IDs must be new even when the build is reused for rollback. `DeploymentRequest` supplies a transition ID, optional prior generation, next generation, separately supplied runtime and cleanup ceilings, a protected registry snapshot with its committed active allocation and next sequence, and runtime observations. Only protected registry authority, authenticated predecessor metadata and the verified current release authorize lifecycle decisions. Runtime observations cannot add targets or grant deletion authority.

Protected claims identify `{apiGroup, resource, namespace, name}` independently of API version. Their domain, generation, transition, state and observed UID come from trusted deployment control state. An upgrade reads the active generation's live UIDs and plans with them before it persists them, so a release that the ceilings or the declaration review refuse changes no registry, claim, audit or inventory state. New targets require unclaimed identities. Existing claims are accepted only when they match the exact prior approved generation and domain. Foreign, reserved or inconsistent claims block planning. Explicit adoption requires an operator approval from the separately administered `apsides-platform-intents` namespace. The approval binds the transition, generation, release, object UID/resourceVersion, prior managed fields, permitted apply payload and deletion policy. The executor rereads the approval and object and performs a strict non-force SSA dry-run before reservation. Signed-candidate live runs have verified non-force adoption of an existing object and preservation of its UID through upgrade. Adoption is the only supported ownership action; the parser rejects a `transfer` intent.

The authoring `prune` default resolves to `delete` when true and `orphan` when false; an explicit resource `deletionPolicy` overrides it. These defaults are resolved into each resource’s approved plan, not interpreted from the new controller configuration during cleanup. Removed resources inherit their prior approved deletion policy. `orphan` produces a release-only cleanup item. `delete` produces a named cleanup item with UID-preconditioned deletion when protected claims contain a known UID. Without a trusted UID it permits only GET and completion on absence; a present object blocks cleanup. Runtime inventory cannot fill a missing trusted UID. Cleanup get/delete capabilities are separate from steady-state capabilities and require explicit platform-ceiling entries. `cleanup_decision(plan, record, identity, claim, live)` revalidates the plan and durable event history, requires phase `Cleaning`, resolves the target from the plan, and requires a `Releasing` claim for the exact domain, prior generation, UID, and current transition. The controller deletes each object the activation approves, after rereading the object and its authority; the deployer then rereads the object and protected claim to decide completion. UID mismatch blocks, absent objects permit completion, and unknown finalizers remain untouched.

The reducer advances `Planned -> Staged -> Quiesced -> Activated -> Cleaning -> Committed`. Every advance requires matching executor ownership, expected record revision, and exact plan digest. Retries of an already recorded event are idempotent. An event ID reused with different evidence fails. Out-of-order events fail.

Every pre-activation `Resume` returns to `Planned` and increments `verificationEpoch`. New staging, quiescence, and activation evidence must bind that epoch; previously used registry-CAS, process-termination, or access-revocation receipts cannot be relabeled and reused. A block after activation or during cleanup cannot use this resume operation; it needs a separately qualified recovery transition.

Staging evidence identifies the distinct next-generation ServiceAccount and has no authority to activate it. Quiescence requires an explicit adapter-issued evidence record for old process termination and obsolete-access revocation, including environment qualification and executor identity. Missing or uncertain evidence blocks activation. A Pod deletion/force deletion, lease expiry, wall-clock timeout, or annotation is not termination evidence. Initial installation uses an explicit no-previous-generation case rather than fabricated termination evidence.

Only after quiescence can activation be recorded. Cleanup completion requires receipts for every planned item, tied to the authorized UID and outcome. Delete receipts cannot report an orphan as deletion, and unresolved finalizers cannot report completed deletion. Commit requires obsolete-identity retirement evidence and retains compact replay inputs and audit references. The complete selected plan is reconstructed in memory from the verified release and immutable metadata.

Retained transitions bind the actual issued deployment identity at reservation. The binding records only identity metadata and the original credential expiry, and is included in capacity admission and selected-session checks. A renewed token may have a later expiry under the same approved identity; the original timestamp cannot prove executor retirement. The trusted executor label does not independently authenticate a GitHub job.

Executor takeover is deliberately unsupported. A crashed executor resumes with the same recorded identity and transition revision. A future takeover API must establish that the prior executor cannot continue; expiration alone cannot do so. The Kubernetes adapter implements conditional protected-state updates using resourceVersion and retains records across process death. This core's integer revision is a model CAS predicate, not a replacement for Kubernetes CAS.

Deployment accepts a release whose payload integrity and signed provenance pass
the platform trust policy. `aps verify-release` runs the same release checks
offline. Neither reads test results from the release; per-program behaviour is
checked by `aps test` before signing.

`aps fleet transition` binds the deployment to the reviewed surface. Release verification
(`release::read_release`, run by both `aps verify-release` and `aps fleet transition`)
recomputes `surface.json` from the release's trusted IR with
`compiler_core::surface::derive_surface` and requires the release's recorded
`surface.json` digest to equal `compiler_core::digest` of that fresh
derivation's canonical bytes exactly — not merely a parsed-value comparison,
so a re-signed release whose `surface.json` is semantically equal but encoded
differently (e.g. pretty-printed) is rejected too, never only a semantically
different one; see `crates/release/tests/signatures.rs`'s
`tampered_surface_document_is_rejected_even_when_resigned` and
`noncanonical_surface_document_is_rejected_even_when_semantically_equal`.
`aps fleet transition` also, independently, recomputes the same surface digest from the
verified release's own IR and requires it to equal both the release's
recorded `surface.json` digest and the `surfaceDigest` the reviewed,
authenticated metadata carries (see [the review contract](/reference/review-contract/)),
failing with a typed error naming the disagreeing digests on either mismatch,
with no override flag. Given the two guarantees above, neither mismatch
should be reachable in practice; this check exists as an explicit,
independently testable assertion of those guarantees rather than an implicit
consequence of release and review verification. This also covers resuming a
pending transition: resume revalidates the exact same authenticated review
metadata against a fresh projection of the plan, so a surface that changed
after review is refused there too, with no separate surface-specific resume
check.

The artifact verifier enforces provenance/signatures and digest-bound OCI integrity; the platform adapter enforces policy identities, bounded credentials, protected CAS and API UID preconditions. The generation proxy provides the writer-quiescence boundary. Exact Apsides Role checks do not establish total effective authority in the presence of additive platform RBAC. The [acceptance suite](/reference/acceptance/) exercises this lifecycle through `aps fleet transition` on kind, including a stop after each stored phase, lost termination evidence and cleanup refusals; its reference lists exactly which interruption points it proves. Within-phase interruption, executor takeover, production workflow integration, operational recovery and independent final review remain open; see STATUS.md.
