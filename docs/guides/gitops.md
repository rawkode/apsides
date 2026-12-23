---
title: GitOps with existing manifests
description: Import Kubernetes objects into a locked TSX project and publish reviewed manifests to one GitOps owner.
---

Start with an immutable, reviewed render. Helm, Kustomize and an existing
manifest repository can all supply Kubernetes objects. The import runs locally
and never contacts a cluster. It gives you typed components, their source
locations, a source lock and editor configuration. No controller takes
ownership during import, checking, compilation or rendering.

## Start with a Kustomize root

From a checkout of Apsides, build the CLI and install the pinned Bun workspace.
Replace the Kustomize path below with a local checkout. Use a new project
directory and a fresh artifact directory for each run.

```sh
cuenv task install
cuenv task build
mkdir -p work
kubectl kustomize path/to/overlay > work/input.yaml
target/debug/aps import --file work/input.yaml --directory work/my-app \
  --id my-app --namespace my-app
target/debug/aps check --source work/my-app/program.tsx
target/debug/aps compile --source work/my-app/program.tsx --output work/review
target/debug/aps verify --artifact work/review
target/debug/aps render --artifact work/review > work/reviewed.yaml
```

`aps import` reads stdin by default. It accepts multi-document YAML, JSON and
a Kubernetes `v1/List`. It fills a missing namespace on namespaced objects from
`--namespace`. Explicit namespaces are preserved. Scope and REST names come
from the API catalog, served CRDs or discovery. The importer checks the complete
desired object set against compiled IR before publishing the project. It
rejects duplicate REST identities, transient names, live status, unsupported
metadata, Secret payloads, YAML aliases and unsafe numeric values. Write
ambiguous strings like `"on"` in quotes. Review inputs for private values in
other fields, including ConfigMaps, annotations, chart values and custom resources.

Use at most 256 resources in one controller. Each locked module has a 1 MiB
budget. Split a larger release along ownership and readiness boundaries.
A static render can carry an object describing a Flux Kustomization or a
HelmRelease. It cannot execute a Helm hook, watch a ConfigMap, run a handler,
force ownership or implement controller deletion. Use the appropriate owner
for those operations. `aps render` rejects programs with runtime-only behavior.
`--format json` emits a `v1/List`.

## Include platform APIs

Pass `--api-resources work/apis.yaml` with the rendered bundle. Supply served
CRDs for fully generated component props. Inline CRDs are also detected.
If an API has no CRD, pass a captured `APIResourceList` for its exact group
and version. The following example reads one from an explicitly selected
development context.

```sh
kubectl --context development get --raw /apis/example.org/v1 > work/discovery.json
target/debug/aps import --file work/custom.yaml --directory work/custom \
  --api-resources work/discovery.json
```

Discovery gives a REST name and scope. Its generated body fields accept JSON,
so validate those objects against the target API before delivery. Importing a
CRD as a declaration is distinct from supplying one for typing. Only declared
CRDs appear in the output. Install prerequisites and wait for CRD establishment
before applying dependent objects.

## Reproduce the authoring project

Commit the reviewed TSX, source lock, TypeScript configuration and ignore
rules. Keep the SDK and generated CRD modules under `.aps/` out of Git.
Store the original CRD definitions with the project's pinned inputs. Include
any CRDs declared inline in the release. Preserve their property order.
Run the following inside a fresh checkout with `aps` on your path.

```sh
aps prepare --api-resources ../inputs/crds.yaml
aps check --source program.tsx
```

For a project without imported CRDs use `aps prepare` alone. This step restores
the editor SDK and checks generated types against the source lock. It leaves
existing files untouched on a mismatch. For separately authored components
from `aps crds fetch`, rerun their original generation steps.

After editing TSX, `aps lock --refresh` updates the hashes of the same reviewed
modules. If the dependency list changes, specify all local modules explicitly
with `aps lock --modules path/to/one.ts,path/to/two.ts`. Include generated CRD
modules. Use `aps check --source program.tsx --diagnostics` in a private
terminal for TypeScript messages with file, line and column. These messages can
include source text. CI can use the default redacted output.

## Promote one owner at a time

1. Render the pinned input twice. Confirm the same release inputs produce the
   same objects. Resolve all substitutions at the intended stage.
2. Review the source lock, the compiled artifact and `aps diff` against the
   previous artifact. Keep deployment permission separate from these checks.
3. Publish the verified YAML to the Git or OCI source that the existing
   reconciler watches. Keep Flux `dependsOn` and health checks, or Argo CD
   sync phases and waves, in the release definition. Document order alone
   cannot establish readiness.
4. Check the observed revision, managed fields, health and rollback on a
   disposable target. Before changing owners, review the previous inventory,
   prune settings and retained storage. Avoid letting Flux, Argo CD and a
   native Apsides controller reconcile the same objects.

## Academy and Waddle rehearsal

On Linux x86-64, use Python 3.12 with the dependencies in
`scripts/fleet-requirements.txt`, Git, OpenSSL, the repository toolchain and
the pinned local Kubernetes tools.

```sh
mkdir -p work
sh scripts/fleet_api_tools.sh "$PWD/work/api-bin"
export PATH="$PWD/work/api-bin:$PATH"
cuenv task gitopsTest
```

The test uses the [Academy source](https://github.com/rawkode-academy/rawkode-academy/tree/7c1a68bea467dacc9905ae83bd2863ea7b5a6f7a/projects)
and [Waddle source](https://github.com/waddle-social/waddle/tree/09208bb21aaba76767b4c5cb7b3f27a190c4060e/infrastructure/waddle.cloud/gitops)
at fixed commits. It renders both Academy roots and 16 Waddle roots.
The combined inventories serve as coverage tests only. Keep independent
releases and their dependency boundaries in actual pipelines.

The rehearsal substitutes synthetic names and distinct release digests. It
checks that the WaddleServer schema rejects a placeholder extension digest.
A private Kubernetes 1.34.3 API server and etcd validate discovery, strict
server-side apply, repeat apply and readback. The test uses 17 pinned upstream
operator CRDs, Waddle's two CRDs and a narrow DiskPool contract for the
`node` and `disks` fields. There are no workloads, cloud credentials, physical
disks, DNS changes or production controllers in this lab.

**Keep Waddle's production root suspended.** Its upstream runbook documents
objects that would be pruned on resumption. A passing rehearsal grants no
authority to resume, prune or move that inventory.
