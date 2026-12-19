# Compare preflight with the Kubernetes scheduler

This D2/D6 drill uses kube-apiserver, kube-scheduler and the Deployment and ReplicaSet controllers at v1.34.3, with etcd v3.6.5. Use Linux amd64, Python 3.12, OpenSSL 3, the project toolchain and the [pinned binaries](../../../scripts/fleet_api_tools.sh). Allow loopback listeners. The test creates and removes a private control plane. It cannot target an existing cluster.

```sh
cuenv task build
cuenv task install
python3 -B examples/fleet/scheduling/run.py
```

The QA fixture seals one release, reserves one ticket and supplies one cluster snapshot. Five synthetic Nodes are Ready, one is cordoned. The four eligible Nodes have a combined 40m CPU, 64Mi memory and four pod slots. There is no other workload. This deliberately simple test collector can equate allocatable capacity with remaining capacity **only** in that empty cluster. It checks UIDs, versions, totals and conditions each time. The namespace budget is a fixture. These identities are private to the disposable control plane. No runtime or deployment role gains permissions.

For each layout, `aps fleet attest-placement` signs the measurements. Eight incorrect combinations of cluster, target, key, snapshot, ticket digest, inventory, timestamp and observation digest must fail. Compare the accepted signature against an independent OpenSSL signer. Then use [preflight](../../../crates/fleet/PLACEMENT.md) to evaluate the exact approved release.

| Layout | Preflight | Independent observation |
| --- | --- | --- |
| Two CPU-only and two memory-only nodes | Hold with zero slots | Submit only an unowned Pod probe with the same container specification. Require an Unschedulable condition naming both CPU and memory. Delete just that probe with UID and version preconditions. |
| Four nodes with 10m CPU, 16Mi memory and one pod slot each | Four slots for a one-replica workload plus one surge slot | Submit the exact approved Deployment in the lab. Observe a controller-owned ReplicaSet and Pod. Confirm the Pod binds to one of the unchanged, eligible Nodes with the expected image and resources. |

The control plane creates real API objects. The test posts those objects independently of the protected deployment path. The Nodes have no kubelets, container runtime or service network. Require zero available replicas, a pending ticket and no staging eligibility. A successful bind alone must never advance the release.

`cuenv task fleetApiTest` saves the summary under `work/fleet-evidence/api-*/scheduling.json`. This drill does not establish rollout availability, admission parity with a production cluster, a capacity reservation or application health.
