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

If the existing pipeline should keep rendering your release, start with
[`aps lint --file`](policies.md#check-an-existing-release) to check the
actual YAML. The steps below also create a reusable TypeScript project.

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
metadata, Secret payloads, YAML aliases and unsafe numeric values.

Distinct objects can have the same default Apsides ID. For example, two
API groups may both define a `Cluster` named `demo`. The importer assigns
an explicit ID to each colliding object using a suffix derived from the API
group, REST resource, namespace and name. Reordering the input has no effect
on these IDs. Adding or removing a collision can change an ID on reimport.
Review ownership changes in the diff and retain existing IDs when editing
an established controller. Kubernetes names stay unchanged.

Keep resources with `metadata.finalizers` or `metadata.ownerReferences` under
their current owner. Import refuses Helm and Argo CD hook annotations because
their owners control hook order, execution and cleanup. Write
ambiguous strings like `"on"` in quotes. Review inputs for private values in
other fields, including ConfigMaps, annotations, chart values and custom resources.

If a rendered chart fails the type check, retry `aps import` with
`--diagnostics` in a private terminal. It can print input text. With
`--normalize`, the importer uses the pinned Kubernetes schema to omit
optional null fields and turn numeric quantities such as `cpu: 1` into
strings on built-in resources. The JSON receipt describes each change with
a one-based object number and JSON Pointer. Review these edits before
adopting the project. An explicit null in an apply patch can request
deletion. Keep such patches outside this conversion. The option leaves
custom resources, CRD definitions and null entries in maps untouched.

When the TSX would exceed 1 MiB, the importer splits it between objects
in input order. `program.tsx` still declares one controller. The
`resources-1.tsx`, `resources-2.tsx` and subsequent components import
their bindings and any shared release values from `resources.ts`.
Compiler findings point to the component that declares the object.
An individual object must still fit in one 1 MiB source module. The
limits are 256 resources, 128 locked files and 8 MiB each for the
input stream and the bundled program. For larger releases, split
along ownership and readiness boundaries.

A static render can carry an object describing a Flux Kustomization or a
HelmRelease. It cannot execute a Helm hook, watch a ConfigMap, run a handler,
force ownership or implement controller deletion. Use the appropriate owner
for those operations. `aps render` rejects programs with runtime-only behavior.
`--format json` emits a `v1/List`.

## Stage a Kustomize root

For a directory-based owner, give `aps render` a fresh directory under an
existing parent. Before publishing, check the objects that the owner sees.

```sh
target/debug/aps render --artifact work/review --directory work/stage > work/receipt.json
kubectl kustomize work/stage > work/review.yaml
```

The directory contains `kustomization.yaml` and `resources.yaml`. The receipt
binds the verified IR digest to the SHA-256 of each file. Keep the receipt,
source and review output outside the directory. Publish only the stage after
review. The command refuses existing directories, empty inventories and
controller-only behavior. Kustomize may reorder resources. Use distinct
stages when the owner needs to wait for APIs or dependencies.

### Publish the plan you reviewed

Record `irDigest` from the approved preview or verified artifact in the
protected release job. Supply that value independently of the build that
produces the candidate. For example, to enforce the GitOps profile during
publication, use a new destination.

```sh
set -eu
target/debug/aps render --artifact work/review \
  --expect-ir-digest "${REVIEWED_IR_DIGEST:?missing approved plan digest}" \
  --profile gitops --directory work/approved > work/approved-receipt.json
kubectl kustomize work/approved > work/approved-review.yaml
```

The command verifies the artifact, compares its digest and checks policy
on the same in-memory plan it renders. A mismatch or policy denial leaves
the destination absent and emits no manifests. Shell redirection can still
create an empty receipt, so require exit code zero. With a policy enabled,
the receipt includes the decision under `policy`. Keep using a trusted
workflow to authenticate the approval, select a profile and pin any
[platform rules](policies.md). Digest comparison alone cannot do that.
Plain `aps render` remains available for inspecting inventories that
need policy fixes before release.

Use the same trusted CLI distribution for compilation, verification and
publication. Verification checks the controller workspace embedded in the
artifact against the installed runtime sources. An error that the
workspaces differ can follow a toolchain upgrade, even for a static plan.
Use the original pinned distribution to verify an existing approval. To
upgrade, rebuild from the reviewed source and lock, compare the plans
and approve a fresh baseline before resuming promotions.

The [Waddle release program](../../examples/waddle-next/README.md) implements
the ConfigMap that `publishWaddleNextServerImage` hands to Flux. It validates
the commit and four digests before any file is staged. Leave image resolution,
provenance and the rollout gate with the release job.

## Let CI change release values

Tartan uses one image for two init containers and the application. The
collector and stateful engine ship independently. During initial review,
combine the
[`academy.parameters.json`](../../compatibility/gitops/academy.parameters.json)
app selectors with the [companion selectors](../../compatibility/gitops/companions.parameters.json).
That gives the project four typed release values. Keep the narrower app map
for routine CI jobs. Install the
[rehearsal tools](#academy-and-waddle-rehearsal) and run these commands from
the Apsides checkout. Use a fresh directory for each rehearsal.

```sh
cuenv task gitopsFixtures
python3 -B compatibility/gitops_check.py --output work/rehearsal
kubectl kustomize work/rehearsal/academy/projects/tartan/gitops > work/tartan.yaml
jq -s 'add' compatibility/gitops/{academy,companions}.parameters.json > work/baseline.json
target/debug/aps import --file work/tartan.yaml --id tartan --namespace tartan \
  --parameters work/baseline.json \
  --api-resources work/rehearsal/academy-api-resources.json --directory work/tartan
```

The rehearsal supplies the matching ExternalSecret and HTTPRoute definitions.
Inspect `academy-project` and `waddle-project` under the output directory
for the complete imported projects. The `-checkout` directories show what
changed for the synthetic promotions. Keep these lab outputs out of Git.

Each parameter has one or more targets. Each target names an API version,
kind, namespace (omit for a cluster resource), name and JSON Pointer.
Use the namespace the importer assigns to objects without one. The initial
values must agree. Two parameters cannot own the same field. The importer
rejects missing targets, object identity fields, Secrets and CRD schemas.
It preserves unselected fields even when their contents match.

The project now includes `release.values.json`, an ordinary source input
with a digest in the lock. Commit that file with the TSX and lock. It holds
public configuration only. For the initial baseline, obtain full image
references with reviewed SHA-256 digests from the release jobs. Keep the
engine on its own release. Supply the full app commit as the telemetry
revision.

The [Academy policy](../../compatibility/gitops/tartan/rules.ts) checks
the application and engine against `ghcr.io/rawkode-academy/tartan` and
the collector against `docker.io/otel/opentelemetry-collector-contrib`
(also accepted without the `docker.io/` prefix). Use `repository@sha256:…`
for every image. A digest on a different repository fails. The Deployment
must also set `TARTAN_REVISION` to a full nonzero lowercase Git SHA-1.
Keep the rules and their lock in a protected checkout. Verify image
signatures and the connection between each image and its build separately.

These Bash commands use jq and publish only to new local directories.

```sh
set -eu
: "${TARTAN_IMAGE:?}" "${TARTAN_REVISION:?}" "${TARTAN_ENGINE_IMAGE:?}" "${OTEL_COLLECTOR_IMAGE:?}"
aps=target/debug/aps
rules=compatibility/gitops/tartan/rules.ts
entry=work/tartan/program.tsx
values=work/tartan/release.values.json
"$aps" compile --source "$entry" --output work/imported
jq --arg app "$TARTAN_IMAGE" --arg rev "$TARTAN_REVISION" \
  --arg engine "$TARTAN_ENGINE_IMAGE" --arg collector "$OTEL_COLLECTOR_IMAGE" \
  '.TARTAN_IMAGE = $app | .TARTAN_REVISION = $rev |
   .TARTAN_ENGINE_IMAGE = $engine | .OTEL_COLLECTOR_IMAGE = $collector' "$values" > "$values.next"
mv "$values.next" "$values"
"$aps" lock --source "$entry" --refresh --values-only
"$aps" compile --source "$entry" --output work/before
"$aps" diff --base work/imported --head work/before --desired
"$aps" render --artifact work/before --profile gitops --rules "$rules" --base work/imported \
  --parameters work/baseline.json --directory work/reviewed-baseline
```

For the next app release, use the reviewed checkout and the approved
`work/before` artifact. Set `NEXT_IMAGE` and `NEXT_REVISION` from the new build.
Only the application image and its telemetry revision may change.

```sh
jq --arg image "${NEXT_IMAGE:?}" --arg rev "${NEXT_REVISION:?}" \
  '.TARTAN_IMAGE = $image | .TARTAN_REVISION = $rev' "$values" > "$values.next"
mv "$values.next" "$values"
"$aps" lock --source "$entry" --refresh --values-only
"$aps" compile --source "$entry" --output work/after
"$aps" diff --base work/before --head work/after --desired
"$aps" lint --artifact work/after --profile gitops --rules "$rules"
"$aps" render --artifact work/after --profile gitops --rules "$rules" --base work/before \
  --parameters compatibility/gitops/academy.parameters.json --directory work/candidate
```

Keep the base artifact and parameter map in the protected part of the
pipeline. `render --base ... --parameters ...` checks both verified plans
before emitting any objects. Tartan's two init containers and application must
use the same reference on each side. A replica edit, a partial image
change or an additional ConfigMap key fails the check. An unchanged
release can be replayed. The directory receipt records the base IR
digest and the digest of the exact parameter file in `promotion`. Check
`policy.platform.lockDigest` against the approved policy lock and compare
`policy.platform.bundleDigest` with the lint report.

The check compares every desired field, including data omitted from
the human-readable diff. All mapped fields must exist, keep their scalar
types and agree with other fields bound to the same parameter. Source paths
and non-values digests, API mappings, lifecycle, effects and access must
stay the same. A release may remove an indirect risk category, such as
mutable workload images. Introducing a new category requires separate
review. The check also protects each selected container image and
[image volume](typescript-authoring.md#mount-an-oci-artifact) against
losing its digest, including when another workload already uses tags.
A rollback to a previous tag fails. Use a reviewed digest for the old
image. Keep the policy profile enabled to catch pre-existing risks.
For a source upgrade or an intentional inventory change, review a new baseline.

Start from a reviewed commit and protect the source lock. `--values-only`
accepts changes to already locked `*.values.json` files. It rejects
edits to code, including helper modules and handlers, before replacing the
lock. It does not authenticate the starting lock or constrain which value
keys may change. The render check limits the effects of values edits on
Kubernetes objects. It cannot validate the origin of an image. Review
the desired diff and enforce platform policy as well.
The [Waddle mapping](../../compatibility/gitops/waddle.parameters.json)
binds the release ConfigMap to the server and three extension digests.
It targets the fully substituted manifests. Preserve the ordering of the
extension modules and verify the expected names before a promotion.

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

Keep all reviewed `.ts`, `.tsx` and `.values.json` files listed in
`apsides.lock.json` outside `.aps/` together with the lock, TypeScript
configuration and ignore rules. Keep the SDK and generated CRD modules
under `.aps/` out of Git.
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
2. Review the source lock, the compiled artifact and
   [`aps diff --desired`](surface-diff.md) against the previous artifact.
   Run [`aps lint --artifact`](policies.md) with a profile
   selected by the platform. Keep deployment permission separate from these checks.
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
`scripts/fleet-requirements.txt`, Git, OpenSSL, Docker, the repository
toolchain and the pinned local Kubernetes tools.

```sh
mkdir -p work
sh scripts/fleet_api_tools.sh "$PWD/work/api-bin"
export PATH="$PWD/work/api-bin:$PATH"
cuenv task gitopsTest
```

The test uses the [Academy source](https://github.com/rawkode-academy/rawkode-academy/tree/caea1c4dee7262c97cfab31d3121e34ef07fe78c/projects)
and [Waddle source](https://github.com/waddle-social/waddle/tree/5c58b27c65dec022f21570bc214633f773ac2659/infrastructure/waddle.cloud/gitops)
at fixed commits. These are the four inventories under test.

| Inventory | Objects | What the rehearsal checks |
| --- | ---: | --- |
| Academy Cilium and Flux bootstrap | 47 | Eight optional nulls omitted and one CPU quantity converted to a string. Host access is flagged for review. |
| Academy platform, configuration and Tartan | 52 | Three Kustomize roots, cluster administrator access flagged, three Tartan image references and the revision updated together. |
| Waddle | 94 | Sixteen Kustomize roots, operator RBAC, image and source policy findings, server and extension digests matched to their release ConfigMap. |
| Guardrails example | 5 | Restricted Pod accepted and a privileged variant denied by admission. |

For each import the rehearsal recreates the ignored editor files in a clean
checkout. It checks the IR digest, verified artifact and both render formats
against every input field after the reviewed conversions. Policy findings
in the upstream inventories are expected and stay visible. Resolve them or
review exceptions separately before promoting a release.

The 52-object Academy and 94-object Waddle inventories also run the
[application profile](policies.md#check-availability-across-a-release).
The lab compares policy decisions on the upstream YAML and compiled TSX.
It checks backend selection, ports, scaling and disruption rules even
when an unrelated issue blocks release. Tartan's budget must still select
the three-replica engine StatefulSet and allow one unavailable replica.

Two private, node-free Kubernetes 1.34.3 API servers with separate etcd
stores preserve the cluster boundary. Both clusters have their own
`GatewayClass/cilium`. Duplicate ownership in either inventory fails the
test. Only the Academy lab permits the CNI's host privileges. The lab installs
external prerequisites and binds the generated roles to separate principals.
Each principal creates its own declared namespaces and CRDs. The lab waits
for custom resource storage to accept reads before applying dependent objects.
An unrelated namespace write must be forbidden. The Waddle operator installer
also needs the broad ConfigMap rights delegated through
`ClusterRole/waddle-operator-manager`. The lab confirms this with an unrelated
dry-run create. Keep that identity separate from the image release job.
The publisher uses the release project's generated `flux-system` rules.
It can apply its named ConfigMap. A collection POST and an apply to another
name in the same namespace must both return HTTP 403.

The native runtime lists each exact name, checks field ownership and uses
conditional server-side apply with strict validation and a dry run. A second
pass must preserve the UID, generation, resource version and desired data
of every object. A bare ServiceAccount or Namespace has no user field for
Kubernetes to track. The native apply request adds `apsides.dev/managed`
to those objects so the next pass can prove ownership. The static GitOps
render preserves the original fields.

The platform includes a ServiceAccount token Secret with no token value
and a second Secret whose only value is the public path
`/var/run/secrets/infisical/token`. The unfiltered input must fail import.
The [Academy adapter](../../compatibility/gitops/academy.py) checks the
complete path Secret, retains its metadata and rejects other payloads.
In the native lab a separate principal can patch only that name and
cannot use GET to read the Secret. A second reconciliation must preserve
the path. The OCI publication adds the exact path in an outer Kustomize
patch and compares both roots with their upstream builds. Neither the
Apsides plan nor its release values contain the Secret payload.

Use the target's own CRDs. The rehearsal writes `academy-api-resources.json`
with ten upstream definitions and `waddle-api-resources.json` with 18.
Waddle declares two additional CRDs in its release. The two clusters
both serve `gateway.networking.k8s.io/v1`, but [Academy installs Gateway API 1.6.3](https://github.com/rawkode-academy/rawkode-academy/blob/caea1c4dee7262c97cfab31d3121e34ef07fe78c/projects/rawkode.cloud/infrastructure.cue)
and [Waddle ships 1.4.1](https://github.com/waddle-social/waddle/blob/5c58b27c65dec022f21570bc214633f773ac2659/infrastructure/waddle.cloud/internal/cilium/manifests/gateway-api-experimental-crds.yaml).
Academy's HTTP 308 redirect must reconcile on the first API. A strict dry
run against the second API must reject the status code and leave no object.

To prepare the cache, the lab runs the [OpenEBS 4.4.0](https://github.com/openebs/openebs/blob/v4.4.0/charts/Chart.yaml)
DiskPool operator's schema export in a networkless container. The operator
image and the complete normalized v1beta3 CRD have independent digest pins.
Once the cache is ready, `python3 -B compatibility/gitops_check.py --api --oci`
rechecks the files and uses the local Rust test binary. With build inputs
cached, this run needs neither Docker nor an external service.

The test builds the rendered directories with the pinned `kubectl kustomize`
and compares the resulting objects with the reviewed inputs. The OCI check
uses Distribution 3.0.0 on loopback, with a private home and no credentials.
It preserves the publication boundaries of the three workflows.

| Workflow | Flux CLI | What the rehearsal publishes |
| --- | --- | --- |
| [Academy cloud](https://github.com/rawkode-academy/rawkode-academy/blob/caea1c4dee7262c97cfab31d3121e34ef07fe78c/.github/workflows/rawkode-cloud.yml) | 2.10.2 | 23 objects at `./` and seven at `./config` in `rawkode-academy/rawkode-academy/cloud-platform`, tagged with the source commit. The bootstrap digest stays unchanged. |
| [Tartan](https://github.com/rawkode-academy/rawkode-academy/blob/caea1c4dee7262c97cfab31d3121e34ef07fe78c/.github/workflows/tartan-container.yml) | 2.10.2 | Three 22-object releases in `rawkode-academy/tartan/gitops`, tagged with the respective source commits and aliased to `latest`. |
| Waddle Next | 2.8.5 | Two successive releases of a single ConfigMap at `waddle-social/waddle/gitops-waddle-next-server-image:latest`. |

Tartan's three app image references use the same Git commit tag. The
workflow sets `TARTAN_REVISION` to the same commit. The result must
match a separate build of the existing Kustomize source after the workflow's
substitutions, including the ConfigMap generated from `forge.cue`.
All three releases still fail the image digest rule.
A separate synthetic baseline pins all eight image fields. Four belong
to the engine, including its restore and import init containers, and one
belongs to the telemetry collector. The lab checks that the app job cannot
change either companion. Even the broader baseline job must reject a rollback
to mutable images. The lab then promotes only the app.
The pinned variants stay local and use test digests.

The test checks every manifest's source and revision, retrieves each release
by digest after tagging, compares every file byte for byte and rebuilds the
Kubernetes objects. No artifact is pushed outside the lab.

On a third private Kubernetes API, a publisher can apply only the recovered
release ConfigMap. A separate identity can read that object and the pinned
`infra-waddle-next` Kustomization. The lab checks that the reader cannot
write and the publisher cannot read or write an unrelated ConfigMap.
It runs `flux build kustomization --strict-substitute` during the initial
release, promotion and rollback. Each build must match all 21 expected
objects, including Flux's two tracking labels on each one.

A fourth isolated API runs Flux source-controller 1.8.2 and
kustomize-controller 1.8.3. It installs the original
`infra-waddle-next-server-image` Kustomization. Only the OCIRepository's
registry address and local HTTP transport change. The lab moves `latest`
from the first manifest to the second and back, requesting a fresh source
poll at each step. The Kustomization must reconcile automatically. Both
controllers must report the expected digest and a current Ready condition.
The inventory must contain only the release ConfigMap and its UID must
survive promotion and rollback.

The same controllers also reconcile `infra-waddle-next`. The lab packages
the original `waddle-next/` directory in a separate OCI artifact and holds
its digest fixed. It installs the two operator CRDs and the required
platform APIs. The consumer keeps its dependency on the image release
and its original `postBuild.substituteFrom` reference. On this node-free
server the lab omits the five other dependencies, sets `wait: false` and
removes the workload health checks. Those changes apply only to the local
copy. Keep the full dependency and readiness checks in a real deployment.

Only the image source gets a poll request. The release ConfigMap's
`reconcile.fluxcd.io/watch: Enabled` label must trigger a new substitution.
For every step the lab verifies all 21 inventory entries and live desired
fields, including all four tenant objects and the server and extension
digests. Each promotion and rollback must advance the WaddleServer generation
by one while preserving all 21 UIDs. The controller has named write access
and cannot list Secrets in the workload namespace.

### Review a Tartan configuration change

All three releases use the `tartan` namespace on rawkode.cloud.
Do not roll back to the earlier rehearsal namespace or bucket. The
[second HTTPRoute](https://github.com/rawkode-academy/rawkode-academy/blob/caea1c4dee7262c97cfab31d3121e34ef07fe78c/projects/tartan/gitops/http-route.yaml)
keeps the issuer discovery and signing key paths on `code.rawkode.academy`
while redirecting other requests to `code.rawkode.dev`. The lab verifies the
route definitions without changing DNS or sending user traffic.

Compare the [base release](https://github.com/rawkode-academy/rawkode-academy/tree/43c962a101fdb3cb07b051d37004312465d73e5b/projects/tartan/gitops)
with the [app update](https://github.com/rawkode-academy/rawkode-academy/tree/ada75f2594217b60b01e3bcd53d4215c1d9cec55/projects/tartan/gitops).
`aps diff --desired` must show only the three app image fields and the
telemetry revision. The ConfigMap and permissions must stay unchanged.

The third release changes the CI allowlist in
[`forge.cue`](https://github.com/rawkode-academy/rawkode-academy/blob/caea1c4dee7262c97cfab31d3121e34ef07fe78c/projects/tartan/gitops/forge.cue#L97)
from repository paths to a stable repository ID. Kustomize generates a
new ConfigMap name. The app job can update only its
[image and revision parameters](../../compatibility/gitops/academy.parameters.json).

1. Compile the new source with the previous app values. The app job must
   reject this configuration change because the locked values did not change.
2. Try the complete third release against the previous baseline. It must
   also fail because the resources and permissions changed. Neither attempt
   may create an output directory.
3. Review the configuration separately. The only desired changes must be
   the old and new ConfigMaps and the Deployment's volume reference. The
   native controller's named permissions for `create`, `list` and `patch`
   must move to the new name.
4. Use that reviewed plan as the baseline. The app job can now promote
   the image and revision. The lab publishes the three upstream versions
   to the local registry. The intermediate review plan stays private.

On a separate private API, the lab supplies a Flux owner for the Tartan root. Its Role
allows named patch and create because Kubernetes checks both permissions
on a first apply. A collection POST, an unrelated patch, a Secret read
and deletion of the engine must all return HTTP 403.
The controller may prune only the two reviewed ConfigMaps. Each revision
must preserve 21 stable UIDs and leave exactly 22 inventory entries.
The engine StatefulSet and collector Deployment must stay on generation one.
Flux must keep the ConfigMap UID on image promotion and rollback. On
configuration rotation and restoration it must prune the retired ConfigMap
and create the required one with a fresh UID. Each of the four transitions
must advance the Deployment generation exactly once.

The Tartan lab sets `wait: false` to check API convergence on a node-free
server. It verifies every declared field, including every container image,
the configuration data and its volume reference. It cannot verify persistent
volume binding, secret materialization or application readiness. Keep workload
health checks in the deployment environment.

### Rehearsal boundaries

The controller tests extract verified executables from pinned Docker
images. Set `APSIDES_FLUX_BIN` to a directory of pinned binaries to reuse
an offline copy. Each executable is checked against its SHA-256 digest.

Synthetic substitutions exercise Waddle's placeholder digest rejection.
The lab edits the Tartan and Waddle JSON values, refreshes the locks and
recompiles. The comparison requires identical TSX, unchanged permissions
and changes confined to the expected paths. It applies the candidate objects,
checks their identities and generations, restores the previous objects
and verifies their data. The Waddle ConfigMap precedes the consuming
WaddleServer in both directions.

Flux reconciles the Waddle release and its consumer on one private server
and the three Tartan revisions on another. Operators, Helm charts and
applications stay inactive. No live credentials, physical disks or DNS
changes are needed. Preserve the original reconciliation boundaries
and verify readiness, storage and traffic separately before a cutover.

**Keep Waddle's production root suspended.** Its upstream runbook documents
objects that would be pruned on resumption. A passing rehearsal grants no
authority to resume, prune or move that inventory.
