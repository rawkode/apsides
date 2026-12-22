# Enroll the cluster-owned environment

The sample uses `apsides-system` as its platform namespace. Review all names and permissions before installation. Run this step with a platform identity, never with a PR or application token.

1. Protect the platform and workload namespaces. Reserve label updates, impersonation, RBAC changes and platform service account use for trusted operators. Prevent other workloads from mounting or requesting those accounts' tokens.
2. Under exclusive platform control, create `apsides-environment` in each namespace **before** enabling the labels below. The canonical ConfigMap holds exactly `profile.json` and `observations.json`. Each workload namespace initially has an empty projection. Pin each UID independently. Alternatively, after enforcement is active, only `system:serviceaccount:apsides-system:profile-enroller` may create these reserved objects. Give it temporary create access only for enrollment, then revoke it.
3. Install [profiles.yaml](profiles.yaml) on a cluster with stable ValidatingAdmissionPolicy support. Label the platform namespace `apsides.dev/profile-role=source` and each isolated workload namespace `apsides.dev/profile-role=projection`. Confirm enforcement before allowing application access.
4. Render the roles with `python3 examples/fleet/platform/access.py shop-staging` on **each** staging cluster. The argument is the workload namespace. The domain IDs `shop-stg-eu` and `shop-stg-us` identify controllers. If a cluster hosts multiple enrolled workload namespaces, pass all of their names together. Review and apply the full set once per cluster. Check effective permissions including additive grants.
5. Capture with `profile-reader`. Run `aps fleet project` with the same enrollment arguments as `capture`, plus `--target stg-eu` and the **publisher's** credential. The publisher verifies live state and updates the exact UID and resource version. Refresh well inside 90 seconds. The source observation independently expires at 300 seconds and a preview can expire sooner.
6. Verify with `aps fleet verify --platform platform.json --cluster stg-eu --target stg-eu --ca ca.pem --token-file verifier.token` using a short-lived `profile-verifier` credential and **no signing key**. This checks the source, namespace UID, projection, signature and freshness. The reader cannot read a projection. For US select `stg-us` as both cluster and target and use its own CA and credentials.
7. Probe a forbidden profile patch with server dry-run. Verify that admission rejects it and no other identity has unauthorized write access. Test the [writer webhook](ADMISSION.md) separately and keep application access closed until these checks pass.

## Check the generated runtime permissions

The [shop compiler tests](../test_compile.py) compare the example against the following ConfigMap grants. Platform roles and runtime permissions belong to different identities. Neither needs to list Nodes. Supply capacity observations from a separately authorized source.

| Namespace | Runtime ConfigMap access |
|---|---|
| `shop-staging` | Get and watch `apsides-environment`. List by exact name for the projection and `apsides-environment-binding`. Patch only the binding. Kubernetes RBAC grants create throughout the namespace. |
| `apsides-system` | Get the domain's activation, inventory and policy. Update only its inventory. No read of the source profile. |

RBAC cannot constrain create by resource name. The reserved-name admission policy must deny a runtime attempt to create the projection even while the ConfigMap is absent. The writer webhook restricts the other workload mutations. Never rely on the role alone for object ownership.

The telemetry identity can refresh the sample while preserving the stable profile. Stable changes require a [dedicated cutover identity and epoch admission](ADMISSION.md) with the cohort frozen and drained. The projector cannot edit the source. Deletion and replacement require an explicit retirement procedure. A signature, resource version or API dry-run alone cannot establish drain.

## Local acceptance

With `etcd` 3.6.5, `kube-apiserver` and `kubectl` 1.34.3, OpenSSL 3 and a built CLI on the machine, run the following command from the repository root.

```sh
python3 examples/fleet/lab/exercise.py
```

It starts two independent, disposable loopback API servers and etcd stores with random credentials, separate CAs and no ambient kubeconfig. It exercises RBAC and admission, captures both live staging ConfigMaps, attempts cross-cluster substitutions, refreshes telemetry, checks conditional updates and compiles the two targets. The remaining five targets use synthetic evidence. Run on a trusted isolated worker since the local test etcd endpoints use loopback HTTP. No worker nodes, scheduling, external identity exchange or traffic routing are involved.
