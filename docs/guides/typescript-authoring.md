---
title: TSX authoring
description: Compose Kubernetes resources and declare observations with build-time components and hooks.
---

Author a release as a TSX component tree. Components run during compilation.
Choose a static project for an existing GitOps reconciler or a native
controller for runtime observations, reactions and handlers.

## Publish a static service

With the [CLI installed](../reference/CLI-DISTRIBUTION.md) and Bun 1.5.0
on `PATH`, start in a directory where the following output paths are unused.
These steps work offline without Rust, a Cargo cache or a cluster.

```sh
aps init --gitops --directory site
cd site
aps compile --source program.tsx --output ../site-plan
aps lint --artifact ../site-plan --profile production
aps render --artifact ../site-plan --profile production --directory ../site-root
kubectl kustomize ../site-root
```

Open `site` in the editor. The program uses `httpService` to share a
selector across the Deployment, Service, disruption budget and network
policy. It declares a new `hello` namespace with restricted Pod admission.
Choose a namespace you own before publishing. The site accepts HTTP on
Service port 80 from Pods in that namespace and needs no outbound access.
NetworkPolicy enforcement depends on the network provider.

Change `replicas` in `release.values.json` from 2 to 3. Run
`aps preview --base ../site-plan`. The only desired change should be
`/spec/replicas`. Try 1 with `--diagnostics` to see the `site/redundancy`
rule reject it. Restore 3, review the edit, then run the following commands.

```sh
aps lock --source program.tsx --refresh --values-only
aps compile --source program.tsx --output ../site-scaled
aps diff --base ../site-plan --head ../site-scaled --desired
aps lint --artifact ../site-scaled --profile production
aps render --artifact ../site-scaled --profile production --directory ../site-scaled-root
```

Commit the source, values, TypeScript configuration, ignore file and lock.
Use `aps prepare --directory .` for a fresh checkout. Give the existing
reconciler the reviewed contents of `site-scaled-root`. The
[GitOps guide](gitops.md#publish-the-plan-you-reviewed) shows how to require
the reviewed preview's `irDigest` at publication and rehearse promotion
and rollback.

## Start with a working service

With the [CLI installed](../reference/CLI-DISTRIBUTION.md), create a project
outside the repository. Open the directory in your editor. The local SDK
provides completion without installing dependencies in the application.

```sh
aps init --directory hello
cd hello
aps check --source program.tsx --diagnostics
aps compile --source program.tsx --output ../hello-plan
aps lint --artifact ../hello-plan --profile production
```

This native starter owns its ConfigMap, watches the same key it passes to the
container, and rolls out the Deployment when the data changes. It declares
a ClusterIP Service on port 80. The policy checks require an image digest,
resource requests, a readiness probe and restricted Pod settings. The
Service selector must match a workload in this release. Use
[`aps build`](build-and-deploy.md) for this program. A static render cannot
perform the rollout reaction.

On a fresh clone of the project, `aps prepare --directory .` restores the
ignored editor modules from the lock.

The generated `tsconfig.json` resolves SDK paths relative to the project
file. If TypeScript 6 or 7 reports TS5101 or TS5102 for `baseUrl` in an
older generated project, remove `"baseUrl": "."` and keep the
`./.aps/sdk/` paths. Check any custom aliases before editing them.

## Preview a change before updating the lock

In the starter, change `LOG_LEVEL` from `"info"` to `"debug"`. Use the
previously compiled artifact to see what would change.

```sh
aps preview --base ../hello-plan --diagnostics
```

The JSON report lists `program.tsx` under `sourceLock.changedInputs` and
`/data` under `comparison.desired.changes[0].paths`. The desired
diff omits values and stops at the ConfigMap's data field to hide its keys. The permissions
diff is under `comparison.diff`. The production policy profile runs by
default. Choose `--profile gitops` for a different review, or add
`--rules ../platform/rules.ts` to also check an independently locked policy.
Policy denials return a report and exit with status 1. Use `--diagnostics`
with `aps check --source`, `aps compile` or `aps build` to see local compiler
errors, including stale lock entries and TypeScript locations. Keep
diagnostics and custom messages private if they might include source or values.

The default entry is `program.tsx`. Use `--source` for a different entry
or omit `--base` to check edits without a previous artifact. The preview
builds a temporary copy of exactly the files named by the existing lock.
It leaves the checkout unchanged and publishes no artifact. Adding a module
requires an explicit `aps lock --source program.tsx --modules …` update.

After reviewing the change, update the lock and compile into a fresh directory.

```sh
aps lock --source program.tsx --refresh
aps compile --source program.tsx --output ../hello-debug
```

With the same inputs and toolchain, the compiled `irDigest` should match
the preview. The normal check and build commands still require matching
source digests.

## Supply release data

Keep nonsecret release inputs in a local file ending in `.values.json`.
Use a flat JSON object containing strings, booleans or safe integers.
Write integers in decimal without a fraction or exponent to avoid silent rounding.
Names start with a letter and use letters, digits and underscores.
The editor offers completion on the keys and infers the type of each value.
The [guardrails example](../../examples/guardrails/program.tsx) uses this
pattern with a digest-pinned container image.

```ts
import { pinnedImage } from "@apsides/kubernetes";
import release from "./release.values.json";

const image = pinnedImage(release.image);
```

Pass `image` to `HttpService` or a container. The helper checks for a
nonzero sha256 digest. Verify image provenance separately. The values file
is an explicit build input. List it in `aps lock --modules` alongside the
other modules when adding it. Use `aps lock --refresh --values-only` for
data changes. Use `aps lock --refresh` after reviewing code changes.
An unchanged TSX file with different values produces different provenance.
Use [import parameters](gitops.md#let-ci-change-release-values) to extract
shared values from an existing release.

## Use the same HTTP defaults in a component

```tsx
import { HttpService, type HttpServiceProps } from "@apsides/kubernetes";

const site = {
  name: "site",
  namespace: "production",
  image: "docker.io/nginxinc/nginx-unprivileged@sha256:9b87ad3dd9f431c733f19dfb278c7eb3dba9dca381942c79818bb42f1a566a83",
  containerPort: 8080,
  runAsUser: 101,
  readinessPath: "/",
  tmpSize: "32Mi",
  resources: {
    requests: { cpu: "25m", memory: "32Mi" },
    limits: { memory: "128Mi" },
  },
} satisfies HttpServiceProps;

export const Site = () => <HttpService {...site} />;
```

Place `<Site />` inside the controller. The component emits exactly a
Deployment and a Service. Both point to the `<HttpService>` call in review
output. The selector uses only `app.kubernetes.io/name`. Changing a version
label leaves the selector stable. Use a distinct name per application in
each namespace.

Use `replicas: "external"` for a Deployment whose replica count belongs
to an autoscaler. This omits the field in the actual manifest. Setting
`replicas: 0` explicitly requests zero. See the
[autoscaling example](https://github.com/rawkode/apsides/blob/main/examples/autoscaling/README.md)
for a handoff that preserves the live count.

The defaults request two replicas, a rolling update with zero unavailable
replicas and a preference for spreading across nodes. The container drops
all capabilities and uses a read-only root filesystem. Choose a non-root
UID supported by the image. Set `tmpSize` for a writable `/tmp`, and set
`livenessPath` only if a restart can repair the condition it probes.

For an extra container, scheduling rules or a disruption budget, use the
same values with the lower-level components. Use this form once in place of
`<HttpService>` so that each object has one declaration.

```tsx
import { Deployment, Service, httpService } from "@apsides/kubernetes";
import { PodDisruptionBudget } from "@apsides/kubernetes/policy/v1.ts";

export function SiteWithBudget() {
  const { deployment, service, metadata, selector } = httpService(site);
  return <>
    <Deployment {...deployment} />
    <Service {...service} />
    <PodDisruptionBudget metadata={metadata} spec={{ minAvailable: 1, selector }} />
  </>;
}
```

## Components and observations

```tsx
import {
  Controller, ConfigMap, Deployment,
  useConfigMap, useResourceRef, useSecret,
} from "@apsides/kubernetes";

const Api = ({ image }: { image: string }) => {
  const config = useResourceRef("ConfigMap");
  const settings = useConfigMap({ name: "external-settings" });
  const credentials = useSecret({ name: "database-credentials" });

  return <>
    <ConfigMap
      ref={config}
      metadata={{ name: "api-config", namespace: "production" }}
      data={{ LOG_LEVEL: "info" }}
    />
    <Deployment
      metadata={{ name: "api", namespace: "production" }}
      rolloutOn={[config.data, settings.data, credentials.data]}
      spec={{
        replicas: 3,
        selector: { matchLabels: { app: "api" } },
        template: {
          metadata: { labels: { app: "api" } },
          spec: { containers: [{ name: "api", image }] },
        },
      }}
    />
  </>;
};
```

Place `<Api image={...} />` inside a `<Controller>` with explicit identity,
namespace, policy and budgets. `minKubernetesVersion` optionally raises the
smallest Kubernetes version the domain accepts, as `"MAJOR.MINOR"`; it
defaults to `"1.34"` and cannot be lower. `aps deploy` refuses a cluster
whose server version is below it. The [complete example](https://github.com/rawkode/apsides/tree/main/examples/web-application)
shows that boundary and the corresponding Service.

Resources accept Kubernetes-shaped `metadata` and `spec` props. Write reusable
components to encapsulate repeated workload configuration. Fragments group
resources without creating a Kubernetes object.

## Configuring a serving container

The [shop example](../../examples/reactive/program.tsx) uses three explicit
`configMapKeyRef` entries and the Pod UID. A literal, a Secret key, a ConfigMap
key or the downward API field `metadata.uid` can supply each variable. Kubelet
resolves these at startup. A reference grants no controller permission to read
the object. Reserve the environment profile and binding for platform checks.
Declare `rolloutOn` separately to replace Pods when the effective data changes.

Every Pod field is available, checked against the types of the pinned
Kubernetes release and then by the cluster's own dry run. Some raise a risk
that the platform policy must accept before deployment:

| Risk | Raised by |
| --- | --- |
| `privileged-workload:<object>` | privileged containers, added capabilities, privilege escalation, disabled confinement |
| `host-access:<object>` | host paths, host namespaces, host ports |
| `workload-secret-reference` | a Secret in `env`, `envFrom` or a volume |
| `mutable-workload-image` | a container image or OCI image volume without a valid SHA-256 pin |

A failing readiness probe removes the Pod from ready endpoints. A failing
liveness probe can restart the container. Keep external dependencies out of
liveness checks. A startup probe holds back the other two until it passes.

An optional `spec.revisionHistoryLimit` on a Deployment controls how many
old ReplicaSets Kubernetes may keep after a rollout completes. Zero removes
rollback history after cleanup. Omission leaves the server default in effect.
Keep [release archives](../../crates/fleet/RETENTION.md) independently.

### Mount an OCI artifact

An [image volume](https://kubernetes.io/docs/concepts/storage/volumes/#image)
can supply read-only data such as a model independently of the application
image. Use a locked value for the full artifact reference.

```ts
import { pinnedImage } from "@apsides/kubernetes";
import type { Volume } from "@apsides/kubernetes/core/v1.ts";

export function modelVolume(reference: string) {
  return {
    name: "model",
    image: { reference: pinnedImage(reference), pullPolicy: "IfNotPresent" },
  } satisfies Volume;
}
```

Add `modelVolume(release.model)` to the Pod's `volumes` and
`{ name: "model", mountPath: "/models", readOnly: true }` to the serving
container's `volumeMounts`. Keep any existing mounts.

Check the target API, kubelets and container runtime for `ImageVolume`
support. With the gate disabled, Kubernetes 1.34.3 can accept a strict
server-side dry run and silently drop the requested volume. The native
controller checks the returned references by volume name before sending
the write and again on the write response. A missing or substituted
reference produces `image-volume-mismatch`. For static delivery, compare
the target API's dry-run response with the approved references before
promoting. Verify that a real Pod can mount and read the artifact separately.

## Other Kubernetes resources

Import any other built-in type from its API group and version:

```tsx
import { StatefulSet } from "@apsides/kubernetes/apps/v1.ts";
import { ServiceAccount } from "@apsides/kubernetes/core/v1.ts";
import { ClusterRole } from "@apsides/kubernetes/rbac.authorization.k8s.io/v1.ts";

<ClusterRole
  metadata={{ name: "pod-reader" }}
  rules={[{ apiGroups: [""], resources: ["pods"], verbs: ["get", "list"] }]}
/>
```

Cluster-wide objects omit `namespace`. Namespaced objects must name one
outside the Controller's control namespace.

For a native deployment, create workload namespaces first so the installer
can bind the controller's Roles. For a static GitOps release, you can
declare a Namespace alongside its resources as in `aps init --gitops`.
Make sure the GitOps owner can create the Namespace before applying the
objects inside it. For types defined by a CRD, see
[custom resources](/guides/custom-resources/).

A `Secret` takes no `data` or `stringData`: the values would be readable in the
controller image. Let something in the cluster fill it.

`aps compile` writes `rbac.json`, the access the controller needs for all of
this. To manage a role, the controller must hold every permission in it. The
review lists `role-administration:<object>` for each managed role or binding,
and `role-escalation:<object>` where the controller could gain more than the
program shows, such as by binding `cluster-admin`.

## Keeping data

`PersistentVolumeClaim` accepts `accessModes`, `storageClassName` and a storage
request. Once the claim leaves the program, `aps deploy --cleanup enforce`
deletes it and its data. Set `deletionPolicy="orphan"` on the claim, and deploy
that before removing it, to keep them. See
[protect data](/concepts/inventory-prune-upgrades/#protect-data).

`aps fleet` keeps a claim unless its own policy is `delete`, which the review
reports as `persistent-data-deletion`. The Controller's `prune` default does not
apply to claims.

A `ReadWriteOnce` claim attaches to one node. Give its Deployment
`strategy: { type: "Recreate" }` so that the old Pod releases the claim before
the new one starts. Choose it before the first deployment: Kubernetes refuses
the change on a Deployment that already carries rolling update settings.

## Commands and cluster tests

`command` and `args` are reviewed string arrays. Treat values and flags as
data. Do not interpolate user input into code. The shop fixture validates the
public values before writing its response and keeps the server configuration
constant. Never serve credentials or sensitive configuration this way.

For generic cluster tests the compiler seeds matching observed ConfigMap and
Secret keys. It leaves handler-owned data to the handler. The generic
fixture accepts two HTTP readiness probes in a single-container Pod.
The site endpoint serves `/` on port 8080. The PostgREST fixture serves
`/messages?select=id&limit=0` on port 3000 and returns a fixed empty JSON
array. This checks the probe wiring. The CloudNativePG acceptance test
exercises the real database and API. The test driver reports `FixtureRequired` before
creating a cluster for unavailable keys, custom commands, arguments, other
health probes, init containers, claims or mounted files that the generic
fixture image cannot satisfy. Exercise application behavior with the
original image in a dedicated acceptance scenario.

## Check every example

From the repository root, `cuenv task examples` finds the example and
acceptance programs, initializes both starters, checks their TypeScript,
compiles each target and verifies the artifacts and semantic results.
It reports cases requiring
a cluster separately. Fleet targets use signed, synthetic observations.

On Linux x86-64, install Python 3.12 with the hash-pinned dependencies in
`scripts/fleet-requirements.txt`, OpenSSL and the repository toolchain.
The following command runs the same checks and also exercises Kubernetes.

```sh
mkdir -p work
sh scripts/fleet_api_tools.sh "$PWD/work/api-bin"
export PATH="$PWD/work/api-bin:$PATH"
cuenv task examplesApi
```

The Bun example runner starts with a [catalogue check](../../compatibility/catalogue.py)
that you can also run alone with `cuenv task kubernetesApi`. On its own
private server, the check discovers every
patchable top-level API, including both versions of HorizontalPodAutoscaler.
The default Kubernetes v1.34.3 server exposes 58 such group, version and
kind combinations. Each needs a [dry-run input](../../compatibility/catalogue_cases.py).
The test imports them together without providing extra schemas, compiles
the TSX, verifies the plan, renders a Kustomize root and compares every
declared field. It checks named patch grants against discovery and requires
strict server-side dry runs to leave no objects behind. It does not cover
subresources, optional feature gates or the behavior of installed operators.

Each cluster binding gets a private kube-apiserver and etcd. The test
uses the native reconciler with the generated access rules, reads back
every object and checks that unchanged intent causes no write. It tests
the competing database owner both on a clean API and against the existing
owner. The test changes synthetic ConfigMaps, Secrets and handler outputs,
checks Deployment revisions and rolls changes back. It also runs the
generated API cases, including credential denial and field conflicts.

To retain the reports, prepare the inputs with `cuenv task exampleFixtures`
and run `bun run examples --api --output work/example-run` with a fresh
output directory. Inspect `examples.json` and `examples-api.json`. The
private APIs have no worker nodes. These checks cannot demonstrate Pod
readiness, network isolation, handler execution or operator health. Use
`cuenv task reactorExamplesCheck` to validate the five generic fixtures and
the [cluster tests](build-and-deploy.md#run-the-reactor-tests-on-a-cluster)
for workload evidence. The reactive storefront uses its own application
acceptance test.

### Choose the end-to-end check

Use `cuenv task` with the task names below. Run the
[acceptance setup](../reference/ACCEPTANCE.md#running-it) before the
`acceptance*` tests. The disposable APIs and Flux labs use synthetic
identities and inputs. The kind jobs require worker nodes and pinned images.

| Example | Task | What to check |
| --- | --- | --- |
| Guardrails, both starters, workloads | `sitesKind` | Endpoint membership, port-forwarded HTTP, stable identities on replay, native ConfigMap rollouts, drift repair, batch completion and rollback |
| Autoscaling | `sitesKind` | Transfer the count without a reset, verify the HPA owns scale, replay the release, change the bounds and roll back |
| Web application, events and fleet signals | `reactorClusterTest` | Fixture rollouts, missing inputs and ownership conflicts. Use `fleetApiTest` for the handler and observer path |
| CloudNativePG initial, upgrade and cleanup | `acceptanceUpgradeTest` and `acceptanceCleanupTest` | Persistence through the API upgrade, HTTP results after ConfigMap and Secret changes, and cleanup of removed resources |
| Reactive storefront | `sitesKind`, `acceptanceReactiveTest` | Recovery after a missed output change, handler decisions, both serving replicas and stable revisions for equivalent inputs |
| Fleet | `fleetTest`, `fleetApiTest`, `fleetTrafficTest` | Signed observations, admission, recovery and HTTP routing on local staging backends |
| Waddle Next and Academy | `gitopsTest` | Pinned upstream inventories, promotion checks, OCI publication on loopback, Flux reconciliation and rollback |
| Cluster-wide objects, competing database owner and handler output | `acceptanceTest` | Signed deployments, refusal of competing ownership, pruning and handler outputs |

The [GitOps rehearsal](gitops.md#academy-and-waddle-rehearsal) describes
which objects are reconciled and which upstream workloads remain inactive.
For the partner controllers, see the [Flux](../../compatibility/flux_local/README.md)
and [Argo CD](../../compatibility/argo_local/README.md) requirements.

## Test the sites on kind

After preparing the API tools above, run `python3 -B compatibility/site_check.py`
to verify the guardrails example, the GitOps starter and a replica-count edit
through compilation, independent policy checks and Kustomize. It also
compiles the default starter twice and checks that changing `LOG_LEVEL`
affects only the desired ConfigMap, keeping the same access rules and
rollout binding. It verifies the shop's rollout input and checks the required
workload cases for both native plans. It checks the nine resources in `examples/workloads`,
including the shared batch template and the schedule's concurrency policy.
It renders three versions of `examples/autoscaling` and checks every field
across the fixed, autoscaled and constrained releases.
This step needs a built CLI and uses no cluster.

For the workload test use a disposable Linux x86-64 runner with local
Docker, kind 0.31.0 and registry access for the pinned nginx image.

```sh
sh scripts/install_kind.sh "$PWD/work/api-bin"
docker pull kindest/node:v1.34.3@sha256:08497ee19eace7b4b5348db5c6a1591d7752b164530a36f855cb0f2bdcbadd48
cuenv task sitesKind
```

The task creates a new single-node cluster, checks its identity and requests
each page through its Service and every Ready Pod using loopback port
forwarding. It checks EndpointSlice membership and the disruption budget
of each static site. It applies the GitOps starter again without changes,
then scales from two replicas to three and back.

For the managed starter the test binds the generated application Role to
a temporary ServiceAccount. Each reconciliation starts a fresh native
process. A restart and a ConfigMap drift repair must preserve both Pod UIDs.
Changing the desired value must roll both Pods exactly once. Replaying the
change must preserve those Pods, and rolling back must restore the original
revision.

The shop check writes synthetic `config-result` data under the generated
Role while the controller is stopped. Both Pods must still serve their
original startup flags. A fresh runtime process must read the change,
advance the Deployment once and replace both Pods. The test reads `/flags`
on each replica, checks its UID, replays the plan and restores the original
flags. The separate signed acceptance scenario runs the twelve handlers
and checks their output checkpoints across a controller restart.

The workload example uses the same HTTP Pod template with a StatefulSet
and a DaemonSet. The test checks the two stable Pod names, the node-local
replica, the headless and local Services and their ready endpoints.
It runs the standalone Job and starts one Job from the suspended CronJob
with `kubectl create job --from=cronjob/daily-check`. Both must complete
successfully. Reapplying the same manifests must preserve the servers
and both completed Jobs.

The autoscaling site starts at two replicas. A temporary manager co-owns
that count before the delivery manager relinquishes it. The horizontal
controller scales to three, holds three on replay, and scales to two and
back to three as the bounds change. The test checks the live owner of
`spec.replicas`, the Deployment generation and HTTP responses after
each change. The HPA can enforce these bounds without a metrics server.
CPU-driven scaling needs a resource metrics provider.

The test removes the cluster on exit. Port forwarding cannot establish
NetworkPolicy enforcement or external ingress reachability.

## Hooks declare inputs

`useConfigMap` and `useSecret` declare named observations in the controller's
namespace. Their `.data` properties are opaque projection handles, not live
values. They cannot be read to choose resources, inspect secrets or execute
callbacks. A missing observation blocks its dependent mutations.

`useResourceRef("ConfigMap")` creates a handle bound by a ConfigMap component's
`ref` prop. Its `.data` projection can also trigger a rollout. The compiler
resolves these relationships after traversing the tree, so a target can precede
its input declaration. Unbound or foreign references are rejected.

Hooks must run synchronously inside a component under a Controller. Components
cannot return promises. State and effect hooks, browser APIs and arbitrary
runtime callbacks are outside this authoring contract. The only code that runs
in the cluster is a declared event handler module.

## Event handlers

`<On>` runs a handler module when an input changes, and `useHandlerOutput`
declares the managed `ConfigMap` it writes:

```tsx
const settings = useConfigMap({ id: "feature-settings", name: "feature-settings" });
const flags = useHandlerOutput({ id: "resolved-flags", name: "resolved-flags" });

<On
  trigger={settings.changed}
  handler="./handlers/resolve-flags.ts#resolveFlags"
  inputs={[settings]}
  egress={["flags.example.com"]}
  outputs={[flags]}
/>
```

- `handler` is a `"<module path>#<export>"` string, never a function. The path
  is resolved from the directory holding `apsides.lock.json`.
- The module must be listed in `apsides.lock.json`
  (`aps lock --source program.tsx --modules handlers/resolve-flags.ts`) and
  may import only other locked modules through relative specifiers, plus
  `import type` from `@apsides/kubernetes/handler`. `aps compile` type-checks
  it in strict mode against the ECMAScript library and those declarations,
  checks that the export accepts the event its `<On>` produces, and accepts
  only the `<On>`'s declared outputs as `apsides.writeOutput` ids.
- Inputs are non-sensitive `ConfigMap` observations or references; Secrets
  cannot reach a handler. The trigger must be one of the inputs.
- `egress` lists the HTTPS hosts the handler may call; `outputs` lists the
  outputs it writes, and each output has exactly one writer.
- `flags.data` can be used in a Deployment's `rolloutOn`, and `flags.changed`
  can trigger another `<On>` that lists `flags` in its `inputs`, chaining
  handlers.

At runtime the export receives the current input data and may call
`apsides.fetch`, `apsides.writeOutput` and `apsides.log`. See
[Event handlers](/guides/event-handlers/) for the API, limits, delivery and
security model.

## Force and deletion

Controller `force` and `prune` options set defaults. Resources may override
`force` and `deletionPolicy` independently. Force requests SSA field ownership
takeover subject to policy; it does not bypass adoption or UID checks. A removed
resource's previous deletion policy controls whether cleanup deletes or orphans it.
Without either option, `aps deploy --cleanup enforce` deletes a dropped object
and `aps fleet` orphans it.

## Compiler-owned metadata

Application components do not supply source digests, source locations or test
fixtures. The compiler captures the locked source closure and SDK modules,
checks types with TypeScript, lowers TSX with Oxc and evaluates the tree in
isolated SES compartments inside QuickJS WebAssembly instances. Only validated data, fixed rollout reactions and handler
declarations enter the native IR. Handler modules are not evaluated at build
time: the compiler bundles each one and records its digest.

Resource locations identify JSX declarations. Hook locations currently identify
the containing component invocation, not the hook expression itself. Source
locations assist diagnostics; they do not confer authority.

See the [IR contract](/reference/ir-contract/) and [toolchain](/reference/toolchain/) for
the underlying constraints. The [implementation status](/reference/status/) records
the remaining production work.
