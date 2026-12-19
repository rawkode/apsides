# A fleet rollout driven by a TypeScript function

Run `cuenv task fleetApiTest` from the repository root. This exercise uses
the pinned, disposable Kubernetes API, etcd, mTLS admission, isolated test
identities and a production-mode V8 bundle. No cluster context is required.
The fixture pins the lock for this directory in a copy of the shop catalog.
Each of seven targets gets its own compiled artifact. The QA artifact is
the one submitted to the API.

An external publisher announces the SHA-256 digest of a refreshed catalogue.
The TypeScript function validates the message and normalizes hex case.
`rolloutOn` derives the Pod template revision from the resulting data.
The application is a stand-in. This measures the Deployment change. A
separate workload probe must demonstrate that a running process loaded the
expected catalogue before promotion.

| Named object | Who can change it | What admission checks |
| --- | --- | --- |
| `catalogue` | Enrolled `signal-catalogue` service account | Existing object UID and publisher UID, data only |
| `catalogue-revision` | Active, enrolled generation | Metadata-only bootstrap, then exact output UID, reviewed label and current input checkpoint |
| `shop` Deployment | Active generation | Exact reviewed workload with the independently derived Pod template revision |

The platform first provisions the input and grants `get` only on the named
signal objects to the verifier. It adds a `signals` field to the protected
writer file. Illustrative values below stand for independent API reads.

```json
{
  "publishers": {
    "refresh-input": {
      "account": "signal-catalogue",
      "accountUid": "<publisher service account UID>",
      "uid": "<catalogue ConfigMap UID>"
    }
  },
  "outputUids": { "refresh-result": "<catalogue-revision ConfigMap UID>" }
}
```

Use an empty `outputUids` map during creation. A trusted enrollment step
checks the created resource, generation, label and UID before rotating the
protected file. A replacement needs a new enrollment. Neither the application
nor the publisher can edit these pins. Reserve the `signal-` account prefix in
the control namespace for isolated publishers. Never reuse the writer, profile
publisher or admission identities. Revoke and drain before replacing any pin.

The verifier reads at most eight distinct signal ConfigMaps per mutation
and repeats each named read to detect changes during validation. Only directly
observed non-sensitive ConfigMaps feed a handler. An output may feed a rollout.
The profile is a guard, never a signal. Live environment injection, arbitrary
volumes and Secret inputs remain outside this fleet workload contract.

The Kubernetes root CA publisher owns `kube-root-ca.crt`. It cannot be
enrolled as a fleet signal, output or managed ConfigMap. A handler with no
outputs can still receive its own independently enrolled input updates.

The checkpoint identifies the code and inputs. Correctness of output data
depends on the enrolled runtime and reviewed handler. Admission does not
execute user code. Independent reads across objects cannot make a Kubernetes
transaction. Recheck the active generation and effective configuration during
convergence and before declaring health. A freeze prevents new admissions.
Drain previously admitted writes before publication.

## Admission checks

The [admission lab](lab.py) uses real conditional server-side apply with separate field managers
and exercises five V8 invocations. A, replay of A, uppercase A, B and replay
of B must produce exactly three checkpoints, two template revisions and
Deployment generations `1, 1, 1, 2, 2`. Twenty negative cases cover bootstrap,
publisher isolation, stale and missing revisions, replaced identities and
profile freeze. The verifier cannot list ConfigMaps or Secrets. The harness
explicitly drives the events and uses a simulated registry transition.
No QA health is issued. Staging remains held.
## Continuous reconciliation

The [continuous lab](continuous.py) starts the production reconciliation loop
with its own V8 instance, signed profile, inventory and exact compiled RBAC.
The Kubernetes 1.34.3 Deployment and ReplicaSet controllers act on the results.
A metadata-only audit policy counts every Deployment mutation request from
the runtime, including a no-op PATCH. A rejected dry run also fails the test.
The audit includes the final shutdown. The initial release creates one ReplicaSet. A new catalogue digest must yield
exactly one more. Replaying that digest, changing its hexadecimal case and
restarting the process must keep the same two ReplicaSets and template.

A separate namespaced check starts with two managers co-owning a ConfigMap
key. Apsides must give up that field even though the stored data will stay
the same. The peer must then be able to edit it without force.

The handler checkpoint can advance for equivalent input. Rollouts wait for
a fresh observation after every handler commit. While a dependency is
unsettled the controller reports `handler-output-pending`. A malformed
event must leave the last good output and Deployment intact. A correction
published while the process is stopped must be discovered on restart.

The test uses a direct, loopback-only client and a disposable service account.
It initializes the protected activation and policy through a test bridge and
reports `none-fixture` for filesystem lockdown. Production startup, the
mTLS proxy and real registry handoff require separate checks. No kubelet or
application runs in this drill. The journal must continue to hold staging.
