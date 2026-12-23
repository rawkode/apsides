---
title: Choosing an authoring and delivery workflow
description: Compare TypeScript constructs, manifest renderers, policy checks and Kubernetes reconcilers using a concrete release.
---

Start with the system that owns the objects today. A chart may produce a
Deployment, Flux may apply it, and a controller may watch its configuration.
Changing the way a team writes the Deployment does not require moving
ownership. Pick one writer for each field before making that decision.

## Which parts should stay in the pipeline?

| Existing workflow | Capability worth keeping | Where Apsides fits |
| --- | --- | --- |
| [cdk8s constructs](https://cdk8s.io/docs/latest/reference/cdk8s/typescript/) and [cdk8s-plus](https://cdk8s.io/docs/latest/reference/cdk8s-plus-37/typescript/) | Compose an application from higher-level constructs and drop down to Kubernetes objects when necessary. | Create a TSX component with typed props. Compose generated GVK components and check the full inventory with a policy. An existing construct can supply the initial YAML. |
| [Pulumi Kubernetes](https://www.pulumi.com/registry/packages/kubernetes/api-docs/yaml/v2/configgroup/) and [transforms](https://www.pulumi.com/docs/iac/concepts/options/transforms/) | Coordinate Kubernetes resources with dependencies in a broader infrastructure graph. | Keep infrastructure dependencies and state in their owner. Import the rendered Kubernetes boundary. Make defaults explicit in components and check the result in a separate release job. |
| [Helm](https://helm.sh/docs/helm/helm_template/) and [Kustomize](https://kubernetes.io/docs/tasks/manage-kubernetes-objects/kustomization/) | Reuse packaged templates and layered overlays. | Render pinned inputs, then import the result. Retain chart hooks, lookups, substitutions and upgrade semantics with the tool responsible for them. |
| [Flux Kustomizations](https://fluxcd.io/flux/components/kustomize/kustomizations/) | Resolve sources and substitutions, order reconciliations with `dependsOn`, wait for health and prune an inventory. | Keep the Flux roots. Publish the reviewed static render to a source those roots consume. Capture the final substituted objects when checking release coordinates. |
| [Argo CD phases and waves](https://argo-cd.readthedocs.io/en/stable/user-guide/sync-waves/) | Gate synchronization on phases, health and waves. | Preserve annotations and keep the application sync policy in Argo CD. Inspect the rendered objects for hook annotations and ordering constraints. |
| [Kyverno tests](https://kyverno.io/docs/kyverno-cli/reference/kyverno_test/) and [Pod Security Admission](https://kubernetes.io/docs/concepts/security/pod-security-admission/) | Test the cluster's rules with positive and negative inputs and enforce them at admission. | Use typed checks to point authors to TSX locations earlier. Test the resulting Pod against the cluster as well. Admission can see defaults and mutations that are absent from the source. |

## Compare the same change

Use one real release, an image update and one deliberately invalid variant.
The [Academy and Waddle rehearsal](gitops.md) and the
[guardrails example](policies.md) supply repeatable inputs.

1. **Measure fidelity.** Render the original and the candidate at fixed
   revisions. Compare all named objects and all desired fields, including
   unknown CRD fields. Preserve list order. Review each normalization.
2. **Try the editor on a clean checkout.** Restore types, request completion
   inside an operator's nested spec and misspell a property. Check that the
   editor and CLI agree on what is legal. Run `cuenv task authoringEditorCheck`
   for the language-service test.
3. **Review the release.** Run [`aps diff --desired`](surface-diff.md).
   Check permissions and ownership as well as changed paths. An image-only
   update should not add permission to read Secrets.
4. **Exercise a failure.** Reduce an application's replica count below the
   platform minimum or request a privileged container. Check the rule ID,
   object identity, source location and failing exit status. Verify the
   artifact independently with a platform-selected policy.
5. **Prove convergence.** Apply to a disposable cluster under the generated
   access rules. Repeat the apply, promote a second revision and restore
   the first. Verify identities, generations, rollout health and traffic.
   Record API checks and workload checks separately.

### Review a cdk8s construct

This example uses `cdk8s@2.70.142`, `cdk8s-plus-34@2.0.66` and
`constructs@10.8.1`. In a project with those packages installed, save
the following as `site.ts`.

```ts
import { App, Chart, Size } from "cdk8s";
import { Deployment, Probe, Volume } from "cdk8s-plus-34";

const app = new App();
const chart = new Chart(app, "site", { namespace: "web" });
const tmp = Volume.fromEmptyDir(chart, "scratch", "tmp", { sizeLimit: Size.mebibytes(32) });
const site = new Deployment(chart, "api", {
  replicas: 2,
  containers: [{
    name: "http",
    image: "docker.io/nginxinc/nginx-unprivileged@sha256:9b87ad3dd9f431c733f19dfb278c7eb3dba9dca381942c79818bb42f1a566a83",
    portNumber: 8080,
    volumeMounts: [{ path: "/tmp", volume: tmp }],
    readiness: Probe.fromHttpGet("/", { port: 8080 }),
  }],
});
site.exposeViaService({ ports: [{ port: 80, targetPort: 8080 }] });
console.log(app.synthYaml());
```

```sh
bun run site.ts > site.yaml
aps lint --file site.yaml --profile application
```

The first lint should fail with two `security/pods` findings. In a
Kubernetes 1.34.3 restricted namespace, admission rejected the Pod from
this template for the same two reasons. Add `Capability` and
`SeccompProfileType` to the `cdk8s-plus-34` imports and set the following
on the container.

```ts
securityContext: {
  capabilities: { drop: [Capability.ALL] },
  seccompProfile: { type: SeccompProfileType.RUNTIME_DEFAULT },
},
```

Repeat both commands. The revised template passed the application profile
and a Pod admission dry run. Replacing the digest with `:latest` and
removing the readiness probe adds two independent findings. Pod Security
does not check either property.

Keep the construct as the source if it already serves your team. To try
TSX, [import the render](gitops.md#start-with-a-kustomize-root). In this
comparison, both generated names, selectors and every other field survived
import, compilation, export and a Kustomize build. The Service's empty
`externalIPs` list adds no external address. Check workload behavior and
traffic separately.

### Why a resource count can miss a change

In the [Tartan rehearsal](gitops.md#review-a-tartan-configuration-change),
both Kustomize builds contain 21 objects. Adding one build version changes
the generated ConfigMap name. The release review needs three answers.

- **Kustomize** shows which ConfigMap the Deployment will mount.
- **Apsides** shows the replacement, the changed Deployment fields and
  the names added to and removed from the controller's permissions.
- **Flux** applies the change. The drill checks that it prunes only the
  retired ConfigMap and preserves the other 20 object identities on
  promotion and rollback.

An image-only job should fail this review. Its allowed fields exclude the
configuration and volume reference, even when every image has a digest.

## When to choose a native controller

Use a static render when another reconciler owns the desired objects. Choose
the [native build](build-and-deploy.md) when a release must also execute a
reaction, watch a projected input or run a bounded [event handler](event-handlers.md).
Build and verify its image and review the generated RBAC, inputs, egress,
output and deletion permissions. A YAML export cannot implement the runtime
parts of that contract.
