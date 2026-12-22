# Rollback custody

The [protected job](../../examples/fleet/ci/README.md) needs evidence that both sides of an upgrade can be recovered. Before releasing a ticket to CI, a separate custodian restores the approved release and its actual predecessor. The cluster registry identifies the predecessor. The application checkout cannot choose it.

## Assign responsibilities

| Owner | Evidence |
|---|---|
| Platform | Current enrollment, signed snapshots of every enrolled cluster, trusted compiler and signing roots, retention policy |
| Custodian | A protected object directory, independent replicas, verified external backups, signed archive receipts and fresh restore reports |
| Reviewer | Reviewed rollback selector, source revisions, artifact and permission surface, approved catalog and any rebuild after rotation |
| Recovery operator | Independent cluster read-back, release and registry matching, old writer drain, a new reviewed deployment at the next physical generation |

Give the custodian its own Ed25519 key. Put the public key in the wave policy as `retentionKey`. Keep the private key separate from application code, CI, cluster publishers and all other wave signers. Provision new journals with this policy before enrollment. Never edit an existing journal to change pinned policy.

## Archive a release

Use a private directory with a trusted parent on a durable local filesystem. Limit writers to the custodian. Protect the source tree as an immutable checkout. Keep credentials out of source files and release payloads. Object names are SHA-256 hex digests and the local directory stores plaintext. Use encrypted storage with a separate recovery copy, retention locks, capacity monitoring and restore exercises for the entire window.

```sh
aps fleet archive --target stg-us --platform platform.json --snapshots snapshots \
  --catalog catalog.json --source source/program.tsx --store /protected/objects \
  --release signed-release --trust-policy trust.json > archive.json
```

The CLI verifies the current snapshots, canonical source lock and each declared module. It checks the release signature, compiler policy, exact executed entry, augmented lock, artifact hashes, source revision and selected target. It writes verified objects before publishing the manifest digest and rechecks existing objects on reuse. The stored release includes the controller binary, OCI tar, SBOM, build inputs, IR, manifest, provenance bundle and remaining manifest files. Omitting **both** release flags stores just the source closure, catalog and selected target. That archive supports recompilation only.

The local store does not pull workload images, back up databases, copy other Git repositories or collect external configuration. The custodian must retain each image by digest, each other repository and lock, chart or values file, configuration version and required data backup through the entire window. Preserve independent recovery access to secrets through the secret manager. Check that the rollback remains compatible with any data migration. Withhold the receipt if any dependency is missing or rollback would lose data.

Use [the strict wire types](src/retention.rs) and [canonical signing](src/signature.rs). Sign the returned reference as `archive` inside the following payload. Times are Unix seconds. Digests use `sha256:` plus 64 lowercase hexadecimal characters.

| Signed purpose | Payload |
|---|---|
| `apsides.dev/rollback-archive/v1` | `fleetId`, `archive`, `archivedAt`, `retainedUntil`, `imageReceiptDigest`, `dependencyReceiptDigest` |
| `apsides.dev/rollback-availability/v1` | `ticketDigest`, `observedAt`, `expiresAt`, `readbackDigest`, signed `current`, signed `previous` for upgrades and, when required, signed `rebuild` |
| `apsides.dev/rollback-rebuild/v1` | `ticketDigest`, `previousDigest` of the complete previous signed pin and signed `replacement` pin |

Keep signed pins and the separately approved manifest digest outside the store. The CLI verifies the signatures and commitments. External proof of storage, ongoing availability and verification of the supporting receipts belong to the custodian. Preserve the referenced read-back records for independent audit. Never sign placeholder hashes in production. The [local fixture](../../examples/fleet/drill/custody.py) simulates the external receipts.

## Recover and prove availability

Read the exact ticket and approved historical selector from protected storage. Use an empty, private parent and a fresh output path.

```sh
aps fleet restore --target stg-us --policy delivery-policy.json --pin retained.json \
  --manifest-digest "$APPROVED_MANIFEST" --platform platform.json --snapshots snapshots \
  --store /protected/objects --trust-policy trust.json --output /private/restore-1
```

Restore verifies each object and the complete recovered release under the independently supplied trust policy. Supply `--trust-policy` only for signed releases. The output contains `source/`, `catalog.json`, a fresh `resolution.json` and, for release recovery, `release/`. Check `releaseRestored`, `forRebuild`, `resolutionDigest` and the returned archive reference. A successful restore grants no deployment permission.

* When other targets have joined or left, add `--catalog reviewed-rollback.json --catalog-digest "$APPROVED_CATALOG"`. The catalog must preserve the source vector and image. Exact recovery requires unchanged target settings, enrollment, preview lifetime and promotion prerequisites. A stale or inaccessible enrolled peer blocks fresh resolution. Recover the peer or obtain an authorized inventory change.
* After transport trust or a profile changes, add those catalog flags and `--for-rebuild` and omit `--trust-policy`. This explicitly recovers source only. It preserves destination, namespace UID, prerequisites, candidate and preview identity. Recompile, compare permissions, sign a new release, archive it and restore it under current trust. Keep the original predecessor pin. Bind the replacement to this exact ticket and previous pin using the production approver in production and the review signer elsewhere. A replaced namespace needs a separate onboarding decision.
* For each new ticket, restore both sides and read back external dependencies again. Require custody through at least the review's `retainUntil`. Sign a fresh availability report after ticket issuance for at most 300 seconds and no later than the review deadline. Include the physical predecessor exactly when `expectedGeneration` is present. Put the report path in the protected descriptor's `retention` field.
* The [preflight](PLACEMENT.md) checks the ticket, signatures, current release and retention horizon. The deployment job pins the same report through exchange and rechecks it at live authorization boundaries. The registry comparison verifies predecessor UID, generation, release and IR before allocation or resume. The earliest expiring proof limits execution. On timeout, preserve the pending record and use [interrupted activation recovery](../../examples/fleet/drill/RECOVERY.md).
* A rollback is a fresh reviewed promotion. A protected revert commit can carry the original locked source and image. Rebuild and sign for that commit, repeat admission and use the next physical sequence. Do not replay old credentials, journal files, tickets or generation numbers. Keep all referenced objects until every affected retention window and pending incident has closed. This CLI performs no garbage collection.

Run the [recovery drills](../../examples/fleet/drill/README.md) and the [Quint custody checks](../../verification/README.md) before changing storage or trust administration.
