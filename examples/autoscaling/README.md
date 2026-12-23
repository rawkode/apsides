# Hand replica counts to Kubernetes

[program.tsx](program.tsx) renders a restricted HTTP Deployment, Service,
disruption budget, NetworkPolicy, Namespace and a
[HorizontalPodAutoscaler](https://kubernetes.io/docs/concepts/workloads/autoscaling/horizontal-pod-autoscale/).
The HPA targets 65% of requested CPU across three to six replicas.

`httpService({ ..., replicas: "external" })` omits `spec.replicas` from the
Deployment. A normal GitOps sync can then update Pod settings without
continually resetting the horizontal controller's decision. The budget
keeps at least one healthy Pod during voluntary disruptions.

## Inspect the release

From the repository root, after `cuenv task install` and `cuenv task build`, run

```sh
set -eu
aps=target/debug/aps
work=$(mktemp -d)
entry=examples/autoscaling/program.tsx
"$aps" compile --source "$entry" --output "$work/plan"
"$aps" lint --artifact "$work/plan" --profile application
"$aps" render --artifact "$work/plan" --profile application --directory "$work/root"
kubectl kustomize "$work/root"
```

Look for `scaleTargetRef.name: site` on the HPA and an absent replica count
on the Deployment. Try `minReplicas: 1` in [release.values.json](release.values.json)
and run `target/debug/aps preview --source examples/autoscaling/program.tsx --diagnostics`.
At that scale the budget prevents every healthy voluntary eviction.
Restore the reviewed value before compiling again.

## Change an existing owner

**Do not remove the last owner's replica field in one step.** The API server
can reset the count to one. First verify that the fixed writer has stopped
and no other autoscaler or in-flight operation can change the target.

The [kind exercise](../../compatibility/autoscaling.py) uses a disposable
cluster and synthetic release values. Run it with `cuenv task sitesKind`
after the [cluster prerequisites](../../docs/guides/typescript-authoring.md#test-the-sites-on-kind).

1. Apply a fixed two-replica version and verify sole ownership of the count.
2. Have a temporary field manager apply exactly the live count using
   server-side apply. Read back both owners, the UID and generation.
3. Omit the field from the delivery manager's next apply. Verify the
   unchanged Deployment and temporary owner before installing the HPA.
4. Raise the minimum to three. Verify the controller's update through
   `/scale`. Replay the release and check the generation stays unchanged.
5. Set both bounds to two, then roll back to the original range. Check every
   Pod and Service over HTTP, ready endpoint membership, the disruption
   allowance and the scale owner after each change.

The single-node kind cluster exercises the HPA's bounds without a metrics
server. CPU-driven scaling requires a working resource metrics API. A new
Deployment may start with the Kubernetes default of one replica before
the first HPA reconciliation. The [fleet handoff experiment](../fleet/handoff/README.md)
covers stale writes and authorization with a simulated scaler. The restricted
fleet delivery profile still refuses autoscaled targets.
