# Cleanup upgrade predecessor

This version adds one `Backup` named `cleanup-backup` to the parent CNPG
example, with deletion policy `delete`. The parent example does not declare it,
so deploying the parent over this version also removes the controller's access
to the Backup API. The database, API workload, configuration, and reactions
remain identical.

The Backup references `cleanup-unconfigured-database`, which must remain
absent. It exercises a resource the successor drops, not a request to back up
the demo database.

From the repository root:

```sh
cuenv task build
cuenv task cnpgCleanupTypes
target/debug/aps lock \
  --source examples/cnpg/cleanup/program.tsx \
  --modules examples/cnpg/cleanup/.aps/crds/cnpg.ts,examples/cnpg/cleanup/.aps/crds/backup.ts
target/debug/aps compile \
  --source examples/cnpg/cleanup/program.tsx \
  --output work/cnpg-cleanup-compiled
```

Use a fresh compile output directory. Generated CRD modules stay under ignored
`.aps/`; their pinned generator task and source lock are tracked.
