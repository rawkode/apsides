# C7 and C8 · Restore after an audit gap

Run from the checkout on Linux with Python 3.10+, OpenSSL 3 and the [fleet drill prerequisites](../drill/README.md). Use `--aps PATH` to select another local CLI. Everything runs in a temporary directory.

```sh
cargo build --locked -p cli --bin aps
python3 -B -m unittest discover -s examples/fleet/restore -v
python3 -B examples/fleet/restore/run.py
```

**C8 creates the incident.** The drill forks a delivery journal using SQLite's backup API. The CLI can replay the alternate successor. The witness refuses it because no matching command was retained. From the interrupted QA start onward the fixture saves each intended delivery command before submission, verifies `propose-checkpoint` against its parent, digest, time and sequence, and records a unique head before signing.

The worker needs an independent single-use effect intent and a reachable audit archive. The drill tests both refusals, saves a consistent pre-dispatch backup and fills a one-message audit queue. The conditional registry accepts the write and the queue drops its event. The harness kills only the disposable worker before acknowledgement. An outstanding claim with no receipt exposes the gap independently of the drop count. Under the [C6 writer lock](../outage/README.md), recovery compares generation, artifact digest, allocation counter and registry revision. Ambiguity blocks recovery. An exact successor permits signed drain and reconciliation. The archive retains the signed receipt and a gap record. Promotion still requires new evidence.

**C7 restores the old world.** With writers stopped, restore the delivery and profile journals, profile clock, audit archive, registry, signed facts and both old signed checkpoints. The local CLI still validates these internally consistent, unexpired checkpoints. An independent database outside the restore set holds the later authorization, fence, facts, registry, clock floors, audit head and consumed intent. Its mismatch blocks dispatch. Install only the protected pins and confirm that both CLI journals refuse authentic mutations. Restore the matching current backups, compare with the independent evidence, reject the stale cache and rebuild from verified state and a fresh resolution. A new review reopens QA. The old effect remains consumed.

Before advancing the recovery witness, replay the retained profile commands and resulting states against the current CLI-authenticated fence head. Compare both complete signed envelopes with their accepted events. The drill alters each signature independently after refresh. Both changes must be refused before a checkpoint can advance.

The JSON summary reports `C7.mismatches` including authorization, fence, facts, registry and audit. Clocks appear when a floor advanced across seconds. `C8.dropped` must be 1, `C8.receipt` must be `reconciled` and the final CLI audit must be anchored and replayed. Failed checks exit nonzero.

**Scope.** Real CLI processes, signatures, SQLite backup and replay, file locking and process interruption run locally. The registry API, capacity collection, audit queue, cached index and remote drain are simulated. The deploy check stops at an empty identity policy before token exchange. One harness owns the temporary keys and stores. The independent gate is test code. Production needs externally protected monotonic storage, separate signers, consistent backups across stores and an enforced writer barrier during restore. Rolling back the witness with the backups defeats this check. No cloud, Kubernetes, etcd, provider credential or production audit backend is exercised.
