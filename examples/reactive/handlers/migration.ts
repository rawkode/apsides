import type { HandlerEvent } from "@apsides/kubernetes/handler";
import {
  choice,
  count,
  type Data,
  digest,
  envelope,
  flag,
  fresh,
  integer,
  occurrenceId,
  optionalDigest,
  parse,
  proposal,
  write,
} from "./data.ts";

// One statically bound shop database. The runner supplies the ledger entry
// for the requested version and owns locking, approval and restore checks.
export function decide(data: Data): Data {
  const e = parse(data, {
    ...envelope,
    source: choice("migration-inbox"),
    occurrenceId,
    phase: choice("expand", "contract"),
    version: integer(1, 1_000_000_000),
    checksum: digest,
    currentVersion: count,
    appliedChecksum: optionalDigest,
    ambiguous: flag,
    restoreTested: flag,
    compatible: flag,
    expansionComplete: flag,
    oldReaders: count,
    destructiveApproval: optionalDigest,
  });
  const result = (decision: "hold" | "manual" | "already-applied" | "propose", reason: string) => ({
    ...proposal(e, "migration", decision, reason),
    phase: e.phase,
    version: String(e.version),
    checksum: e.checksum,
  });
  if (!fresh(e)) return result("hold", "stale");
  if (e.ambiguous) return result("manual", "uncertain-completion");
  if (e.appliedChecksum !== "none" || e.version <= e.currentVersion) {
    if (e.appliedChecksum === e.checksum && e.version <= e.currentVersion) {
      return result("already-applied", "matching-ledger");
    }
    return result("manual", "ledger-conflict");
  }
  if (e.version !== e.currentVersion + 1) return result("hold", "version-gap");
  if (!e.restoreTested || !e.compatible) return result("hold", "recovery-or-compatibility");
  if (e.phase === "contract") {
    if (!e.expansionComplete || e.oldReaders !== 0) return result("hold", "expansion-incomplete");
    if (e.destructiveApproval !== e.checksum) return result("hold", "approval-required");
  }
  return result("propose", "ready-for-runner");
}

export function handle(event: HandlerEvent<"migration-input">) {
  write("migration-result", decide(event.inputs["migration-input"].data));
}
