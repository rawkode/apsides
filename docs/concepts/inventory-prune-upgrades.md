---
title: Inventory, prune and upgrades
description: The metadata, lifecycle policies and authority used across controller generations.
---

## With `aps deploy`

Nothing is recorded. The controller puts two labels on every object it applies,
`apsides.dev/program` and `apsides.dev/program-namespace`, and an annotation with
the `deletionPolicy` when the program chose one. After the new controller has
applied its whole program, `aps deploy` lists every type the cluster serves by
those labels. An object is dropped when this program's controller applied it, the
new program does not declare it, and no other object owns it. A copied label is
not enough, because Kubernetes records who applied an object.

`--cleanup audit`, the default, reports dropped objects and changes none of them.
`--cleanup enforce` deletes them in the reverse of the order they are applied in,
and waits for each to be gone. What an object created, such as the pods of a Job,
is deleted with it, in the background. It keeps, and reports:

- an object whose policy is `orphan`;
- a `Namespace`, `PersistentVolumeClaim` or `CustomResourceDefinition`, whose
  deletion destroys data, unless its own policy is `delete`; and
- a `Namespace` or `CustomResourceDefinition` whose deletion would take an object
  that stays with it, whatever its policy.

### Protect data

Every other object is deleted, custom resources included. A dropped CloudNativePG
`Cluster` is a whole database, and enforce deletes it unless you protect it:

```tsx
<Cluster
  metadata={{ name: "orders", namespace: "shop" }}
  deletionPolicy="orphan"
  spec={{ instances: 3, storage: { size: "20Gi" } }}
/>
```

Deploy the policy before you remove the object. Cleanup reads it from the object
on the cluster, so a policy that was never deployed protects nothing. Set it on
each object: leaving the Controller's `prune` off does not protect anything here.

The cluster is read again every time, so an object that an audit reported or an
interrupted job left is found by the next deployment. An object applied before
these labels existed is not. A deletion applies only to the object as it was
read, and stops when another job has deployed a newer build. A deletion that
fails is reported and fails the command; the program itself stays deployed.

The access of earlier controllers is not part of the program, so either mode
removes it.

The rest of this page is about `aps fleet`.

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

The default implementation is SQLite. A deployment uses a persistent
absolute database path on application-owned storage; there is no remote
endpoint. A future backend can implement the same immutable-snapshot and
conditional-head contract.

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

Kubernetes coordination and the inventory database do not share a transaction.
If inventory publication fails after the Kubernetes transition commits, retry
the same transition. The database tracks resource identity; it does not grant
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
