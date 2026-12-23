# Interrupted delivery and rollback drill

Run from the repository root with Python 3.10+, OpenSSL 3, SQLite 3.37+ and the [fleet compiler prerequisites](../README.md). Supply a fresh local output directory. No cluster, cloud account or deploy credential is needed.

```sh
cargo build --locked -p cli --bin aps
python3 examples/fleet/drill/fixture.py --output work/fleet-drill
```

The script signs ephemeral cluster snapshots, resolves the seven enrolled targets and compiles two source-locked candidates. Every journal operation starts a separate `aps fleet waves` or `aps fleet fence` process. It checks the new head commitment, signs an independent test checkpoint and opens the journal again. A negative case only passes when the CLI rejects it for the expected reason and the next process observes the unchanged head.

The first build runs before the short-lived delivery checkpoint is issued.
The drill samples the test topology again and resolves the full plan. An
input change stops approval. After an upgrade build or rollback rebuild,
the offline witness checks its retained pin, replays the delivery history
and compares each fence with the state it retained before the build. It can
issue a new checkpoint only for that same head. It then publishes fresh
test observations and projections. The production time limits still apply.

## What the drill exercises

1. Supersede a pending QA deployment. The previous executor needs independent drain before the new review can proceed. An unused physical generation remains available at allocation sequence 1. The new fence approval uses review revision 2. Both the previous permit and stale delivery start must fail.
2. Reserve both staging targets. Complete EU and interrupt US before its effect. Reject promotion, a second start and inconclusive drain. After independent absence and drain, retry only US with a new nonce and permit. Verify that the EU receipt survived. Require pre-production health and explicit approval before production.
3. Archive each of the seven targets with a signed custody receipt and a separately reviewed selector. Discard the original in-memory compilation. Activate a changed candidate on QA. In US staging lose the acknowledgement **after** the registry transition. Read back the generation and artifact, provide independent drain and reconcile. The recovered receipt cannot authorize promotion.
4. Recover all seven source closures from the object store in fresh processes. Recompile each one and check the complete review digest against the witnessed baseline. Review the recovered inputs against the current physical generations. Activate both affected targets at registry sequence 3 and compare the restored candidate and IR digests. Retire PR 142 while keeping PR 143 enrolled. Freeze the entire QA profile.
5. Run `aps fleet audit-waves` to re-execute the retained delivery history and compare it with the independently signed head.

Inspect `result.json`, target reviews in `original/`, `upgrade/` and `recovered/`, content-addressed objects in `objects/`, simulated sink read-backs in `effect/`, evidence by digest in `evidence/`, and ordered proposal, response and checkpoint files in `delivery/` and `fence-*/`. The signing keys live in a temporary directory and are discarded on exit. Values such as signatures, timestamps and resulting commitments vary by run. Repeat the drill to create fresh evidence. Checkpoints are short-lived. The database schema and signing contract are defined in [fleet](../../../crates/fleet/src/waves.rs) and [the publication guide](../../../crates/fleet/FENCE.md).

## Reuse for admission tests

Import `Fixture` from [fixture.py](fixture.py). An optional `prepare(registry, folder)` callback receives the independent target inventory and output folder before resolution. It may read `snapshots/qa-01.json` to install the example source in an isolated local API, update the pinned endpoint, CA digest and UIDs in memory, and return a mapping such as `{"qa-01": "173"}` with the observed source resourceVersion. The fixture signs the resulting pins and snapshot.

```python
from pathlib import Path
from examples.fleet.drill.fixture import Fixture

with Fixture(Path("target/debug/aps"), Path("work/admission")) as drill:
    active = drill.activate("qa")
    # Exercise the caller's admission checks using active["binding"],
    # active["generation"], active["planDigest"] and active["serviceAccount"].
    frozen = drill.freeze("qa")
    # The same writer must now be denied.
```

`active` also supplies `fencePolicy`, `fenceDatabase`, `platform`, `wavePolicy` and `waveDatabase` as paths, plus `snapshot`, `projection`, `ticket`, `operationDigest`, `permitId` and `registryUid`. Use `reserve("qa")` instead when the caller needs a pending permit. A completed activation has no usable permit.

## Evidence boundary

Compiler and CLI processes, strict signatures, SQLite persistence, witness commitments and delivery replay are exercised directly. Registry effects, probes, credentials, approvals, external drains and checkpoint custody are isolated test stand-ins. The fixture never pulls images or runs deployed controllers. Its release digest commits to the compiled review for the synthetic registry. Do not use these artifacts as deployment authority. The production witness must maintain independently protected state and revalidate each transition.

## Local protected activation test

With `kube-apiserver` and `etcd` on PATH and loopback sockets enabled, run the following from the checkout after building the CLI. The script compiles the Rust test executable offline before issuing any credentials.

```sh
python3 examples/fleet/drill/activation.py
```

The QA exercise reads the exact admitted source version after publication, witnesses the next epoch, holds stale projections and refreshes the projected ConfigMap. A newly approved writer applies the changed host with an existing UID and resource version. The old principal must remain blocked. A read-back of the Service UID is recorded without claiming Pod health.

This exercise starts a private API server and etcd, establishes separate platform and QA namespace identities, and installs the signed local projection against the actual source resourceVersion. A synthetic GitHub-shaped issuer signs an RS256 token. A pinned loopback TLS provider returns a short-lived TokenRequest credential for the bootstrap reads. The test verifies a real API denial of a dry-run projection update. That bootstrap identity requests a separate, Secret-bound token for the approved deployment ServiceAccount. An empty Secret in the disposable control namespace anchors the credential to its UID.

The drill temporarily grants each identity permission to list Secrets in `kube-system`, one at a time. The API verifies the grant through SelfSubjectAccessReview without listing any Secrets. A clean bootstrap credential cannot hide an overprivileged issued credential. The drill checks rejection, revocation and successful authorization with unchanged protected ConfigMap versions. The issued account has no workload writer roles.

The protected activation path validates the independent review, wave reservation and activation permit, then exchanges the scoped identity and checks the live source and projection. The test invokes the release verifier and registry checks on the resulting authority. It covers a mismatched run attempt, wrong ticket, changed source revision, bad permit, payload tampering, a differently signed release with the same IR, a changed trust policy, registry replacement, incorrect allocation, missing predecessor, telemetry drift and profile freeze.

The compiled QA plan is real. The local test signs two releases under a temporary Sigstore trust root. An empty base layer, a non-runnable architecture header and the release crate's test compiler closure exercise image and provenance verification. The previous registry allocation is simulated and hydrated through the platform model. No registry push, workload deployment, production issuer or external token exchange occurs. The test runs only against loopback and discards the temporary keys and cluster on exit.

Both releases are archived and restored under the independent test policy on each CI attempt. The [custody checks](custody_checks.py) corrupt seven different files in a private copy and reject stale, unauthorized, source-only or incomplete proofs. The fixture simulates external image and dependency storage. See [rollback custody](../../../crates/fleet/RETENTION.md) for the operator procedure.

## Interrupted activation

See the [recovery procedure and registry race](RECOVERY.md) for a fresh CI attempt, a reviewed capacity resize, and the distinction between an unfinished transition and an acknowledgement lost after commit.

## Shared preview profile

`cuenv task fleetApiTest` runs [the cohort exercise](../lab/cohort.py) on
one disposable Kubernetes API. PRs 142 and 143 hold separate writer identities
and apply their compiled resources concurrently. A second activation for 143
is interrupted after the predecessor is quiescent. A signed PR 144 enrollment
races with a freeze. The stale command and its retry must both fail.

The lab precompiles a possible change of DNS zone using temporary synthetic
inputs. The API must reject publication while either member is undrained. After
independent abandonment and drain, read back the new zone and witness the
epoch. The resolution from the observed profile must match the staged plan
before review. Only after publication can PR 144 join. It has no approved release and
cannot write. Reapprove and resume 142 while 143 still has an unexpired
projection signed for the old epoch. Check that the 143 Deployment has not
changed before refreshing its projection. Finally require both new hostnames,
the original Deployment UIDs, one new generation apiece, no old writer access
and a successful audit. `preview-cohort.json` records the results.

The lab supplies synthetic drain and registry evidence. It measures API
admission, resource identity, configuration and recovery. It does not create
real pull requests, run preview images, test public DNS or certify readiness.
