# Partner compatibility lab

Use Linux x86-64, Python 3.12 with PyYAML 6.0.3 and libyaml, Git, and the repository's pinned Rust and Bun versions. Delivery engineering owns these fixtures. Run from the repository root. The networked step downloads public archives into an ignored cache. Each test extracts a private copy only after checking its digest against [pins.py](pins.py).

```sh
cuenv task build
cuenv task install
python3 compatibility/fetch.py --cache work/compatibility/cache
python3 -m unittest discover -s compatibility -v
python3 compatibility/qualify.py --cache work/compatibility/cache \
  --output work/compatibility/evidence --aps target/debug/aps
```

Run the last command without deployment credentials in a network-denied job with the build dependencies populated. No Helm plugin, dependency update, release install or remote Kustomize base is needed. The runner sets a private home for renderers and Cargo offline mode for compilation. Enforce network isolation at the runner. The offline report in `work/compatibility/evidence/report.json` records observations, including expected failures. A zero exit means all expected boundaries held. Each chart and controller needs separate live evidence.

## GitOps pipelines

[`cuenv task gitopsTest`](../docs/guides/gitops.md) exercises the general
`aps import` and `aps render` commands. It tests Kustomize, generated CRD types
and strict API readback against the pinned Academy and Waddle inventories.
The next experiment imposes its own narrower admission policy on chart inputs.

## Native import

The experiment takes an entire reviewed public YAML stream and an independently approved raw digest. Example using a checkout of Argo CD examples at `8088f4c0d970abb09e250248cc97e35623447cb5` and a fresh output directory.

```sh
python3 compatibility/native.py --input "$ARGO/lightweight/app-a/configmap.yaml" \
  --sha256 e008ab4b70ea0458ea665835af3fb1215dba224a0c1abc7d0a83bb1bd4f81e5b --namespace compat-import --output work/compatibility/native
```

Use this only for non-sensitive configuration. The input must already be the intended render. Supplying one render to this import command cannot establish determinism. The fixture runner independently compares two canonical renders, preserving document and array order, and verifies input pins before use.

This standalone review policy accepts ConfigMaps, Deployments and Services
in one destination namespace. It requires a digest on each Deployment
container. It rejects hooks, managed Secrets, ambiguous names, extra fields
and cross-namespace entries before compilation. For other resource kinds,
see the [general import guide](../docs/guides/gitops.md).

Both this command and the wider chart corpus run `aps import`, `aps compile`
and `aps render`. They compare the complete desired objects and the static
Kubernetes List with an independent expectation. A failed tool invocation
fails the experiment. A passing import conveys no deployment authority.

## Observed offline boundaries

The 28 cases use Linux x86-64, Helm 3.17.3, kubectl 1.34.3 and
Kustomize 5.7.1. The expected results are 23 stable renders or reads,
four unstable renders and one upstream error. The lab requires 16 complete
round trips and six policy rejections. Six cases have no import attempt.
The Kubernetes versions supplied to Helm select chart capabilities.
A Kubernetes 1.33 cluster is unnecessary for these tests.

| Source | Required result |
|---|---|
| Argo examples | The unmodified parent chart fails at `.destination.namespace`. Selecting Guestbook with a destination yields a pinned Application with an Argo CD deletion finalizer. The lab leaves it with Argo CD. It also rejects hooks and the default mutable Guestbook image. Both lightweight apps and three pinned Guestbook profiles round-trip. |
| Flux | Staging and production Kustomize builds round-trip for both the application and multi-tenancy repositories. The lab uses actual Flux 2.8.5 CRDs. Retain the source's version ranges when comparing manifests and separately check release policy. |
| Podinfo | Helm test Pods have random names, so the complete chart fails repeatability. A separate `--skip-tests` render uses pinned images, reviewed hosts and counts. Each of three profiles round-trips all six objects, including Redis and HTTPRoute with the Envoy Gateway 1.8.1 CRD. Only the three implicit Redis namespaces and one optional null resource limit may change. |
| Other charts | All 23 default Prometheus objects round-trip with five reviewed optional null omissions. Its mutable image tags still require review. cert-manager and ingress-nginx use Helm hooks. External Secrets contains a Secret. Grafana defaults differ between runs. |
| Local controls | Two round trips cover capability-dependent output. A third preserves the intentional omission of `replicas`. A random control fails repeatability. |

The fast suite covers A1 stale health and revisions, A2 source identity, A3 competing local Git commits, B2 strict substitutions, B3 missing keys and precedence, B4 digest mismatch, B5 field omission, B6 scoped normalization, C5 error suppression, and negative ownership and parsing cases. The B3 model is limited to public map values and literal top-level target paths. The approved override also runs through Helm. These are failure-contract tests. They do not reproduce every upstream bug, cover distributed merge queues or qualify a live HPA handoff.

## Complete Guestbook import

The [upstream chart](https://github.com/argoproj/argocd-example-apps/tree/8088f4c0d970abb09e250248cc97e35623447cb5/helm-guestbook)
uses a named Service target and the same named port for both probes.
[The values](lab.py) change the image tag to include a reviewed digest and
supply 2 replicas for EU staging, 3 for US staging and 6 for production.
[Offline qualification](qualify.py) renders each profile twice and compares
both complete objects with the TSX compiler output. The only normalization
is the `helm-guestbook` destination namespace. The three plans have distinct
digests. The upstream templates remain unchanged.

With the offline prerequisites and the [local API tools](../examples/fleet/previews/README.md),
run this check separately or as part of `cuenv task fleetApiTest`.

```sh
python3 -B compatibility/guestbook_api.py --cache work/compatibility/cache --aps target/debug/aps
```

The disposable Kubernetes v1.34.3 API accepted all six objects with
`dryRun=All` and `fieldValidation=Strict`. Each follow-up GET returned
`NotFound`. The check verifies the reviewed fields and server probe defaults.
It creates a temporary namespace in that API and starts no Guestbook Pods.
It leaves workload security, readiness, rollback, Argo ownership and the
additional [fleet enrollment](../examples/fleet/platform/ADMISSION.md)
requirements unqualified. Keep one writer per object.

## Disposable controller tests

Run only on an isolated Docker / kind acceptance host with the [acceptance prerequisites](../docs/reference/ACCEPTANCE.md), prepared builder and node images and registry access. The runner uses kind v0.31.0 in CI with the repository's pinned Kubernetes v1.34.3 node. The source workflow's kind v0.32.0 and v1.36.1 node remain untested.

```sh
python3 compatibility/fetch.py --cache work/compatibility/cache --live
cuenv task acceptancePrepare
APSIDES_ACCEPTANCE_INPUTS="$PWD/work/acceptance/inputs.json" \
  cargo test --locked -p acceptance --test kind -- --ignored --test-threads=1 --nocapture partners::
```

Each test creates a distinct acceptance cluster and exports its private kubeconfig to the test driver. Never supply a real cluster. The fixture runs with test administrator access for installing upstream controllers and injecting faults. The acceptance suite deploys its signed production-mode handler-output example with the test trust root. Only a fixed profile and replica count can cross from its observed output to a private in-cluster Git commit. This models an approval using fixture policy. No external PR, repository write or production signer is involved.

- Argo CD 3.3.8 uses the isolated parent entry and pulls the approved Git commit. Verify self-heal, prune and Guestbook HTTP. Guestbook lacks a per-replica configuration API.
- Flux 2.8.5 pulls a GitRepository at the exact commit, reconciles a Kustomization and a HelmRelease with drift detection enabled. The chart comes from the same pinned Git tree. Envoy Gateway 1.8.1 installs the Gateway API. Check HTTPRoute acceptance, Redis write/read, routed Podinfo version and each Pod's message. The upstream source-watcher, external Helm repository and ACME setup are outside this adaptation.
- Both exercise an invalid handler proposal, a valid staging upgrade, a replica field conflict in server dry-run, controller restart, deliberate drift and rollback by a new commit. Compare a separately named admission probe, the planned fields and the observed Deployment. Inspect spec digests separately for defaults and mutations.

The kind fixture gives Flux five minutes to reconcile each revision. The
pinned Helm controller defaults to a five-minute action timeout and a
five-minute delay before retrying a failed install or upgrade. The fixture
sets a two-minute action timeout and a 15-second retry interval so a second
attempt fits inside the check. It still waits for readiness and verifies the
Git commit, applied overlay, chart, release history and values digest.
On timeout, `partner.json` identifies missing or unready resources or the
first mismatched revision or value. It includes a summary of Podinfo and
Redis container states. Raw controller messages stay out of the report.

### Configuration delivery and recovery

Both partner scenarios above run the same [configuration experiment](config_delivery.py)
on their disposable cluster. The reader runs as UID 65532 using the digest-pinned
Bash base. The application reports its Pod UID, sample number and SHA-256 digests
of the environment variable, ordinary ConfigMap volume and `subPath` file, in
that order. The test brackets each sample with live status reads. It checks the
admitted command, environment references, volumes and mount paths. A restart,
unexpected replacement, conflicting sample or changed source fails the check.

| Case | Expected application observations |
| --- | --- |
| B7 | Start with `AAA`. Edit the source in place and wait for `ABA` in the same container. Only the volume changes. Start a new Pod and require `BBB`. |
| B8 | Keep the stable Pod on an immutable ConfigMap. Require the candidate to exit with code 7. After observing the failure, record a stable sample and wait for a newer one from the same process. Delete the stable Pod with UID and resource version preconditions, then recreate it. All four stable readings must be `AAA` from the same retained ConfigMap. |

An isolated single-node Kubernetes v1.34.3 run with a scheduler, kubelet and
containerd reproduced both sequences. This checks the consumption modes and
the availability of a deliberately retained object. It leaves controller
pruning policy, the rollback retention window and the signed kind runs to be
verified separately. [Negative tests](test_config_delivery.py) cover stale
and inconsistent evidence without requiring a cluster. The
[acceptance driver](partners.rs) also checks the recorded identities, sample
progression and outcomes.

Check `work/acceptance/results/{argo,flux}-{eu,us}/partner.json` and the enclosing `report.json` for cleanup, approved revisions and observed results. A failed prerequisite, stale condition or probe mismatch blocks qualification. Treat absent or incomplete results as untested. All four tests compiled and were listed locally. No live cluster results are claimed. Production overlays are offline inputs only. Multi-cluster promotion, TLS, operational budgets and additional live operators remain separate qualifications.
