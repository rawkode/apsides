# Enforcing a shared profile at admission

Use `aps fleet admission --config /etc/apsides/admission.json` on a protected host reachable by the API server. This validates workload writes and stable source changes. The trusted publisher still owns short-lived observations and projections. Keep the journal on the same durable local host as the reservation process. The webhook has read-only access to the fence database, write access to its separate monotonic clock and no signing keys.

## Install in this order

1. Create the platform namespace and pre-enroll source and projection objects as described in [the access guide](README.md). Apply [profiles.yaml](profiles.yaml). Protect the namespace labels, service accounts, RBAC, webhook registrations and admission policies from all application principals. Give the reader the named GETs of `profile-verifier` from [access.py](access.py). Do not grant cutover rights yet.
2. Configure a dedicated client certificate authority that signs only the API server's webhook client. Provide that credential through the Kubernetes [admission configuration](https://kubernetes.io/docs/reference/access-authn-authz/extensible-admission-controllers/#authenticate-apiservers). Use a separate TLS certificate chain and PKCS#8 key for the endpoint. Managed offerings that cannot present the dedicated mTLS identity cannot qualify this installation.
3. Configure the server with absolute paths in a protected directory. Keep the private key and short-lived API bearer file readable only by the service. Refresh the bearer atomically as a regular file. Restart to rotate transport keys. The service reads the current writer file and API token on each call.

```json
{
  "listen": "0.0.0.0:9443",
  "certificate": "/etc/apsides/tls/server.crt",
  "privateKey": "/etc/apsides/tls/server.key",
  "clientCa": "/etc/apsides/tls/api-client-ca.crt",
  "clusterCa": "/etc/apsides/tls/cluster-ca.crt",
  "tokenFile": "/run/apsides/verifier",
  "fencePolicy": "/var/lib/apsides/qa/policy.json",
  "fenceDatabase": "/var/lib/apsides/qa/state.db",
  "writers": {"shop-qa": "/etc/apsides/writers/shop-qa.json"}
}
```

4. For each enrolled workload namespace, independently publish a writer file containing `subject` from the signed ticket, `serviceAccountUid` from the allocated runtime account in `apsides-system`, and absolute paths `ir` and `resolution` to its approved `artifact/ir.json` and fleet resolution. Derive the expected account name with `deploy::allocation_names`. Verify the account UID out of band. Never let the application or CI choose these files. Stage a new writer only while admission is blocked by a pending permit. Use one isolated application per protected namespace.
5. Generate and review the registration. Install it with a platform identity. Start the server before allowing any generation to write.

```sh
python3 examples/fleet/platform/webhook.py \
  --url https://admission.example.com:9443/validate --ca server-ca.pem \
  shop-qa > work/qa-webhook.json
```

The registration selects the immutable namespace name. It covers Deployment and scale mutations, Services and ConfigMaps. It excludes the reserved projection (protected by CEL). Only the `kube-system:root-ca-cert-publisher` service account can bypass the writer check for `kube-root-ca.crt`. An active generation permits `kube-system:deployment-controller` to advance the revision annotation on an otherwise unchanged, approved Deployment. Require per-controller service accounts and protect those identities and impersonation rights. Kubernetes status maintenance is outside the controller's grant. Collection and object deletion, unexpected names and scale updates are denied. Do not co-locate unrelated workloads, dynamic handler outputs, external HPA writers or general-purpose operators in this admission profile. The entire submitted object must match the approved object after normalizing server metadata, status and explicit Kubernetes 1.34 defaults. This includes template annotations, probes, pause and immutability flags. Service creation requires an attributed, single-stack API allocation. Client-owned address fields are held and the assigned address must stay unchanged. Keep Pod Security, ownership and mutation policies in force. Managed fields are a check on defaulting, never a substitute for authorization. Validate your exact API version and mutating plugins in isolation before enabling this profile.

6. Verify a non-writer denial, a pending-generation denial and matching writer server dry-run. A missing webhook must fail closed. Test the publication rule with the dedicated cutover identity on an unrelated, disposable ConfigMap using dry-run and require the named denial. Only then opt in to stable changes by setting `cutoverAccountUid` to the independent UID of `apsides-system:profile-cutover`, restarting the endpoint, labeling the source namespace `apsides.dev/epoch-enforced=true` and granting that account only get and update of the named source. Never grant patch, deletion, impersonation or edits to the webhook. Leave the label unset and the account unprivileged otherwise.
7. Follow [freeze, drain, publication and reapproval](../../../crates/fleet/FENCE.md). A conditional source update must include the new profile revision in both stable and observation data. The canonical UID, old resourceVersion, new digest and all drain certificates are checked against the witnessed journal. A successful PUT still requires signed read-back and publication in the journal. The old generation remains blocked.

An admission response is one authorization decision. It does not cancel requests already dispatched. Independent writer isolation and drain before cutover remain mandatory. Keep writers fenced on verifier outage, uncertain publication, lost checkpoint or a stale projection. Restore from independently held commitments. Do not delete or disable admission to recover. During decommissioning revoke cutover RBAC and clear the opt-in before removing protection. Retire and drain a workload before platform cleanup. This server deliberately has no general delete or bypass mode.

## Exercise

The [pinned nginx example](../program.tsx) uses the static root page for both
HTTP probes. Admission checks the named port, reviewed path and revision history
limit. It recognizes Kubernetes v1.34 HTTP defaults only within an approved probe.
The lab checks the default 10-second readiness period and the explicit 30-second
liveness period. Attempts to add or remove a probe, change its action, host,
headers, scheme, port or timing, or reset history are held on create and update.
This checks admission and stored objects. Kubelet behavior requires a running workload.

With the [lab tools](../previews/README.md) and a current debug CLI, run `python3 examples/fleet/lab/admission.py`. It starts a fresh v1.34.3 API server and etcd, generates an exclusive client CA, obtains real bound-to-account Kubernetes tokens and serves the compiled CLI endpoint. The run checks pending and wrong identities, signed projection corruption, admitted creates and updates, negative create and update dry runs for extra fields, preservation of stored state, trusted controller updates, frozen writer denial on the root CA name, rejected mutation and deletion, publication before and after cohort drain, mismatched telemetry, changed digest, the frozen writer and loss of the endpoint. The external writer drain, checkpoint custody and release inventory are test fixtures. No workload scheduling or application traffic is involved.
