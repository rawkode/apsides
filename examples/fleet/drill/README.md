# Interrupted delivery and rollback drill

Run from the repository root with Python 3.10+, OpenSSL 3, SQLite 3.37+ and the [fleet compiler prerequisites](../README.md). Supply a fresh local output directory. No cluster, cloud account or deploy credential is needed.

```sh
cargo build --locked -p cli --bin aps
python3 examples/fleet/drill/fixture.py --output work/fleet-drill
```

The script signs ephemeral cluster snapshots, resolves the seven enrolled targets and compiles two source-locked candidates. Every journal operation starts a separate `aps fleet waves` or `aps fleet fence` process. It checks the new head commitment, signs an independent test checkpoint and opens the journal again. A negative case only passes when the CLI rejects it for the expected reason and the next process observes the unchanged head.

## What the drill exercises

1. Supersede a pending QA deployment. The previous executor needs independent drain before the new review can proceed. An unused physical generation remains available at allocation sequence 1. The new fence approval uses review revision 2. Both the previous permit and stale delivery start must fail.
2. Reserve both staging targets. Complete EU and interrupt US before its effect. Reject promotion, a second start and inconclusive drain. After independent absence and drain, retry only US with a new nonce and permit. Verify that the EU receipt survived. Require pre-production health and explicit approval before production.
3. Activate a changed candidate on QA. In US staging lose the acknowledgement **after** the registry transition. Read back the generation and artifact, provide independent drain and reconcile. The recovered receipt cannot authorize promotion.
4. Review the retained original inputs again against the current physical generations. Activate both affected targets at registry sequence 3 and compare the restored candidate and IR digests. Retire PR 142 while keeping PR 143 enrolled. Freeze the entire QA profile.
5. Run `aps fleet audit-waves` to re-execute the retained delivery history and compare it with the independently signed head.

Inspect `result.json`, target reviews in `original/` and `upgrade/`, simulated sink read-backs in `effect/`, evidence by digest in `evidence/`, and ordered proposal, response and checkpoint files in `delivery/` and `fence-*/`. The signing keys live in a temporary directory and are discarded on exit. Values such as signatures, timestamps and resulting commitments vary by run. Repeat the drill to create fresh evidence. Checkpoints are short-lived. The database schema and signing contract are defined in [fleet](../../../crates/fleet/src/waves.rs) and [the publication guide](../../../crates/fleet/FENCE.md).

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
