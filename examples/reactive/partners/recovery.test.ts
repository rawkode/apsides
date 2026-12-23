import { test } from "bun:test";
// Scenarios 9–10. The external sink survives the simulated worker losing
// a reply. The signed inbox is a separate component, outside these tests.
import { deepStrictEqual, equal } from "node:assert/strict";
import { isDeepStrictEqual } from "node:util";
import { decide as incident } from "../handlers/incident.ts";
import { decide as migrate } from "../handlers/migration.ts";
import { candidate, capture, fixtures, matches, other, type Review, start } from "./observations.ts";

class CaseOwner {
  alert = { ...fixtures.incident.input };
  readonly cases = new Map<string, string>();
  readonly freezes: string[] = [];
  approvedRelease = "none";
  readBackAvailable = true;

  review() {
    return capture(this.alert, incident(this.alert), 1);
  }

  deliver(review: Review, fault: "lost-case-ack" | "lost-freeze-ack" | "none" = "none") {
    const fresh = this.review();
    if (
      !matches(review, fresh, start) ||
      !["record", "page"].includes(fresh.result.decision ?? "")
    ) return "hold";
    // The verified fingerprint groups notifications for the same issue.
    // Bind it to the release, even when the notification ID changes.
    const key = this.alert.subjectDigest + "/" + this.alert.fingerprint;
    if (!this.readBackAvailable) return "manual";
    if (!this.cases.has(key)) {
      this.cases.set(key, this.alert.occurrenceId);
      if (fault === "lost-case-ack") return "unknown";
    }
    if (fresh.result.remediation !== "freeze-promotions") return "recorded";
    if (this.alert.subjectDigest !== this.approvedRelease) return "approval-required";
    if (!this.freezes.includes(key)) {
      this.freezes.push(key);
      if (fault === "lost-freeze-ack") return "unknown";
    }
    return "confirmed";
  }
}

test("9 · lost case and remediation acknowledgements cause one case and one approved freeze", () => {
  const owner = new CaseOwner();
  const review = owner.review();
  equal(owner.deliver(review, "lost-case-ack"), "unknown");
  equal(owner.deliver(review), "approval-required");
  equal(owner.freezes.length, 0);
  owner.approvedRelease = candidate;
  equal(owner.deliver(review, "lost-freeze-ack"), "unknown");
  owner.readBackAvailable = false;
  equal(owner.deliver(review), "manual");
  owner.readBackAvailable = true;
  equal(owner.deliver(review), "confirmed");
  owner.alert = { ...owner.alert, occurrenceId: "second-notification", sequence: "100" };
  equal(owner.deliver(owner.review()), "confirmed");
  equal(owner.cases.size, 1);
  equal(owner.freezes.length, 1);
});

test("9 · a new release or forged operation stops the incident adapter", () => {
  const owner = new CaseOwner();
  const review = owner.review();
  const forged = { ...review, result: { ...review.result, remediation: "replace-release" } };
  equal(owner.deliver(forged), "hold");
  owner.alert.activeDigest = other;
  equal(owner.deliver(review), "hold");
  equal(owner.deliver(owner.review()), "hold");
  equal(owner.cases.size, 0);
  equal(owner.freezes.length, 0);
});

type Row = { legacy?: string; current?: string };
type Migration = typeof fixtures.migration.input;
const expansion = fixtures.migration.input;
const contract: Migration = {
  ...expansion,
  phase: "contract",
  version: "9",
  checksum: other,
  sequence: "9",
  occurrenceId: "schema-9",
};

// A fixed two-operation model of a transactional schema ledger. Model
// scratch restore by round-tripping the backup and checking the rows.
class Database {
  locked = false;
  ledgerReadable = true;
  readonly ledger = new Map<number, string>();
  rows: Row[] = [{ legacy: "order-a" }, { legacy: "order-b" }];
  backup: Row[] = [];
  oldReaders = 2;
  approval = "none";

  review(operation: Migration) {
    const restored: unknown = JSON.parse(JSON.stringify(this.backup));
    const input = {
      ...operation,
      currentVersion: String(7 + this.ledger.size),
      appliedChecksum: this.ledger.get(Number(operation.version)) ?? "none",
      ambiguous: String(!this.ledgerReadable),
      restoreTested: String(isDeepStrictEqual(restored, this.rows)),
      expansionComplete: String(this.ledger.get(8) === expansion.checksum),
      oldReaders: String(this.oldReaders),
      destructiveApproval: this.approval,
    };
    return capture(input, migrate(input), 1);
  }

  apply(operation: Migration, review: Review, loseAck = false) {
    if (this.locked) return "busy";
    this.locked = true;
    try {
      if (!this.ledgerReadable) return "manual";
      // This owner accepts only the two predeclared migrations.
      if (!isDeepStrictEqual(operation, expansion) && !isDeepStrictEqual(operation, contract)) return "hold";
      const current = this.review(operation);
      if (current.result.decision === "already-applied") return "confirmed";
      if (current.result.decision === "manual") return "manual";
      if (!matches(review, current, start) || current.result.decision !== "propose") return "hold";
      const migrated: Row[] = [];
      for (const row of this.rows) {
        if (!row.legacy) return "manual";
        if (operation.phase === "expand") migrated.push({ ...row, current: row.legacy });
        else if (row.current === row.legacy) migrated.push({ current: row.current });
        else return "manual";
      }
      this.rows = migrated;
      this.ledger.set(Number(operation.version), operation.checksum);
      return loseAck ? "unknown" : "confirmed";
    } finally {
      this.locked = false;
    }
  }
}

test("10 · require a tested restore, lock, expansion, drained readers and destructive approval", () => {
  const db = new Database();
  equal(db.apply(expansion, db.review(expansion)), "hold");
  db.backup = structuredClone(db.rows);
  equal(db.apply(contract, db.review(contract)), "hold");
  db.locked = true;
  const reviewed = db.review(expansion);
  equal(db.apply(expansion, reviewed), "busy");
  db.locked = false;
  equal(db.apply(expansion, reviewed, true), "unknown");
  db.ledgerReadable = false;
  equal(db.apply(expansion, reviewed), "manual");
  db.ledgerReadable = true;
  equal(db.apply(expansion, reviewed), "confirmed");
  equal(db.ledger.size, 1);
  deepStrictEqual(db.rows, [
    { legacy: "order-a", current: "order-a" },
    { legacy: "order-b", current: "order-b" },
  ]);
  db.backup = structuredClone(db.rows);
  equal(db.apply(contract, db.review(contract)), "hold");
  db.oldReaders = 0;
  equal(db.apply(contract, db.review(contract)), "hold");
  db.approval = contract.checksum;
  const approved = db.review(contract);
  db.oldReaders = 1; // stale review cannot contract across a reader restart
  equal(db.apply(contract, approved), "hold");
  db.oldReaders = 0;
  equal(db.apply(contract, db.review(contract)), "confirmed");
  deepStrictEqual(db.rows, [{ current: "order-a" }, { current: "order-b" }]);
  deepStrictEqual([...db.ledger.entries()], [[8, expansion.checksum], [9, contract.checksum]]);
});

test("10 · a conflicting ledger checksum requires an operator and leaves rows alone", () => {
  const db = new Database();
  db.ledger.set(8, other);
  const before = structuredClone(db.rows);
  equal(db.apply(expansion, db.review(expansion)), "manual");
  deepStrictEqual(db.rows, before);
  equal(db.ledger.get(8), other);
});
