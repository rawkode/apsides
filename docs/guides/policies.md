---
title: Kubernetes policy in TypeScript
description: Write typed rules for a resource or a whole inventory and check verified plans in CI.
---

A Deployment can be valid Kubernetes and still violate a platform rule.
The [guardrails example](https://github.com/rawkode/apsides/tree/main/examples/guardrails)
checks both the shape of each resource and how the resources fit together.

## Check an existing release

Run the same checks before adopting TSX. Keep the rendered input as the
artifact under review. Use an existing Kustomize directory, for example.

```sh
set -eu
kubectl kustomize ./deploy > candidate.yaml
aps lint --file candidate.yaml --namespace production \
  --profile production --rules platform/rules.ts > decision.json
```

Use your own locked platform rules or omit `--rules` for the built-in
profile. `--file -` accepts YAML or JSON on stdin. When piping directly,
enable `pipefail` in a shell that supports it so a rendering error stops
delivery even if the renderer produced a partial stream.

The command runs the [strict importer](gitops.md) in a temporary directory.
It compiles the generated project and checks every desired field against
the input. Findings identify the original file, line, column and field
path. For a missing field, look at the nearest existing parent. The
report includes `manifest.digest` over the exact input bytes, the default
namespace, the digest of any `--api-resources` file and the list of
conversions. Pass `--api-resources` for APIs defined outside the inventory.
Prefer explicit namespaces and use the same default as the deployer.

By default the importer refuses lossy conversions, Secret payloads and
lifecycle hooks. With `--normalize`, policy checks the converted objects.
Review each conversion and publish the reviewed [import and render
output](gitops.md#stage-a-kustomize-root) in that case. A successful check
does not grant permission to apply the original, unconverted stream.

## Run a release check

From the repository root, use a fresh output directory.

```sh
cuenv task install
cuenv task build
target/debug/aps compile --source examples/guardrails/program.tsx --output work/site
target/debug/aps verify --artifact work/site
target/debug/aps lint --artifact work/site --profile production \
  --rules examples/guardrails/platform/rules.ts
target/debug/aps render --artifact work/site --profile production \
  --rules examples/guardrails/platform/rules.ts --directory work/site-root
```

Keep the checker and profile selection in a protected workflow. Run each
command only if the previous one succeeds. `aps lint --artifact` verifies
the input artifact and evaluates the selected rules on the desired objects.
This path never imports the author's modules. The JSON result names the
IR digest, profile, rules and findings. Require exit code zero and match
the digest to the plan you deliver. A denied report exits with code 1.
A failed command or missing report must also block delivery.

`aps render` checks the exact plan it will publish when you supply
`--profile` or `--rules`. With rules alone the profile is `production`.
Use `--expect-ir-digest` with a separately approved digest to
[bind delivery to review](gitops.md#publish-the-plan-you-reviewed).
The same options work with `--source` on locked projects. For a denial,
run `aps lint` for the report or add `--diagnostics` to render for details
on standard error in a private log.

For local feedback, `aps lint --source program.tsx` compiles the locked
source first. A failing rule inside the program can stop compilation before
the independent profile runs. Use `aps check --source program.tsx --diagnostics`
locally to see the source location, rule ID, resource and Kubernetes path.
Diagnostics can include private source text.

| Profile | Checks |
| --- | --- |
| `security` | Pod hardening across workloads, init and ephemeral containers, broad RBAC rules and bindings, ClusterRole rules granting unrestricted ConfigMap writes or Secret access |
| `reliability` | CPU and memory requests, memory limits, request and limit comparisons, readiness probes for serving containers |
| `gitops` | Digests for container images and OCI image volumes, plus immutable references for supported Flux and Argo CD sources |
| `production` | All three groups, also the default for `aps lint` |
| `application` | Production checks plus backend selectors and ports, replica ownership and disruption budgets in a complete application |

The profile name describes the selected checks. Passing a profile grants no
deployment permission or production qualification. The rules see declared
objects before admission, defaulting and mutation. A HelmRelease can select a
pinned chart while the chart still renders an unpinned image. Check the
rendered release as well.

The resource check applies to regular and init containers. CPU limits are
optional. Any specified limit must be at least as high as the request.
For example, `512Mi` and `0.5Gi` are equal, while `512M` is too small for a
`512Mi` request. A CPU request of `0.025` equals `25m`. Use whole millicores
for CPU. For memory, `400m` means less than one byte and fails the check.
Use `400Mi` for 400 mebibytes.

`HttpService` checks the same rules when constructing its Pod. The checks
accept [Kubernetes quantities](https://kubernetes.io/docs/concepts/configuration/manage-resources-containers/#resource-units-in-kubernetes)
up to 128 characters, use integer nanounits for comparisons and reject
amounts above the signed 64-bit maximum in base units. They cannot predict
the defaults or quotas on a particular cluster.

## Check availability across a release

Use `--profile application` on a release containing its own backends and
scaling targets. This profile also works in `aps preview` and `aps render`.
Use `policyProfiles.application` to catch the same failures in TSX.

- `policies.serviceSelectors` and `policies.servicePorts` check declared
  backends, including names, port protocols and headless Service ports.
- `policies.replicaOwnership` requires each v1 or v2 HorizontalPodAutoscaler
  to select one local Deployment, ReplicaSet, StatefulSet or ReplicationController.
  It rejects competing HPAs, an inverted range and an explicit
  `spec.replicas` on the target. Use `replicas: "external"` with
  [httpService](typescript-authoring.md#use-the-same-http-defaults-in-a-component)
  to leave the field out.
- `policies.disruptionBudgets` checks each declared `policy/v1` budget.
  Its nonempty selector must match one replicated workload. Two budgets
  cannot select the same Pod template. At the declared count or HPA
  minimum, the budget must preserve a healthy replica and allow at least
  one voluntary eviction. Kubernetes rounds percentages **up**. With
  three replicas, `minAvailable: "67%"` prevents any healthy eviction
  and `maxUnavailable: "67%"` permits evicting all three.

These rules assume a complete inventory. A team that splits Services,
autoscalers or application resources across releases can select individual
rules in its own [platform policy](#enforce-a-platform-teams-rules).
Existing live objects, other scale writers and actual readiness require
cluster checks. A release without a budget still needs a separate rule
if the team requires one.

## Show policy findings in code review

Run from the repository root. Pick the command that matches your input.

```sh
aps lint --source examples/guardrails/program.tsx --format sarif > site.sarif
aps lint --artifact work/site --source-root examples/guardrails --format sarif > plan.sarif
aps lint --file deploy/release.yaml --format sarif > release.sarif
```

The default output is JSON. With `--format sarif`, the same decision
produces a [SARIF 2.1.0 report for code scanning](https://docs.github.com/en/code-security/reference/code-scanning/sarif-files/sarif-support).
Each error identifies a rule, resource, field and source location. An
approved plan produces an empty results array. The run's
`properties.apsides` records the IR digest, profile, status, finding limit
and any manifest or platform rule receipts.

Keep the lint step's exit code. A denial writes the report and exits 1.
Configure a separate upload step to run even after a denial. Block
publication on any failed lint step, including one without a valid report.
GitHub's SARIF upload action can compute fingerprints from checked-out files.
Review custom rule messages before sharing reports.

For TSX the source location points into the project containing the entry
file. An artifact contains project-relative names. Use `--source-root` to
place them under the correct directory in this checkout. Apsides never
opens those files when linting an artifact. Use paths under the repository
root without `..`. Save rendered YAML or JSON to a file to get clickable
locations. Standard input uses the virtual URI `apsides:stdin`.

## Enforce a platform team's rules

Keep the policy entry point in a separate, protected checkout. Export a
nonempty array of policies as the default export of a TypeScript file.
For example, this is one of the rules in `examples/guardrails/platform/rules.ts`.

```ts
import { Deployment, resourcePolicy } from "@apsides/kubernetes";

export default [
  resourcePolicy("platform/no-automatic-token", Deployment, ({ desired, deny }) => {
    if (desired.spec?.template.spec?.automountServiceAccountToken !== false) {
      deny("spec.template.spec.automountServiceAccountToken", "disable automatic API credentials");
    }
  }),
];
```

Create a source lock in the policy directory with
`aps lock --source platform/rules.ts`. Include local helpers and generated
CRD modules with `--modules`. Review and commit the policy and its lock.
Run `aps lint --artifact work/site --profile production --rules platform/rules.ts`
with those protected inputs. The selected built-in checks always run.
Repeated IDs, invalid exports, asynchronous rules and stale locks fail the
check. Use `--diagnostics` for local debugging only.

The compiler checks the policy types and builds two independent, closed
bundles. Each evaluation gets a fresh isolated runtime and the same hardened
inventory. The report includes `platform.lockDigest` and
`platform.bundleDigest` along with `irDigest`. Match the lock digest to the
protected revision and reject a missing platform receipt. A reviewer can
then identify both the release and the checks that ran. Keep messages free
of object values. The policy can see the full declared inventory.

For an example that limits the values a release job can supply, see the
[Tartan rules](../../compatibility/gitops/tartan/rules.ts). They check the
repository of each application, init and companion image, and the Git
revision passed to the application. The [Academy workflow](gitops.md#let-ci-change-release-values)
runs those rules alongside the built-in GitOps profile on both the reviewed
baseline and subsequent promotions.

## Write a typed resource rule

Use `resourcePolicy` with the component you already import. A callback for
`Deployment` gets Deployment fields, and a generated CRD component supplies
its own schema. The match includes group, version and kind.

```ts
import { Deployment, policies, policyProfiles, requireLabels, resourcePolicy } from "@apsides/kubernetes";

const redundancy = resourcePolicy("platform/multiple-replicas", Deployment, ({ desired, deny }) => {
  if ((desired.spec?.replicas ?? 1) < 2) {
    deny("spec.replicas", "provide a second replica for disruptions");
  }
});

export const rules = [
  ...policyProfiles.production,
  policies.serviceSelectors,
  policies.servicePorts,
  requireLabels("app.kubernetes.io/name", "app.kubernetes.io/managed-by"),
  redundancy,
];
```

Import the array into `program.tsx` and pass `policies={rules}` to the
`Controller`. The example includes `rules.ts` in its source lock. Refresh
the lock after reviewing edits to an existing locked module.

```sh
target/debug/aps lock --source examples/guardrails/program.tsx --refresh
target/debug/aps check --source examples/guardrails/program.tsx --diagnostics
```

Try changing the replica count from two to one in a disposable copy. The
check should point to the Deployment and `spec.replicas`. For a workload
whose replica count belongs to an autoscaler, check the autoscaler's minimum
instead of imposing this example's rule.

## Check relationships across objects

Use `resourcesOf(resources, Component)` when you know which Kubernetes type
to look for. It returns the desired objects for that exact API version and
kind, including objects declared later. The editor knows the fields of
built-in components and generated CRDs. Scope the search to the appropriate
namespace. For example, a team can require a same-name disruption budget.

```ts
import { Deployment, resourcePolicy, resourcesOf } from "@apsides/kubernetes";
import { PodDisruptionBudget } from "@apsides/kubernetes/policy/v1.ts";

export const hasBudget = resourcePolicy("platform/has-budget", Deployment,
  ({desired, resources, deny}) => {
    const {namespace, name} = desired.metadata;
    const budget = resourcesOf(resources, PodDisruptionBudget).find(({metadata}) =>
      metadata.namespace === namespace && metadata.name === name);
    if (!budget) deny("metadata.name", "declare a matching PodDisruptionBudget");
  });
```

Names alone cannot tell you which Pods the budget covers. The
[guardrails example](https://github.com/rawkode/apsides/blob/main/examples/guardrails/rules.ts)
also requires identical, nonempty `matchLabels`, no selector expressions and
`minAvailable: 1`. An empty selector on a `policy/v1` budget selects *every*
Pod in its namespace. Adjust the convention for workloads with different
replica counts and availability requirements.

Use `matchesSelector(selector, labels)` to test a Kubernetes
`LabelSelector`. An absent selector matches nothing and `{}` matches
everything. Set the appropriate default for each API. Requirements are
combined with AND, and `NotIn` also matches an absent key.

The [site's independent platform rules](https://github.com/rawkode/apsides/blob/main/examples/guardrails/platform/rules.ts)
also check [NetworkPolicy isolation](https://kubernetes.io/docs/concepts/services-networking/network-policies/).
The static site needs no outbound connections. The rule looks at the
Deployment's Pod labels, selects NetworkPolicies in the same namespace
and checks both label maps and selector expressions. A matching policy
must explicitly cover `Egress`. Every matching policy must omit outbound
grants. Kubernetes combines grants across policies, so adding an allow
rule next to a deny-all rule would reopen egress.

This check covers declared labels and policies in the submitted inventory.
Labels supplied by controllers, policies from other owners and actual
packet filtering require separate checks on the destination cluster.

`definePolicy` visits each managed resource with access to the whole inventory,
including later declarations. For example, a platform may require managed
namespaces to be declared in the same release.

```ts
import { definePolicy } from "@apsides/kubernetes";

export const localNamespaces = definePolicy("platform/local-namespaces", ({ resource, resources, deny }) => {
  if (resource.namespace && !resources.some(other =>
    other.apiVersion === "v1" && other.kind === "Namespace" && other.name === resource.namespace
  )) {
    deny("metadata.namespace", "declare this namespace in the same release");
  }
});
```

Select this rule only for a release that owns the namespaces. Similarly,
`policies.serviceSelectors` checks for matching Pod or workload labels in
the same namespace. Enable it for complete inventories. A selectorless
Service or a Service backed by a different release needs a different review.

Add `policies.servicePorts` to require a matching container port and protocol
on **every** selected Pod or workload template. The rule resolves named and
numeric targets on regular containers and on init containers with
`restartPolicy: Always`. It defaults the protocol to TCP. This is stricter
than Kubernetes, which allows a numeric target without a declared port.
For a headless Service, it also requires the Service port to match the
resolved container port. Clients using DNS connect directly to Pod IPs.
Pair it with `serviceSelectors` to catch an empty set of backends.

Rules run synchronously on the frozen desired plan during both isolated
evaluations. They cannot change it. Use unique rule IDs and short messages
without field values. One controller accepts up to 64 rules. Local compilation
shows up to 20 findings. The independent checker stops at 128 findings and
sets `limitReached`. Rerun after correcting violations.

## Keep the cluster checks

Review the installer separately from the workloads it installs. Kubernetes
checks that a Role creator can grant the requested permissions. A release
that installs a powerful operator can therefore widen its own controller's
access. The [Waddle rehearsal](gitops.md) checks that the operator installer
and the single-image publisher have different rights. A `ClusterRole` may
also be bound inside a single namespace. Review its bindings and who can
create new ones before accepting an exception.

The security rules use the [Kubernetes 1.34 Pod Security Standards](https://v1-34.docs.kubernetes.io/docs/concepts/security/pod-security-standards/)
as a reference. They cover host access, privilege escalation, capabilities,
seccomp, non-root execution, restricted volumes, AppArmor, SELinux, sysctls
and host overrides on probes and hooks. Linux-only controls account for
`spec.os.name`. Use Pod Security Admission on the target and dry-run against
the exact API server, CRDs and admission configuration you deploy to.

The GitOps rules check digest pins on container images, image volumes and
Flux OCI sources. They also check full Git revisions, explicit Helm chart
versions and single or multiple Argo CD application sources. Verify
signatures and review source ownership separately.
A digest identifies bytes. It gives no guarantee about who built them.

Author-selected rules travel with the source and can be removed in a source
change. Independently maintained checks and admission policies remain essential.
Evaluate [third-party policy tests](https://kyverno.io/docs/kyverno-cli/reference/kyverno_test/)
on the rendered output when the cluster enforces additional rules.
