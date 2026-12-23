# A small site with platform checks

The site serves HTTP on port 8080 as UID 101. Two replicas share a Service.
The public image reference lives in [release.values.json](release.values.json).
The program uses `pinnedImage(release.image)` to validate the digest before
constructing the Deployment. Refresh the lock after reviewing a new digest.
A disruption budget keeps one available during voluntary disruptions.
The namespace enforces the restricted Pod Security Standard. A NetworkPolicy
allows ingress from Pods in the namespace and denies egress when the cluster's
network provider enforces these rules. A read-only root filesystem leaves
only a size-limited scratch volume writable under `/tmp`.

From the repository root, select a new output directory.

```sh
cuenv task install
cuenv task build
mkdir -p work
target/debug/aps compile --source examples/guardrails/program.tsx --output work/guardrails
target/debug/aps verify --artifact work/guardrails
target/debug/aps lint --artifact work/guardrails --profile production \
  --rules examples/guardrails/platform/rules.ts
target/debug/aps render --artifact work/guardrails > work/guardrails.yaml
```

Review the five objects before handing the YAML to a GitOps reconciler.
There is no public ingress, cloud credential or external service dependency.
A single-node development cluster demonstrates the rollout. Availability
through a node outage requires independent failure domains and capacity.

[The rules](rules.ts) require labels, a matching Service selector and at least
two Deployment replicas. They look up the disruption budget in the same
namespace and require the same name, nonempty Pod labels and one available
replica. The built-in application profile adds port, scale ownership
and disruption checks to the production rules.
`cuenv task examples` checks the valid inventory and a disposable variant
with one replica, an empty budget selector and non-root execution disabled.
The variant must report all three violations with their source locations.

The [separate platform rules](platform/rules.ts) disable automatic API
credentials and check outbound isolation across all matching NetworkPolicies
in this inventory. The example test adds an overlapping allow rule and
checks a Deployment in a different namespace with only ingress isolation.
Both must fail. The isolated Deployment must still pass. Check connectivity
on a cluster with a network provider that enforces NetworkPolicy.

Read [Kubernetes policy in TypeScript](../../docs/guides/policies.md) for
reusable component rules, whole-inventory checks and independent CI enforcement.
