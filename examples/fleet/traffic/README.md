# Staging traffic and recovery

The drill uses two independent Kubernetes API servers and etcd stores, two staging hostnames under a private test CA, and the pinned Podinfo application from the Flux fixture. It needs Linux x86-64, the [API tools](../previews/README.md), OpenSSL 3, Python 3.12, and a local Docker daemon on `/var/run/docker.sock`. It never reads a kubeconfig or connects to the example DNS names. Docker publishes random ports on IPv4 loopback. Run on a trusted, isolated worker with no production credentials.

```sh
docker pull docker.io/nginxinc/nginx-unprivileged@sha256:9b87ad3dd9f431c733f19dfb278c7eb3dba9dca381942c79818bb42f1a566a83
docker pull ghcr.io/stefanprodan/podinfo@sha256:fa2f27c1a8561097e5144bfc0853eba6054d743b68b03de4cad4675616ddefb0
cuenv task fleetTrafficTest
```

The task also runs [the canary and blue-green traffic tests](../../reactive/kubernetes/README.md#blue-green-and-canary-probes-with-real-application-responses). It requires the [verified compatibility cache](../../../compatibility/README.md) and PyYAML. Its `routing.json` records the exact weights, response counts, induced failures and rollback decisions. The Docker clients use a fixed local socket, no pulls, read-only container filesystems, dropped capabilities and isolated test labels. Nginx needs a small temporary writable mount at `/tmp`.

Inspect `traffic.json` in the new `work/fleet-evidence/traffic-*` directory. Only a successful run writes `passed`. The application containers are removed on exit. An abrupt runner termination can leave a container behind. On a disposable runner, discard the worker. Else inspect containers carrying the `dev.apsides.traffic` label and verify the individual run and full ID before cleanup.

## What this tests

1. Read the two cluster-owned ConfigMaps, freeze the target set and compile the same application source with the pinned diagnostic image. Ordinary [catalog](../catalog.json) runs use nginx. The Podinfo-only branch of [program.tsx](../program.tsx) makes the URL, target and image visible to the probe. Use this diagnostic service only inside the isolated lab.
2. Compare a previously compiled US hostname with the new review. Only the US input can differ. Pin the previous US IR separately before reservations. For the reviewed rollout, require the canonical IR digest in the witnessed ticket before applying the parsed objects and before signing health. Reject a post-review selector change or binding edit, including after apply. Apply the baseline with a namespace-scoped test identity. Use conditional server-side apply and compare the server dry run to persisted objects.
3. Verify the signed local projection and launch one read-only, non-root container per admitted replica. Each route checks TLS peer names and HTTP Host independently. Require Podinfo's actual version, message and unique replica hostname from every backend. A request for the other host must fail.
4. Journal EU success while US still serves the previous host. Require the signed delivery gate to deny pre-production. Apply the reviewed US change and require Deployment generation 2, an unchanged Service and unchanged EU receipt. Only then can both observations make pre-production eligible.
5. Replay the same plan and then explicitly set the inherited replica count. Compare complete object read-backs including UID, generation and resourceVersion. Keep two US replicas running. Replace the third with the previous configuration behind the current hostname. All three return HTTP 200. Require a signed negative observation to supersede unexpired health and reject an actual pre-production start. Restore the third replica and require a fresh observation before eligibility returns.
6. Stop the US route. Use the same observer to record a failed connection and withdraw health. Recreate the US application and route, refresh the signed observation, verify eligibility and replay the witnessed journal. Never start production.
7. Install mTLS validating admission on the EU API, freeze the profile and drain the original generation. Publish a new EU DNS zone, read back the exact ConfigMap version and recompile. No cluster transport or application change is permitted on the US target. Require `shop.next.eu.staging.example.com` to serve both EU replicas and reject the old hostname. Compare the complete US resources before and after. The US Service, Deployment and binding ConfigMap must be byte-for-byte unchanged, including resource versions.

## Inspecting the configuration each replica loaded

Follow `mixedReplicas.before`, `stale` and `after` in the report. The observer hashes the UTF-8 bytes of the message returned by each application, keyed by the replica's short container ID. It compares them with `PODINFO_UI_MESSAGE` in the reviewed Deployment, which contains the target, image and public URL. A changed byte matters even if the JSON parses to the same object. The check requires a response from every member, one mismatched digest for the previous US hostname, two continuously retained identities and the same Kubernetes objects and review throughout. A fresh response from one replica cannot establish readiness of the others.

This is application-level evidence about one environment variable. A mounted file, a subPath mount or a different application requires its own observation of what the process actually loaded. No rejected response body is included in the report.

## Keeping a healthy peer

An unchanged target is eligible for read-back only when the new signed review supplies its original activation receipt digest in `retainedReceipts`. The whole per-target enrollment, source vector, route, profile, IR, permission surface, trust policies, physical generation and immutable release must match. A peer's platform edit can change the global plan digest without changing this identity.

A retained generation appears under `revalidatable` when its predecessors permit rechecking. It cannot obtain a new executor ticket. Use the new subject from the read-only `preview` command and a fresh observer-signed `revalidate` command with purpose `apsides.dev/generation-revalidation/v1`. Compare the Service UID, registry version, generation and artifact to the original receipt. Keep the original activation ticket for audit. Health is a separate observation bound to the new review. Production requires fresh approval of the new subject and predecessor evidence even for an unchanged release.

The drill issues two consecutive reviews before revalidation. Both must preserve the original QA and US receipts. The new read-back must cover the current predecessor health and must be sampled at or after it. After the new EU listener passes its probes, the drill shuts down the old one and verifies connection refusal before reporting healthy status.

Compare `staging` with `retarget.newEvidence` in `traffic.json`. Each site advances from review 1 to 3 with a new review digest, observation sequence and timestamp. The evidence digest covers the application response, TLS certificate and validity, Kubernetes identities, replica counts, immutable input digests and timing. The CI check recomputes each digest, checks the fields independently and requires the EU and US observations to be valid at the same instant within each review. Expiry is exclusive. This exported checksum detects report inconsistencies. The signed journal is the authenticated record. Pre-production stays held until the reconfigured EU site also supplies healthy observations. No production ticket is issued.

## Evidence boundary

The Service UID and stored Deployment generation come from Kubernetes. The HTTP responses come from real Docker containers launched by the harness. The lab uses a local TLS forwarding process for each route. It does not run a scheduler, kubelet, Kubernetes Service dataplane, public DNS, cert-manager or the named ingress implementations. The diagnostic image reports configuration supplied to it. The fixture separately pins the actual container image by digest. QA, approval keys, the release registry and writer drain are test doubles. See the [admission lab](../platform/ADMISSION.md) and [activation drill](../drill/README.md) for the separate writer and deployment checks. Require full cluster and hosted identity evidence before using this as a release qualification.
