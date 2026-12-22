# Fixed replicas to an external scaler

**Research experiment for [B5 and D4](../../../docs/ROADMAP.md).** This lab
exercises Kubernetes [server-side apply](https://kubernetes.io/docs/reference/using-api/server-side-apply/)
and the [HPA replica handoff](https://kubernetes.io/docs/concepts/workloads/autoscaling/horizontal-pod-autoscale/).
Native Apsides autoscaling remains blocked. The experiment has no live-cluster
option and never reads a kubeconfig.

## Run

Use Python 3.10+ and the standard library. For the API drill put OpenSSL 3,
kube-apiserver v1.34.3 and etcd v3.6.5 on PATH and allow IPv4 loopback sockets.
From the repository root run

```sh
python3 -B -m unittest discover -s examples/fleet/handoff -v
python3 -B examples/fleet/handoff/run.py
```

The first command runs six offline regressions. The second launches the
[private control plane](../lab/control_plane.py) with fresh identities and
storage. It fails on any missed refusal, failed read-back or unexpected API
result. It prints one compact JSON object on success after teardown.

## Ownership and evidence

1. An enrolled Deployment starts at four replicas under the `delivery` field
   manager. An independent reader pins the Service, HPA and Deployment and
   checks the scale view. The fixture retires the fixed worker's RoleBinding,
   checks HTTP 403 and waits for every synchronous request to finish.
2. The transfer identity applies **the same count** through `/scale` as
   `autoscaler`. Both field managers temporarily own that value. Only the
   transfer actor can submit that request. The fixture retires this actor
   before authorizing the release identity.
3. The release identity applies the enrolled Deployment under `delivery`
   with `spec.replicas` absent from the actual body. The reader requires
   four replicas and sole `autoscaler` ownership through the scale
   subresource. Only then does the simulated HPA worker receive update access
   to the named `/scale` resource.
4. A real conditional scale update sets five replicas. A second one moves
   to six during the next image change's dry run. The approval becomes stale.
   The API separately rejects the stale write and an explicit attempt to
   restore four with HTTP 409. A fresh image change succeeds with six.
5. A stale Deployment status and then a competing HPA independently prevent
   rollback. After status recovery and removal of the competing fixture,
   a fresh approval reverts only the image. The rollback creates generation
   five. The Service, including its UID, version and selector, stays unchanged.
   A final same-value lifecycle claim from another manager blocks further sync.

[Approval checks](contract.py) verify the allowed step, predecessor drain,
Deployment UID, resourceVersion, generation, complete spec and ownership,
route identity, HPA target, policy and status before preview and again before
the write. This API omits HPA generation on initial creation. The test monitor
pins its acknowledgement to the HPA UID and resourceVersion, and checks the
observed generation when present. The fixture rejects concurrent, forged,
expired, revoked and replayed grants. All apply calls set `force=false`.
Updates to existing objects include UID and resourceVersion.

## Recorded result and recovery

On Kubernetes v1.34.3, `passed` was true. The `replicas` and
`simulatedAvailable` arrays both held `[4,4,4,5,6,6,6]` at enrollment, shared
ownership, omission, first scale, concurrent scale, sync and rollback.
`replicaManagers` records the sorted owners at those same checkpoints.
`unsafeOmission` uses a separate unserved Deployment and reverses the order.
The API defaulted its count from four to one and the monitor reported the
corresponding simulated availability loss. The report records both HTTP
conflicts, Service preservation and the two rollback holds.

On any ambiguous result, pause both delivery and rollback. Confirm the
original UIDs, active policy, scale owner, actual replica count, readiness
and writer drain before a new review. A lost reply leaves the fixture
paused. Its offline test rejects retries and rollback. Never force a field
transfer or restore an old replica count to resolve uncertainty.

The object storage, RBAC, conflicts, defaults and managed fields are real.
The test supplies scaling decisions, readiness, controller status, approval,
clock and drain evidence. No HPA controller, Pods or Service traffic run.
The availability samples cannot establish continuous availability. RBAC
restricts objects and verbs. Field-level constraints require separate
enforcement. The field manager string is client supplied.
The in-memory checks cannot fence other writers or make
cross-object reads atomic. A production transfer requires independent trusted
approval, durable recovery, admission controls and live workload evidence.
