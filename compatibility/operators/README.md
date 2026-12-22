# Operator and application coexistence

Delivery engineering owns this Linux x86-64 experiment. It uses the [compatibility lab](../README.md) archive checks, private Helm 3.17.3 and kubectl 1.34.3, full-stream import gate and real `aps compile`. The release owner is Helm. A separately compiled Apsides ConfigMap shares its namespace. The harness applies that exact desired object with server-side apply under a separate field manager. This exercises the compiler and API ownership boundary. It does not run a signed Apsides controller.

## Isolated checks

Use a trusted workstation with Python 3.12, PyYAML 6.0.3 with libyaml, OpenSSL 3 and the repository toolchain. Prepare dependencies as in the [parent lab](../README.md). From the repository root, run the following against a fresh output path per invocation.

```sh
cuenv task build
cuenv task install
python3 -B compatibility/fetch.py --cache work/compatibility/cache
python3 -B -m unittest discover -s compatibility/operators -v
python3 -B compatibility/operators/run.py --cache work/compatibility/cache \
  --render-only --output work/compatibility/operators-render
```

The fetch step downloads public archives. The remaining commands can run offline with the build cache populated. To use a different test cache, set `APSIDES_OPERATOR_CACHE` for the unittest command. Negative controls include replacing a pinned image, adding an unreviewed workload, colliding with the peer, stale scrape and dashboard data, an unrelated Secret owner, a wrong TLS key, an existing cluster name and a remote API endpoint.

The default run also needs [kube-apiserver 1.34.3](https://dl.k8s.io/release/v1.34.3/bin/linux/amd64/kube-apiserver) and [etcd 3.6.5](https://github.com/etcd-io/etcd/releases/download/v3.6.5/etcd-v3.6.5-linux-amd64.tar.gz) on PATH. [admission.py](admission.py) verifies both executable digests before starting the [loopback fixture](../../examples/fleet/lab/control_plane.py). Each invocation generates its own temporary CA and credentials. No kubeconfig is read. Allow local listening sockets.

```sh
for profile in stg-eu stg-us
do
  python3 -B compatibility/operators/run.py --cache work/compatibility/cache \
    --aps target/debug/aps --profile "$profile" \
    --output "work/compatibility/operators-$profile" || exit 1
done
```

Each run renders upstream defaults twice and repeats the two adapted revisions. The [overlays](fixtures.py) pin every exercised image, including startup jobs, init containers and the cert-manager ACME helper argument. Grafana's upstream generated password breaks repeatability. The adapted chart references a separate Secret and provisions a local dashboard. The imported peer is compiled in a private directory. The lab rejects native import of entire Helm releases containing unsupported resources. It never publishes a partial release.

The API server validates every adapted document in both revisions by strict server dry-run. It installs the actual CRDs and persists the sample resources, primary Deployments and compiled peers. No nodes, scheduler, partner controllers or partner webhooks run here. The experiment checks observed Deployment specs against server dry-runs through a candidate change and reversal, invalid schema rejection, two opposing field conflicts and unchanged objects after rejection.

## Optional live exercise

Run only on a dedicated, disposable Docker acceptance host. Require the [CI-pinned kind v0.31.0](../../.github/workflows/check.yml), the same verified API tools, a local Docker socket, the exact kind node already available to Docker and registry access from the kind node for the pinned images. Use a clean runner without production credentials or cluster access. No host ports are published for the applications. The runner uses temporary loopback port forwards. This mode creates and deletes one fresh single-node kind cluster per invocation, including on a failed exercise. It accepts no cluster or kubeconfig argument.

```sh
for profile in stg-eu stg-us
do
  python3 -B compatibility/operators/run.py --cache work/compatibility/cache \
    --profile "$profile" --kind create-disposable \
    --output "work/compatibility/operators-live-$profile" || exit 1
done
```

| Archive | Adaptation and live acceptance condition |
|---|---|
| cert-manager v1.18.2 | Install all six CRDs, controller, CA injector, webhook and startup check. A self-signed Issuer must produce a Ready Certificate and owned Secret. Check the DNS name, key match and expiry with OpenSSL. The disposable overlay disables CRD retention. |
| External Secrets 0.19.2 | Use the public GHCR image, SecretStore fake provider and a revision-specific public value. Require a Ready ExternalSecret and exact data in the Secret owned by its UID. No external secret backend is contacted. |
| Prometheus 27.30.0 | The standalone chart runs an ephemeral server and config reloader. Disable exporters, pushgateway, alertmanager and persistence. Require the query API to report a successful self-scrape for the current revision. |
| Grafana 9.2.10 | The standalone chart disables its Helm test Pod and mounts a provisioned dashboard. Use an ephemeral administrator password in memory over loopback. Verify the dashboard UID, provisioning flag and revision through the authenticated API. |

The live sequence installs, upgrades **values on the same chart version**, rejects conflicting dry-runs, replaces the main Pod, injects scale drift, explicitly repairs it with Helm and rolls back to Helm revision 1. Sample custom resources change with the approved revision. After restart the operator cases must recreate a deleted generated Secret. At each phase compare the Helm manifest and hooks to the render, check inventory, Deployment identity, admission defaults, observed generation, peer stability and application output. Check for repeated edits over a final 15-second window. Uninstall must remove the inventoried objects while leaving the peer intact. The lab then removes its namespace and checks cluster cleanup.

## Reading evidence

`report.json` separates upstream and adapted rows. Each adapted row includes the candidate, archive pin, values and sample digests, image references, native peer IR digest and a distinct `api` result. The live phase fields remain `untested` unless explicitly exercised. An expected import or determinism rejection is labeled `rejected by design`. A passing top-level status means the requested checks passed. Missing evidence, a failed prerequisite, missing image, failed cleanup or an untested live phase cannot qualify the integration. Inspect `kindCleanup` on failure and discard the isolated runner if cleanup did not complete.

Local API evidence covers four paired releases, 108 objects per revision, four custom resource kinds, four malformed samples and eight ownership conflicts per profile. Live kind workloads, cross-version upgrades, durable storage, a production PKI or secret backend and multi-cluster promotion remain untested.
