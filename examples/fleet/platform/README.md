# Enroll the cluster-owned environment

The sample uses `apsides-system` as its platform namespace. Review all names and permissions before installation. Run this step with a platform identity, never with a PR or application token.

1. Install `profiles.yaml` on a cluster with stable ValidatingAdmissionPolicy support. Label the platform namespace `apsides.dev/profile-role=source` and each isolated application namespace `apsides.dev/profile-role=projection`. Reserve namespace updates, impersonation, RBAC changes, and platform service account use for trusted operators. In particular, prevent other workloads from mounting or requesting their tokens.
2. Bootstrap the two named ConfigMaps under exclusive platform control before opening a namespace to tenants. Alternatively, grant a temporary `profile-enroller` service account in `apsides-system` permission to create ConfigMaps only during enrollment. Pin each UID independently. The canonical ConfigMap holds exactly `profile.json` and `observations.json`. Each workload namespace initially has an empty `apsides-environment`. Kubernetes assigns its UID before any signature is issued.
3. Render the roles with `python3 examples/fleet/platform/access.py shop-staging` on **each** staging cluster. The argument is the workload namespace. The domain IDs `shop-stg-eu` and `shop-stg-us` identify controllers. If a cluster hosts multiple enrolled workload namespaces, pass all of their names together. Review and apply once for the full namespace set. Check **effective** additive RBAC using each identity. No Node listing is granted. Supply capacity observations from a separately authorized telemetry source. The runtime's existing IR-generated permissions use the single declared ConfigMap name for get/list/watch.
4. Run `aps fleet project` with the same enrollment arguments as `capture`, plus `--target stg-eu`, using the **publisher** credential. Refresh well inside 90 seconds. The publisher reads live state and replaces the exact UID and resource version. The source observation independently expires at 300 seconds and a preview can expire sooner. For EU run `aps fleet verify --platform platform.json --cluster stg-eu --target stg-eu --ca ca.pem --token-file verifier.token` with a short-lived `profile-verifier` credential and **no signing key**. The `profile-reader` account used for capture cannot read a projection. For US select `stg-us` as both cluster and target and use its own CA and credentials. It checks an independent source read, namespace UID, projection identity, signature and freshness.
5. Probe a forbidden profile patch with server dry-run, verify admission rejects it and verify neither object is writable through another identity. Gate application access until the negative tests pass. Unauthorized users must also lack permission to remove the namespace label, policy or binding.

The sample permits telemetry-only source refreshes. Stable edits, deletion and replacement are deliberately denied even for the publisher. They need a separately privileged, audited platform change with the profile frozen and every affected writer drained. Protect the admission policy itself and never infer drain from object age. A signature, resource version or API dry-run alone cannot establish that no request is in flight.

## Local acceptance

With `etcd` 3.6.5, `kube-apiserver` and `kubectl` 1.34.3, OpenSSL 3 and a built CLI on the machine, run the following command from the repository root.

```sh
python3 examples/fleet/lab/exercise.py
```

It starts two independent, disposable loopback API servers and etcd stores with random credentials, separate CAs and no ambient kubeconfig. It exercises RBAC and admission, captures both live staging ConfigMaps, attempts cross-cluster substitutions, refreshes telemetry, checks conditional updates and compiles the two targets. The remaining five targets use synthetic evidence. Run on a trusted isolated worker since the local test etcd endpoints use loopback HTTP. No worker nodes, scheduling, external identity exchange or traffic routing are involved.
