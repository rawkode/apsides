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
5. Replay the same plan and then explicitly set the inherited replica count. Compare complete object read-backs including UID, generation and resourceVersion. Stop the US route, require a failed connection and record a negative observation. Recreate the US application and route, refresh the signed observation, verify eligibility and replay the witnessed journal. Never start production.

## Evidence boundary

The Service UID and stored Deployment generation come from Kubernetes. The HTTP responses come from real Docker containers launched by the harness. The lab uses a local TLS forwarding process for each route. It does not run a scheduler, kubelet, Kubernetes Service dataplane, public DNS, cert-manager or the named ingress implementations. The diagnostic image reports configuration supplied to it. The fixture separately pins the actual container image by digest. QA, approval keys, the release registry and writer drain are test doubles. See the [admission lab](../platform/ADMISSION.md) and [activation drill](../drill/README.md) for the separate writer and deployment checks. Require full cluster and hosted identity evidence before using this as a release qualification.
