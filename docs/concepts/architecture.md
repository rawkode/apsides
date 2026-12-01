---
title: Architecture
description: How Apsides separates build-time declarations from runtime Kubernetes authority.
---

Apsides separates build-time authoring from runtime authority. TypeScript produces
data. Rust validates that data, derives the allowed effects and performs the
Kubernetes operations.

<div class="architecture-flow">
  <div><strong>Authoring</strong><span><code>@apsides/kubernetes</code> builds a domain, resources, observations, reactions and event handlers.</span></div>
  <div><strong>Compiler</strong><span>Oxc, Rolldown, restricted Deno evaluation and Rust validation emit canonical IR.</span></div>
  <div><strong>Release</strong><span>A native binary, OCI image, SBOM and compiler closure are bound together.</span></div>
  <div><strong>Runtime</strong><span>The controller reconciles only its compiled plan with RBAC derived from its capabilities.</span></div>
</div>

## Build-time TSX

The authoring program composes TSX components into a fixed graph. Observation
hooks declare inputs, and resource props declare desired state and rollout dependencies. It cannot make Kubernetes calls,
read arbitrary files, use the network, inspect environment variables or supply
runtime callbacks. The supported source path type-checks the declared closure,
runs independent bundle and evaluation passes, and then validates the emitted
IR in Rust.

This is deliberately smaller than general React or an unrestricted Kubernetes
SDK. Unknown fields and unsupported resource shapes fail compilation.

An `<On>` element names an event handler: a locked TypeScript module export
with declared inputs, HTTPS egress hosts and output `ConfigMap`s. The compiler
bundles the module and records its digest; it does not run it. See
[Event handlers](/guides/event-handlers/).

## Compiler and release boundary

The compiler produces canonical resource and reaction plans, capabilities,
source maps and scenario requirements. A complete build also produces a Linux
controller binary, OCI archive, SBOM and compiler closure.

Local artifact verification checks integrity and recomputes the plan.
`aps deploy` compiles and builds the program, delivers the image to the cluster
and applies the controller; see [Build and deploy](/guides/build-and-deploy/#deploy).

## Runtime boundary

The controller cannot expand its resource set. It uses strict Kubernetes
Server-Side Apply only. There is no client-side apply, merge patch, strategic
merge patch, full-object replacement or delete/recreate fallback for
managed-resource reconciliation.

The only code the controller runs besides its own is the set of declared
event handler bundles embedded in its binary, checked against the digests in
its validated IR at startup. Each invocation runs in a fresh V8 isolate from
the `engine` crate, with no filesystem, no Kubernetes credential, bounded time
and memory, and three operations: HTTPS `fetch` to the handler's declared
hosts, `writeOutput` to its declared outputs, and `log`. Handler output writes
use their own field manager and the same authority checks as reconciler
writes.

`aps deploy` gives the controller a ServiceAccount and one Role per namespace
holding exactly the RBAC rules derived from its capabilities; the controller
does not manage RBAC or upgrade itself. It creates declared objects that are
absent and updates only objects it already owns through its field manager.

In production the controller authenticates with its in-cluster ServiceAccount
token, which the Kubernetes client refreshes as the kubelet rotates it. Fixture
mode reads a kubeconfig instead. V8's random number generators are seeded from
the `getrandom(2)` system call rather than `/dev/urandom`.

## Policy and force

SSA force defaults to `false`. Authors may set a domain default with
the Controller `force` prop and override it with an individual resource
component's `force` prop. Compilation records the effective value and emits
an exact `force-apply:<Kind>/<namespace>/<name>` risk in the surface, where
`aps diff` and its review policy can flag it.

Force transfers SSA field ownership. It does not bypass lifecycle policy or
finalizers.

## Crate ownership

| Package | Responsibility |
| --- | --- |
| `compiler-core` | strict IR validation, canonical identity, capabilities and policy checks |
| `runtime` | native fixed-plan reconciliation, handler dispatch and output commit, and controller startup |
| `engine` | the embedded `deno_core`/V8 handler sandbox: isolate limits, the `apsides` operations, and egress address vetting |
| `release` | release assembly and integrity, compiler closure and OCI verification |
| `packaging` | the native build behind `aps build`: build context, network-less compile, image assembly, SBOM and compiler closure |
| `container` | podman and Docker selection, command lines and output parsing |
| `cli` | `aps` compile, build, test, verification, release assembly, diff and deploy commands |
| `test-cluster` | `aps test --cluster`: generated reactor cases on a disposable kind cluster |

Internal packages use role names without product prefixes. The current executable
is `aps`, and the authoring package is `@apsides/kubernetes`.
