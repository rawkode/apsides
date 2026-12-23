---
title: Inventory, prune and upgrades
description: The metadata, lifecycle policies and authority used across controller generations.
---

Upgrades need the identity and lifecycle policy of previously managed resources.
They do not need the previous resource manifests, TypeScript source, compiled IR
or historical OCI artifact.

## Metadata-only inventory

`inventory::InventoryStore` records immutable snapshots and a conditionally
updated head. Each resource entry contains only:

- cluster and controller scope;
- generation;
- API group, resource, version and kind;
- namespace and name;
- observed UID; and
- deletion policy.

It excludes manifests, desired and observed values, arbitrary labels and
annotations, source paths, credentials, and hashes of private contents. Names
are operational metadata and should not contain secrets.

By default the inventory is kept in the control namespace, so a deployment can
run from any machine, including a temporary CI runner. Setting
`APSIDES_INVENTORY_DATABASE` keeps it in a persistent local SQLite file instead.
Both implement the same immutable-snapshot and conditional-head contract.

## Prune is a compiled lifecycle choice

`<Controller prune={true} ...>` makes `delete` the default for resources removed
by a later generation. `prune={false}` defaults to `orphan`. A resource-level
`deletionPolicy` overrides the domain default. The effective policy is stored
with that resource in the approved plan and inventory.

During cleanup:

- `orphan` releases tracking and leaves the live resource in place;
- `delete` lets the new controller delete the object, and only after matching
  the recorded UID and its own field ownership, with a preconditioned request;
  and
- a missing trusted UID permits only an absence check, never deletion by name.

The controller deletes in the reverse of the order it applies, so a custom
resource goes before its definition. It holds access to delete only until the
upgrade commits. CI checks for itself that each object is gone before then.

Finalizers remain Kubernetes-owned. Inventory stays pending until a requested
deletion actually completes.

## Upgrade ownership

Privileged CI supplies and verifies the new release, creates generation-specific
Roles and RoleBindings, deploys the new controller image, activates it, and
retires the old writer. The runtime controller does not administer RBAC, fetch
inventory credentials or upgrade itself.

The intended upgrade inputs are:

1. the new release supplied by CI;
2. the previous metadata-only inventory snapshot; and
3. compact protected coordination for active generation and writer retirement.

OCI can distribute the new release when requested. Recovery and prune decisions
must not depend on pulling an old OCI artifact.

## Failure behaviour

Missing, corrupt or unrelated inventory is a recovery condition, not an empty
deployment. A restarted process must reload the existing head. Conditional
publication rejects stale writers; retrying the exact committed snapshot is
idempotent, including after a lost response.

The registry commit and inventory publication do not share a transaction.
If inventory publication fails after the Kubernetes transition commits, retry
the same transition. The inventory tracks resource identity; it does not grant
mutation authority or prove that an old writer stopped.

## Current implementation boundary

Registry schema v8 stores compact transition inputs and immutable references;
selected sessions reconstruct the plan from the freshly verified release. Missing
inventory, review metadata, claims, audit records or writer checkpoints fail
closed. Live persistent-volume recovery qualification, explicit
administrative recovery, and cross-executor takeover remain release work.

For the canonical details, read [Resource inventory](/reference/inventory/),
[Transition audit history](/reference/audit/), [State capacity](/reference/state-capacity/),
and the [Deployment protocol](/reference/deployment-contract/).
