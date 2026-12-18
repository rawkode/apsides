# Apsides · Environment-first GitOps

**Plan v6** · Planning only · [Repository baseline 7fa5322](https://github.com/rawkode/apsides/tree/7fa5322edc94879be5a3e15b511c149ba49953d7)

**Git chooses the target and application. The cluster supplies its local configuration. TypeScript turns a verified snapshot into a reviewable deployment for that target.** External CI deploys a signed, target-specific controller. The installed controller continuously reconciles its local domain, including during CI outages.

### What the first demonstration must establish

One service runs on two staging clusters with different DNS zones, ingress classes and scaling policies. Both must be healthy on the intended release before pre-production. Production requires a separate approval. Concurrent PR previews share a cluster without sharing identities, routes or credentials.

| Owner | Source of truth | Decision |
|---|---|---|
| Application team | Versioned source and environment catalog | Which service, release, environments and promotion dependencies? |
| Platform team | Independently protected target registry and policy | Which endpoint, CA, identity, namespace, DNS suffix and capabilities are permitted? |
| Cluster operator | Cluster-local environment ConfigMap | What routing, capacity and scaling options are available here? |
| Trusted CI | Reviewed plan and signed per-target artifacts | Which inputs produced exactly what change? |
| Local controller | Active generation and protected object inventory | Which approved resource identities can be reconciled now? |

### Where the control loop lives

> **Discover → snapshot → compile offline → review → deploy per target → verify**

The external job owns release transitions. A scheduled external audit compares approved desired releases with observed generations, catches missed CI runs and resumes authorized work. The in-cluster loop repairs drift against the last activated build. Neither loop may silently adopt new release inputs.

This differs from the automatic pull model in the [OpenGitOps principles](https://github.com/open-gitops/documents/blob/main/PRINCIPLES.md). No in-cluster Git poller is required. A Git revert alone cannot restore a cluster while the deployment path is down. Test that outage and provide a separately authorized recovery path through the same verification protocol.

**Status.** This document specifies proposed work, tests and limits. It does not certify any new deployment, integration, proof or production profile. The closing field guide connects upstream evidence to regression tests.

## One application, seven deployment targets

Use one service, one source revision and one immutable application image digest across this promotion path. These are illustrative resolved values. A logical environment can contain many targets. A cluster can host multiple isolated preview targets.

| Environment | Stable cluster binding | Workload namespace | Ingress hostname | Replicas |
|---|---|---|---|---:|
| QA | qa-01 | shop-qa | shop.qa.example.com | 1 |
| Staging | stg-eu | shop-staging | shop.eu.staging.example.com | 2 |
| Staging | stg-us | shop-staging | shop.us.staging.example.com | 3 |
| Pre-production | preprod-01 | shop-preprod | shop.preprod.example.com | 3 |
| Production | prod-01 | shop-prod | shop.example.com | 6 |
| PR 142 | preview-01 | shop-pr-142 | shop-pr-142.preview.example.com | 1 |
| PR 143 | preview-01 | shop-pr-143 | shop-pr-143.preview.example.com | 1 |

The two preview rows illustrate a template for concurrent PRs. Bind each to its own reviewed PR head digest, outside the production promotion path. A platform provisioner supplies namespace isolation, quotas, network controls, ingress or Gateway resources, DNS and certificates. Assign a single owner for each. Do not assume native Ingress support.

### What belongs in the catalog

Use stable target IDs, a domain and independently bound cluster reference, workload and control namespaces, promotion dependencies, an authorized application DNS label and optional requests inside platform policy. The chart, application and configuration sources each have a unique ID. Git records intent. Keep the protected inventory of live object UIDs separate.

**Worked contrast.** With label `shop`, the EU profile below selects `nginx-internal` and two replicas. US staging supplies `us.staging.example.com`, `gateway-us` as its approved ingress class and a default of three. A change to the EU zone creates a new EU review. US staging and production receive no workload changes.

**Preview lifecycle.** Derive names from repository identity, PR number and lifecycle generation. The table abbreviates names for one repository. Reserve hosts atomically, validate labels and enforce isolation, quotas and expiry. Recheck PR state before destructive actions. A reopened PR gets a new identity. The prior cleanup must not remove a replacement route, volume or namespace. Removing a catalog entry opens explicit retirement review.

## Cluster profile · Keep infrastructure settings in the cluster

Propose a well-known ConfigMap in a protected platform namespace. The platform owns the sole write path. Application repositories reference a logical target. They do not duplicate each cluster's infrastructure settings. This example shows two JSON values inside one Kubernetes ConfigMap, with illustrative timestamps.

```yaml
apiVersion: v1
kind: ConfigMap
metadata:
  namespace: apsides-system
  name: apsides-environment
data:
  profile.json: |
    {
      "schemaVersion": 1, "profileRevision": 17,
      "clusterBinding": "stg-eu", "region": "eu",
      "routing": {
        "dnsZone": "eu.staging.example.com",
        "ingressClasses": ["nginx-internal"],
        "defaultClass": "nginx-internal", "tlsProfile": "staging"
      },
      "scaling": {"mode": "fixed", "min": 2, "default": 2, "max": 6}
    }
  observations.json: |
    {
      "profileRevision": 17, "observedAt": "2026-01-02T12:00:00Z",
      "nodesTotal": 5, "nodesReadySchedulable": 4
    }
```

### Keep facts, constraints and live signals distinct

- **Stable configuration** includes zone, available ingress or Gateway classes, chosen defaults, TLS policy reference, scaling mode, floors and ceilings. Verify class availability, zone authorization, TLS eligibility and bounds. Restrict changes using RBAC and admission. Reject unrecognized versions, duplicate or unknown keys, missing fields, invalid quantities, unapproved modes and out-of-policy values.
- **Volatile observations** include fresh node and capacity summaries from a trusted platform publisher. Validate clock skew, age and association with the profile. Use them for triage and preflight. A node count alone cannot predict placement. Check resource requests, allocatable headroom, quotas, taints, topology, pending work and rollout surge. Confirm actual scheduling and readiness.
- **No authority in data.** No secrets, kubeconfig, executable fragments, endpoints for cluster authentication, trust roots, arbitrary targets or permissions. A claimed cluster binding is only a cross-check. Limit size well below the Kubernetes 1 MiB ceiling. Keep raw telemetry and sensitive inventory outside the ConfigMap.

## Enrich the manifest without live reads in TypeScript

**Onboarding.** A trusted discovery job authenticates to a pre-enrolled endpoint using a short-lived read identity. Verify independent cluster identity before reading the named profile. Check platform writer protections, namespace isolation, available APIs, route ownership and quota policy. Record the accepted profile UID and revision in protected state. Missing configuration blocks onboarding. Provide a diagnostic with target, field, reason and owner.

**Triage.** Offer a read-only comparison of the last approved profile, live configuration, compiled values and observed workload. Show which source supplied each field, when capacity was sampled, the last successful generation and what is holding progress. Redact sensitive or tenant-external data. Never execute repository code with the reader identity.

**Pre-deployment.** Read the canonical object again. Validate it against the platform registry, permitted schema and monotonic revision history. Reject wrong identity, rollback, same-revision content changes and unauthorized object replacement. Preserve a signed snapshot with cluster, target, UID, schema, revision, canonical stable digest, capture time and opaque resourceVersion. Record observations separately. Store signed evidence and approved artifacts by digest for audit, reconstruction and rollback.

### Proposed typed build contract

Give the credential-free compiler only allowlisted, schema-validated, stable values as a new locked input. This is proposed TypeScript pseudocode. The trusted validator independently checks the emitted IR, manifests and routing request against the approved inputs.

```typescript
function configureShop(target: ShopTarget, profile: ClusterProfile) {
  const route = profile.routing
  return {
    hostname: validatedHost(target.dnsLabel, route.dnsZone),
    ingressClass: route.defaultClass,
    replicas: checkedFixedReplicas(target.requestedReplicas, profile.scaling)
  }
}
```

For the fixed-size example, an omitted request uses the profile default. An explicit out-of-range request fails. For autoscaling, delegate replicas to the scaling owner and reject unsupported delegation in the native track. Never infer replica count directly from node count.

**Output.** Compile the Deployment and Service, plus application settings such as the public URL. Emit a separate reviewed routing request for the platform owner until equivalent native support is qualified. Only target-relevant stable fields enter generation of desired objects. A changing timestamp, resourceVersion or node sample must never roll a workload. Preserve the full audit binding outside reproducible build bytes.

## Read access, drift and activation races

### Controller access inside the existing namespace boundary

The [current IR](https://github.com/rawkode/apsides/blob/7fa5322edc94879be5a3e15b511c149ba49953d7/docs/reference/IR-CONTRACT.md) restricts observations to the workload namespace. A narrow platform publisher therefore projects the permitted profile and relevant observations to a reserved, read-only ConfigMap in each enrolled workload namespace. Keep the canonical source in the platform namespace.

Grant only named read access with exact-name selectors for list/watch. Protect both objects against application, handler and runtime writes or replacement, including through admission. Sign the projection over source UID, revision, digest, epoch, expiry, domain, namespace UID and target. Protect the expected projection UID separately. Verify in trusted native code, outside the handler. Verify integrity and freshness against protected bindings. No runtime Node listing, cross-namespace discovery or handler credential is needed. Test attempted spoofing and a lagging projection.

The local controller reads the projection for diagnostics and safety checks. Compare its stable digest with the active generation. Keep it outside automatic rollout inputs. A change prompts an external plan and review. This requires an explicit implementation of status and safety checks. An observed ConfigMap alone does not add those semantics.

### What happens when the profile changes?

| Situation | Required response |
|---|---|
| Telemetry refresh only | Refresh preflight evidence. Do not change desired manifests. Expired required telemetry blocks advancement. |
| Stable field changes after review | Invalidate the affected target plan. Show a field-level diff, recompile and require review. No in-place post-approval patching. |
| Missing, untrusted or replaced profile | Block new dependent work. Alert the platform owner. Require explicit re-enrollment for replacement. Never fall back to another cluster. |
| Drift after deployment | Keep serving the existing workload where safe. Continue independent reconciliation. Hold dependent mutations and promotion until fresh, authorized evidence returns. |
| Previous release requested | Retrieve the original inputs and compare them with current platform constraints. Require a newly approved generation. Never restore obsolete infrastructure policy by reverting the app. |

**Close the race across a shared profile.** A read followed by a write is not atomic. Use a protected profile-wide epoch. Serialize enrollment, retirement and stable publication. Before publication, freeze membership and fence and drain all affected activations and profile-dependent writes across enrolled targets. Enforce this on every writer. Fail closed on uncertainty. Resume each target only against its verified current projection and approved generation after rechecking the live source. Independent reconciliation and telemetry refreshes can continue.

**Drill.** Run PR 142 and 143 on one cluster while PR 144 enrolls. Change the zone mid-activation and delay one projection while its old signature remains valid. Model and inject crashes at each boundary. No stale writer, enrollment or activation may escape the fence.

## The CI contract and promotion order

**Resolution.** Resolve application defaults → environment intent → target request → permitted preview values with explicit per-field rules. The platform registry constrains each step. Cluster facts fill infrastructure fields and cannot be overridden through this merge. Reject missing or unknown fields, ambiguous sources, empty target selections, cycles, duplicate identities and hostname collisions.

Freeze the catalog selection, graph, source revisions and target inputs. Show effective and overridden values, permissions and deletions in each review. Bind approval to the catalog, profile, resolved inputs, IR, artifact and surface digests. A changed target set or effective configuration requires renewed review. The same application digest can yield separate controller digests.

**External deployment.** A protected workflow verifies signed artifacts and approvals. For each approved target exchange CI OIDC identity for short-lived, least-privilege access through a trusted provider. Verify issuer, audience, subject, repository, protected workflow, ref and environment policy. No stored deploy keys, broad kubeconfigs or privileged execution of PR code. Pin endpoint and CA from the platform mapping and verify independent cluster identity, domain, namespace, generation preconditions and reviewed digests before writes. Reject a mismatched target. Keep separate access for routing, runtime and cleanup. Record per-target receipts including expected and observed revisions, evidence, actor and outcome.

**Promotion and recovery.** Start with QA → both staging targets → pre-production → approved production. Require fresh health, TLS and routed service identity checks for every required target and the same candidate before advancing. Use bounded parallelism, serialized per-domain transitions and persistent per-target progress. A partial staging failure blocks the next wave. Resume only incomplete targets after reverification, rechecking healthy peers. Superseded runs cannot overwrite newer activations. Roll back through an approved new generation per affected target. Make no cross-cluster atomicity assumption.

Require observed candidate identity and target-specific configuration evidence on every edge of the same frozen graph used by CI, integrations and Quint. Hold on incomplete or stale evidence. Record durable intent and completion with an independent audit checkpoint. Retain rollback dependencies until the rollback window ends.

### Recovery and availability

If CI fails during steady state, active controllers keep reconciling. A transition interrupted after quiescence may leave reconciliation paused. Monitor the scheduled audit and deployment deadlines independently. Provide an operator recovery procedure through the same policy and approval gates. Distinguish unavailable CI from unhealthy workloads. Never rely on expired credentials or lease timeouts to prove a writer stopped.

## TypeScript decisions and authorized effects

Preserve the [v0.3 contract](https://github.com/rawkode/apsides/blob/7fa5322edc94879be5a3e15b511c149ba49953d7/docs/reference/SPEC.md) for the initial release. One workload namespace per domain, fixed names, finite validated IR, bounded runtime. No shell, dynamic plugins, arbitrary targets, runtime RBAC changes, business-event engine or automated database failover. A future expansion needs a separate specification and threat review.

1. **Observe.** An authenticated, tenant-scoped adapter converts private metrics, registry data or scheduled observations to one consistent, non-sensitive ConfigMap snapshot. Validate schema, provenance, source, sequence, subject digest and collection time. Isolate writers, reject replay and cross-tenant data. Keep private endpoints and credentials outside the sandbox.
2. **Decide.** Reuse `<On>`, a source-locked module export, `HandlerEvent`, `useHandlerOutput` and `apsides.writeOutput`. Factor pure TypeScript policy functions with captured fixtures. Use one versioned output ConfigMap per coupled result, one handler writer and a strict schema. Separate native configuration data from advisory decisions. Never trigger a rollout on a changing timestamp or a hold decision. Keep Secret inputs opaque on the native path only. Retain sandbox limits and reviewed HTTPS hosts. Use non-sensitive endpoints and enforce read-only methods at the endpoint. Host allowlisting alone cannot do this.
3. **Act.** Native `rolloutOn` may change only its declared target. Everything else starts as an untrusted proposal. A separately authorized, purpose-specific integration can open a reviewed Git change or invoke a preapproved operation. Bind each proposal to domain, active generation, subject, input revision, evidence expiry, policy version and intended operation through verified metadata. Recheck independently against trusted sources, policy, approval and target immediately before action. Never trust arbitrary handler-supplied targets, evidence or commands. On missing, stale, conflicting or unverifiable evidence, hold and alert. Enforce expiry independently even when no new event arrives. Record the outcome.
4. **Reconcile.** One lifecycle owner per object, one writer per field. Omit delegated fields such as HPA replicas. For native mutations recheck protected activation, claims, UID and resourceVersion, including conditional absent-only create and UID-safe cleanup. Block conflicts and same-name replacements. No automatic adoption or forced takeover. Require proof of predecessor termination and in-flight request drain before transfer. Respect finalizers and approved delete/orphan decisions. Rollback creates a new generation.

Reuse these boundaries in the compiler, Rust runtime, deployment job and adapters. Extend the reviewed surface, diff, permissions and tests before adding any new native effect. Keep external actor permissions and indirect effects explicit in a linked deployment review. Avoid a generic privileged executor.

### Two delivery contracts

- **Snapshot (S)** means the latest observation wins. Handlers run serially, coalesce revisions, retry and may repeat after restart. A→B→A can reuse an ID. Multi-output commits can be partial. A missing source may leave a previous result visible. Use one decision record and validate freshness at consumption. Never infer event history from a watch.
- **Occurrence (E)** means each accepted request matters. Use an external durable inbox before acknowledgement, authenticated source-scoped occurrence IDs, bounded retention and replay protection, per-subject ordering, backpressure, checkpoints, bounded retries with jitter and a dead-letter path. Where using a snapshot bridge, publish one outstanding request per lane, include its unique ID in the input and result, and advance only after durable matching completion. Test crash and replay at every boundary. Require sink-enforced idempotency or conclusive read-back before repeating an uncertain action. Otherwise stop for intervention. No exactly-once claim.

## Examples 1–6 · Analysis and delivery

Each row requires a runnable locked TypeScript function and TSX wiring, input/output fixtures, ownership diagram, prerequisites, negative case, recovery instructions and a recorded result. Label **native**, **advisory**, **partner-executed** or **research** per tested path. A partner owns its own side effects. The last two scenarios stay advisory or in isolated simulations until separately approved.

| Stage | Scenario and input | Custom TypeScript decision | Executor and decisive test |
|---|---|---|---|
| 1 | 1. Reactive configuration · S · settings change | Validate and normalize effective feature flags | Native rollout on derived data. Different inputs with identical normalized data cause no effective configuration change, additional Deployment mutation or rollout. Allow output revision checkpoints. Verify quiescence after convergence and restart. Reject invalid input and retain known-good data with a visible error. |
| 1 | 2. SLO monitoring · S · metrics snapshot | Compute short- and long-window burn rates against a release-specific baseline, check minimum samples and dwell | Advisory only. Freeze on burn, hold on stale, missing or inconclusive data. Stop the collector and verify expiry still blocks promotion. |
| 2 | 3. Supply-chain policy · S · refreshed artifact evidence | Evaluate provenance requirements, vulnerability thresholds and exception expiry | Independent verifier checks signatures and current evidence. A revoked digest cannot advance even with an old approval. |
| 2 | 4. Kargo-style promotion · E · release request | Choose an eligible immutable digest and next environment using test history and SLO policy | Use the frozen graph. QA → both staging targets → pre-production → approved production. Reject a skipped gate. Require approved predecessor evidence for the same digest. Duplicate requests cannot advance two stages. |
| 3 | 5. Blue-green · S · candidate status | Compare readiness, smoke tests and service error rates | One routing owner switches to a predeclared candidate after fresh checks. Verify observed route and real requests, retain blue and rehearse rollback under load. |
| 3 | 6. Progressive canary · S · analysis window | Compare stable and candidate latency and errors with sample and dwell gates | One rollout controller owns weights. Test 5/25/50/100%, route acknowledgement, actual traffic, hold on uncertainty and verified abort to stable. |

**First pair.** Start with the native configuration example and the advisory SLO decision. Show a real rollout and a dry-run promotion hold. Partner automation follows only after its authority, durable delivery and recovery tests pass.

## Examples 7–12 · Operations and orchestration

Stage 0 tests the inventory and preview lifecycle with fixtures and isolated targets. Stage 4 adds the programmable PR integration. S denotes snapshots and E denotes durable occurrences.

| Stage | Scenario and input | Custom TypeScript decision | Executor and decisive test |
|---|---|---|---|
| 4 | 7. Preview environments · S · current PR inventory | Select a permitted preview profile and desired presence | Isolated provisioner handles reviewed per-PR deployments and UID-safe cleanup. Relist after missed close, reject stale reopen and untrusted PR privilege escalation. |
| 4 | 8. Capacity planning · S · calendar and load | Calculate bounded capacity with cooldown and availability floors | Git change to the sole scaling policy owner. Check missed schedules, recovery before demand and no conflict with HPA. |
| 5 | 9. Incident response · E · alert occurrence | Correlate sanitized diagnostics with releases, deduplicate and classify | Incident integration creates one case and gates a fixed remediation. Replay an alert and interrupt acknowledgement without duplicating remediation. |
| 5 | 10. Database migration · E · release request | Evaluate schema compatibility and expand–contract sequencing | Dedicated migration runner locks by database and records migration version and checksum. Require tested restore, separate destructive approval and operator review of ambiguous completion. |
| 6 | 11. Regional failover · S · health and replication | Recommend hold or failover against agreed recovery time and data-loss limits | Advisory. Simulate partitions and failback. Require independently enforced old-primary fencing, drain and replication evidence before any future promotion. Lease expiry is insufficient. |
| 6 | 12. Brigade-style workflows · E · authenticated webhook | Choose allowed branches and aggregate results into a compensation decision | Research with an external durable workflow engine. Exercise parallel fan-out, join, retry exhaustion, restart, safe compensation and manual recovery. |

**Design limit.** The final two scenarios remain advisory or in isolated simulations. A separate design and threat review precedes any expansion of the native execution model. A partner demonstration does not establish native workflow capability.

## Stage 0 · Acceptance and Quint verification

**Stage 0.** Establish the environment catalog, resolver, external deployment and wave recovery contracts above. Prove the two staging targets and isolated preview identities first. Inventory the compiler, IR, generated requests, Rust controller, deployment protocol and current acceptance gaps. Record actual writers and failure modes. Establish baseline measurements and a versioned test matrix. Agree numeric availability, latency, recovery, resource and retry budgets per profile before testing. Model the first two examples and run upstream fixture analysis alongside them. Repeat the gates below for every new stage.

### Environment and deployment tests

- Resolve the matrix twice identically. Change one staging hostname and verify only that target's effective configuration changes. Exercise distinct routing, certificates, replica counts and externally observed service identity in both staging clusters. Verify production is untouched.
- Deny wrong-cluster credentials, stale plans, untrusted forks, expired tokens and attempts to promote from only one staging success. Interrupt CI mid-wave, exercise local reconciliation, then resume without repeating completed transitions.
- Exercise concurrent PR creation, updates, missed close, close/reopen and expiry. Reconcile from authoritative PR inventory. Verify isolated routes and UID-safe retirement, including DNS and certificates, without deleting a replacement or affecting another PR. Load-test a predeclared concurrency budget.
- Extend Quint with catalog selection, approval binding, per-target activation, stale-run rejection, partial wave recovery and preview replacement. Replay failures against the deployer. Live OIDC and multi-cluster evidence are mandatory for these claims. A local matrix simulation cannot qualify them.

### Quint and implementation correspondence

- Model observations, queues, activation, identity replacement, output commit, crash/relist and recovery. Add promotion, traffic, durable handoff and fencing models before their respective stages. Treat TypeScript choices, API results and network outcomes as nondeterministic. Test policy arithmetic separately.
- **Safety** requires authorized writes only, no mutation of replacement UIDs, no progress on expired evidence, approved stage ordering for the same digest, valid requested route totals, and no second irreversible effect on ambiguous recovery. Check readiness evidence at cutover. Continuous availability requires live measurement.
- **Progress** assumes stable inputs, fair scheduling, compatible writers, available capacity and eventually successful dependencies. Check quiescence after convergence. Under persistent failure require bounded request rates and visible blocked status. Separate temporal claims from finite recovery tests.
- Pin Quint and backend versions in CI. Publish model bounds, fairness assumptions, seeds, commands, pass/fail/unknown and coverage of successful and failing paths. Distinguish simulation, bounded verification and any actual temporal proofs. Exercise a deliberately broken guard to confirm each critical property catches a violation. Map transitions to observable implementation events. Replay counterexamples against Rust or the owning adapter with fault injection and selected real-cluster cases. Block enablement on mismatches or inconclusive required checks.

**Profile model.** Include shared-profile enrollment and fencing across both previews, stale or replaced projections, publication during activation, approval invalidation, delayed messages and identical telemetry refreshes. Verify the common promotion graph rejects skipped pre-production, old health and changed candidate digests. A useful first bounded model has two staging targets, two candidate revisions, one interrupted transition and a competing publisher. Grow bounds before making stronger claims.

## Compatibility with real GitOps pipelines

Use two independent tracks. **Native import** is a proposed build-time experiment. Lock inputs, render twice offline, compare canonical objects, preserve all semantics or reject the whole input with source diagnostics. Reject unsupported hooks, managed Secrets, cluster scope or unrepresentable fields. **Coexistence** runs real controllers on disposable clusters. Argo CD or Flux owns its release. Apsides owns disjoint resources and may propose a reviewed Git update. Verify an actual handler-driven change through each owner and wait for observed convergence. A CI deployment job and a GitOps pull reconciliation are distinct results.

| Pinned upstream fixture | First experiment |
|---|---|
| [Argo CD examples · 8088f4c](https://github.com/argoproj/argocd-example-apps/tree/8088f4c0d970abb09e250248cc97e35623447cb5) | Isolate the `apps/` entry for `helm-guestbook/`. Test self-heal and prune without ownership conflict. Use `helm-hooks/manifests.yaml` as an explicit negative native-import case. |
| [Flux Kustomize Helm · 4f1a5b1](https://github.com/fluxcd/flux2-kustomize-helm-example/tree/4f1a5b1051b469108d1bdf0ebec6c814427e3834) | Adapt `.github/workflows/e2e.yaml` for staging and production overlays. Exercise Podinfo, Redis, Gateway API and Envoy, HelmRelease readiness and routed requests. Test a gated promotion and rejection. |

Keep upstream sources intact. Version overlays separately and resolve branches, chart ranges, dependencies, images, actions, tools and cluster versions to immutable pins. Report upstream and adapted results separately. Expand to Flux multi-tenancy, cert-manager, Prometheus, Grafana and External Secrets as operator/coexistence tests, plus ingress-nginx as an offline legacy fixture. Record render, import, sync, upgrade, drift, conflict, restart, rollback and teardown separately as passed, failed, rejected by design or untested. Require zero silent omissions, forced takeovers or persistent reconciliation fights.

### Partner acceptance boundaries

Run the partner's actual renderer, controller and application traffic checks. Collect source revision, values digest, acceptance conditions, target generation and application-reported configuration. Compare the observed deployment with both the plan and server dry-run. Make platform dependencies explicit. Treat an unsupported dependency, unstable chart or unreachable image as a recorded result.

Exercise both staging profiles using the same application revision. For partner-owned resources, compare observed partner state against the reviewed Git change. For the native track, verify the generated request plan and dry-run against the approved IR. Never run two lifecycle owners against the same resource to claim compatibility.

## Release decision and first deliverable

Ship only qualified capabilities for an explicit Kubernetes, admission, networking and storage profile. A failed partner experiment cannot qualify that integration. It need not block an isolated native release. The [current status](https://github.com/rawkode/apsides/blob/7fa5322edc94879be5a3e15b511c149ba49953d7/docs/reference/STATUS.md) describes limited kind v1.34.3 evidence. [Fixture-mode tests skip handler execution](https://github.com/rawkode/apsides/blob/7fa5322edc94879be5a3e15b511c149ba49953d7/docs/guides/event-handlers.md). Reconcile the upstream Flux workflow's v1.36.1 node choice explicitly. A version floor grants no qualification.

- **Build and security.** Require reproducible artifacts, SBOM, digest-pinned images, trusted provenance, release signing after acceptance and signature verification before deployment. Bind approval to the verified surface and generation. Separate build, short-lived OIDC deployment, runtime, adapter and cleanup identities. Test actual additive RBAC, admission, indirect workload privileges and tenant isolation. No standing cluster-admin dependency.
- **Live execution.** Run the release candidate in production mode on full clusters for every claimed profile. Verify sandbox lockdown, controlled HTTPS success, independently enforced egress, denied private and cross-tenant access, tamper and replay rejection, denied writes and redaction. Use separate synthetic fixtures and report real application tests distinctly.
- **Recovery.** Inject concurrent writers, activation races, watch expiry, UID replacement, delayed finalizers, partial commits, interrupted external effects, process and node loss, storage faults and state corruption. Demonstrate safe restoration or a visible hold with an exercised operator runbook. Require zero unauthorized mutations and zero repeated irreversible actions in these tests.
- **Operations.** Correlate domain, generation, decision and effect in redacted audit logs and traces. Monitor lag, conflicts, retries, holds and rollback outcomes. Measure CPU, memory, watch count, API load, queue latency, build time and recovery at increasing domain counts and during relist storms. Publish measured results against the predeclared budgets, remaining risks and rollback procedure.

**First deliverable** · Include the resolved target matrix, per-target diffs, receipts and a staging interruption drill. Demonstrate one effective configuration change causing a rollout. Replay the identical input after convergence, then submit a distinct edit with equivalent normalized data. Neither may change effective configuration, mutate the Deployment or trigger another rollout. Allow necessary output revision checkpoints and verify quiescence across restart. Stop the metrics publisher and verify the independent gate blocks a dry-run promotion after evidence expires. Include the Quint traces, live handler evidence and the two upstream compatibility reports. Keep later automation disabled until its own gates pass.

**Accountability.** Platform engineering owns enrollment, profile policy and admission. Delivery engineering owns the matrix, federation, audit and recovery. The compiler team owns deterministic inputs and preview parity. Runtime maintainers own observed state, effect limits and recovery. SRE owns operational budgets, route checks and drills. Require independent security and verification review before widening authority.

**Sequence.** Freeze the target contracts and failure expectations first. Demonstrate discovery, review and recovery in staging before any production access. Advance stages only on recorded evidence. Record unsupported scenarios and the control that keeps each disabled.

## Field guide A · Promotion and fleet failures

**How to use this register.** Each row is a proposed regression test and a required response for the applicable capability. The linked reports describe upstream experiences. Documentation describes specified behavior. Neither establishes prevalence or a defect in the current version of any project. Reproduce on a pinned version or simulate the failure contract and label the distinction. No test in this register is claimed as passed.

| Report and failure | Required behavior and decisive experiment |
|---|---|
| A1 · [Argo CD #29410](https://github.com/argoproj/argo-cd/issues/29410) · Previous release still green | Deliver old Healthy status after changing the desired revision. Require matching observed commit, artifact, effective target digest and fresh health for both staging targets. Pre-production must remain blocked. |
| A2 · [Kargo #5475](https://github.com/akuity/kargo/issues/5475) · Two sources share a repository URL | Identify sources by unique ID and path or chart. Change one revision in a multi-source build. Reject ambiguous source matches and incomplete updates. Compare the entire resolved source vector. |
| A3 · [Kargo #5761](https://github.com/akuity/kargo/issues/5761) · Concurrent merges move the base. [Upstream fix](https://github.com/akuity/kargo/pull/6490) | Race two domains on one branch. Recompute against the new base and verify the merged commit. Retry transient errors within budget. Hold conflicts and renew approval if the effective plan changed. |
| A4 · [Flux #1712](https://github.com/fluxcd/kustomize-controller/issues/1712) · Dependency cycle affects unrelated workloads | Reject cycles before scheduling. Inject stale Ready status on a shared source. Require unaffected domains to progress independently and recover missed events by periodic comparison. |
| A5 · [Argo CD #19816](https://github.com/argoproj/argo-cd/issues/19816) · One unreachable cluster exhausts resources | Disconnect one API during fan-out. Apply per-cluster backoff, timeouts, concurrency caps and retry budgets. Measure memory and latency on healthy peers. Keep the dependent wave blocked. |
| A6 · [ExternalDNS #6309](https://github.com/kubernetes-sigs/external-dns/issues/6309) · Rejected HTTPRoute can lose DNS under sync policy | Use a stable, independently owned DNS target. Force candidate rejection during cutover. Check authoritative DNS, TLS, requests to the intended revision and recovery under rollback. |
| A7 · [Argo CD #28929](https://github.com/argoproj/argo-cd/issues/28929) · Rename can lead to unintended prune | Identify targets independently of directory paths. Rename a folder, simulate empty discovery and retry a bulk sync. No namespace or workload removal without an authorized retirement plan. |
| A8 · [Argo CD #31448](https://github.com/argoproj/argo-cd/issues/31448) · Pagination hides an open PR | List 101 PRs while one closes. A missing page entry never authorizes cleanup. Confirm authoritative PR state and lifecycle identity directly. Fail closed on API errors. Verify the unrelated volume survives. |

## Field guide B · Configuration and ownership

| Source and failure | Required behavior and decisive experiment |
|---|---|
| B1 · [Argo CD #11129](https://github.com/argoproj/argo-cd/issues/11129) · Preview request and [maintainer discussion](https://github.com/argoproj/argo-cd/issues/11129#issuecomment-3014796236) | Show generated resources, removals, winning values and overridden origins. Hold Git constant and vary cluster capability. Compare preview against pinned partner rendering and server dry-run. Report admission changes separately. |
| B2 · [Flux substitution rules](https://github.com/fluxcd/kustomize-controller/blob/main/docs/spec/v1/kustomizations.md#L811-L833) · Undefined input becomes empty | Omit the staging zone, collide two sources and include literal shell variables. Reject required omissions and unspecified precedence. Preserve intended literals and show their origin. |
| B3 · [Flux Helm values](https://github.com/fluxcd/helm-controller/blob/main/docs/spec/v2/helmreleases.md#L550-L570) · Unexpected precedence | Exercise a missing optional reference, a present reference with missing key, and a targetPath overriding inline values. Compare actual render to reviewed values. Reject silent overrides. |
| B4 · [Argo CD Helm](https://github.com/argoproj/argo-cd/blob/master/docs/user-guide/helm.md#L683-L702) and [immutable inputs](https://github.com/argoproj/argo-cd/blob/master/docs/user-guide/best_practices.md#L57-L78) | Test a random template and an upstream change with identical local Git. Pin dependency digests, render offline twice and reject unstable output. Two identical renders alone cannot prove determinism. |
| B5 · [Argo CD sync options](https://github.com/argoproj/argo-cd/blob/master/docs/user-guide/sync-options.md#L445-L475) · Shared writers | Change HPA replicas during sync. Ignoring a diff alone is insufficient. Omit delegated fields on actual writes and verify the scaler remains owner. Reject conflicting lifecycle claims. |
| B6 · [Argo CD diffing](https://github.com/argoproj/argo-cd/blob/master/docs/user-guide/diffing.md#L1-L14) · Mutations look like drift | Inject an approved sidecar and reorder HPA metrics. Normalize only specified semantics. Confirm reconciliation settles and still detects unauthorized image changes. |
| B7 · [Kubernetes ConfigMap delivery](https://github.com/kubernetes/website/blob/main/content/en/docs/concepts/configuration/configmap.md#L193-L208) · Ready with stale config | Test eventually updated volumes, environment variables requiring restart and subPath mounts without live updates. Check application-reported config digests on each replica before advancing. |
| B8 · [Flux #1180](https://github.com/fluxcd/kustomize-controller/issues/1180) · [Maintainer explanation](https://github.com/fluxcd/kustomize-controller/issues/1180#issuecomment-2862687107) of early config pruning | Fail a rollout and recreate an old Pod. Require original configuration to remain available through the rollback window or prove restoration first. Withhold restart-safe rollback claims otherwise. |

## Field guide C · Trust and recovery

| Source and failure | Required behavior and decisive experiment |
|---|---|
| C1 · [GitHub privileged workflows](https://github.com/github/docs/blob/main/content/actions/reference/security/secure-use.md#L109-L123) | Submit a fork altering scripts, cache and build artifacts. No privileged checkout or execution. Verify reviewed source and protected build provenance. Never promote a PR artifact based only on its name. |
| C2 · [GitHub OIDC claims](https://github.com/github/docs/blob/main/content/actions/reference/security/oidc.md#L123-L147) | An environment subject alone does not establish branch context. Test the wrong ref, event and workflow with the same audience. Require independent environment protection and supported claim checks. |
| C3 · [Argo CD cluster parameters](https://github.com/argoproj/argo-cd/blob/master/docs/operator-manual/applicationset/Generators-Cluster.md#L172-L235) | Cluster metadata can influence revision selection in some designs. Inject a production target, alternate commit, out-of-zone host and wider permissions into staging facts. Reject all before deployment. |
| C4 · [Kubernetes RBAC](https://kubernetes.io/docs/reference/access-authn-authz/rbac/#referring-to-resources) · Name restrictions on create | Reserve projection names in compiler and admission. Race forged creation during absence using actual runtime credentials. Reject it and a valid signed copy replayed across namespaces. |
| C5 · [Argo CD #16193](https://github.com/argoproj/argo-cd/issues/16193) · [Patched advisory](https://github.com/argoproj/argo-cd/security/advisories/GHSA-47g2-qmh2-749v) | Send synthetic secret markers through rejected imports and partner errors. Require zero raw or encoded values in logs, plans, artifacts, status and traces. Return identity and field path only. |
| C6 · [GitHub scheduled workflows](https://docs.github.com/en/actions/how-tos/troubleshoot-workflows) | Kill CI after the old controller is quiesced, skip scheduled recovery and expire credentials. Use an independent missed-deadline alarm and a scoped recovery procedure. Require proof of predecessor drain. |
| C7 · [etcd recovery](https://etcd.io/docs/v3.5/op-guide/recovery/) and [TUF rollback protection](https://theupdateframework.github.io/specification/latest/) | Restore mutually consistent but old registry and audit backups. Compare with independent protected checkpoints of authorization, facts and audit heads. Fence writes until reconciled. Rebuild stale caches. |
| C8 · [Kubernetes audit](https://kubernetes.io/docs/tasks/debug/debug-cluster/audit/) · Delivery gaps | Persist transition intent first. Overflow the audit sink and kill CI after API acceptance. Detect evidence gaps, use conditional read-back and durable receipts, and never duplicate an uncertain irreversible operation. |

TUF provides a design analogy for rollback protection. It does not establish Apsides compliance. Partner fixes and version-specific incidents remain useful fault scenarios without assuming affected versions are deployed.

## Field guide D · Cluster facts and compiler acceptance

| Source or constraint | Required behavior and decisive experiment |
|---|---|
| D1 · [ConfigMap limits](https://kubernetes.io/docs/concepts/configuration/configmap/) and [API validation](https://v1-34.docs.kubernetes.io/docs/reference/using-api/api-concepts/#field-validation) | Kubernetes treats the embedded JSON as string data. Independently reject duplicate keys, unknown schema versions, inconsistent revisions, oversized payloads and unsafe values. Exercise old readers during upgrade and rollback. |
| D2 · [Node allocatable](https://kubernetes.io/docs/tasks/administer-cluster/reserve-compute-resources/#node-allocatable) and [scheduling constraints](https://kubernetes.io/docs/concepts/cluster-administration/node-autoscaling/) | Give two clusters equal node counts but different eligible capacity. Fragment resources and taint a node. A fresh preflight check must surface risk. Actual scheduling and readiness still gate progress. |
| D3 · [Ingress guidance](https://kubernetes.io/docs/concepts/services-networking/ingress/#default-ingress-class) and [v1.34.3 admission source](https://github.com/kubernetes/kubernetes/blob/v1.34.3/plugin/pkg/admission/network/defaultingressclass/admission.go) | Docs warn of rejection with multiple defaults while the pinned plugin chooses the newest. Never rely on implicit selection. Test no default and two defaults. Name the approved class explicitly and verify the controller serves the correct certificate and backend. |
| D4 · [HPA guidance](https://kubernetes.io/docs/concepts/workloads/autoscaling/horizontal-pod-autoscale/) | Move from fixed replicas to autoscaling through a reviewed handoff. Measure availability and detect a drop to one replica or competing writes. Treat unsupported ownership transfer as blocked. |
| D5 · [Apsides input validation](https://github.com/rawkode/apsides/blob/7fa5322edc94879be5a3e15b511c149ba49953d7/crates/compiler-core/src/validate.rs#L402-L422) and [handler inputs](https://github.com/rawkode/apsides/blob/7fa5322edc94879be5a3e15b511c149ba49953d7/crates/runtime/src/handlers.rs#L78-L156) | Handler data alone cannot identify a replacement object. Replace the projection with identical data but a new UID. Require native verification to stop dependent operations, including after restart. Test denied broad list/watch and expiry without events. |
| D6 · [SLSA build provenance](https://slsa.dev/spec/v1.2/build-provenance) | Enumerate all compile inputs explicitly. Refresh capacity samples and confirm byte-identical artifacts. Then lower available capacity. The build stays the same while the deployment decision changes. |

### Evidence to publish

For each applicable case retain the fixture version, exact tool and node versions, target profile, expected result, observed result, raw evidence location, redacted summary and responsible owner. Record a failed, skipped or untested case honestly. Pin documentation revisions when turning guidance into executable fixtures. Revisit reports on each supported version change and track new incidents alongside this register.
