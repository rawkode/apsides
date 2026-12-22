import { deepStrictEqual, equal } from "node:assert/strict";
import { createHash } from "node:crypto";
import { DatabaseSync } from "node:sqlite";
import { candidate, fixtures, type Lab, post, read, stable, start, status } from "./lab.ts";

// 9. The fixed remediation can freeze one release in the local journal.
// A submitted alert cannot choose a different release or operation.
export async function incidents(lab: Lab) {
  const db = new DatabaseSync(":memory:");
  try {
    db.exec(`
      CREATE TABLE cases(release TEXT, fingerprint TEXT, occurrence TEXT, severity TEXT,
        PRIMARY KEY(release, fingerprint), UNIQUE(occurrence));
      CREATE TABLE freezes(release TEXT PRIMARY KEY, fingerprint TEXT);
    `);
    const alert = fixtures.incident.input;
    const find = () =>
      db.prepare("SELECT * FROM cases WHERE release=? AND fingerprint=?")
        .get(candidate, alert.fingerprint);
    const freeze = () => db.prepare("SELECT * FROM freezes WHERE release=?").get(candidate);
    let approved = "none";
    let active = candidate;
    const owner = lab.service(async (path, method) => {
      if (method === "GET" && path === "/state") return Response.json({ incident: find(), freeze: freeze() });
      if (method !== "POST") return status(405);
      const input = { ...alert, activeDigest: active };
      const result = await lab.handlers.run("incident", input);
      if (
        result.decision !== "page" || result.subjectDigest !== candidate ||
        active !== candidate || result.caseKey !== alert.fingerprint ||
        result.occurrenceId !== alert.occurrenceId || start >= Number(result.expiresAt)
      ) return status(409);
      if (path === "/record") {
        if (find()) return status(204);
        db.prepare("INSERT INTO cases VALUES (?, ?, ?, ?)").run(
          candidate,
          alert.fingerprint,
          alert.source + "/" + alert.occurrenceId,
          result.severity ?? "none",
        );
        return status(503);
      }
      if (
        path !== "/freeze" || !find() || result.remediation !== "freeze-promotions" ||
        approved !== candidate
      ) return status(409);
      if (freeze()) return status(204);
      db.prepare("INSERT INTO freezes VALUES (?, ?)").run(candidate, alert.fingerprint);
      return status(503);
    });
    const inspect = async () => JSON.parse(await read(owner, "/state"));
    await post(owner, "/freeze", 409);
    await post(owner, "/record", 503);
    const incident = {
      release: candidate,
      fingerprint: alert.fingerprint,
      occurrence: alert.source + "/" + alert.occurrenceId,
      severity: "critical",
    };
    deepStrictEqual(await inspect(), { incident });
    await post(owner, "/record");
    await post(owner, "/freeze", 409);
    approved = candidate;
    active = stable;
    await post(owner, "/freeze", 409);
    deepStrictEqual(await inspect(), { incident });
    active = candidate;
    await post(owner, "/freeze", 503);
    const receipt = await inspect();
    deepStrictEqual(receipt, { incident, freeze: { release: candidate, fingerprint: alert.fingerprint } });
    await post(owner, "/record");
    await post(owner, "/freeze");
    deepStrictEqual(await inspect(), receipt);
    const counts = db.prepare(
      "SELECT (SELECT count(*) FROM cases) AS cases, (SELECT count(*) FROM freezes) AS freezes",
    ).get();
    deepStrictEqual({ ...counts }, { cases: 1, freezes: 1 });
    return { ...counts, readBackAfterLostAck: ["record", "freeze"] };
  } finally {
    db.close();
  }
}

// 10. Both scripts are fixed here. No SQL comes from an observation,
// handler, URL or file. Each script and its receipt commit together.
const expand = "ALTER TABLE orders ADD COLUMN current TEXT; UPDATE orders SET current=legacy;";
const contract = "ALTER TABLE orders DROP COLUMN legacy;";
const checksum = (sql: string) => "sha256:" + createHash("sha256").update(sql).digest("hex");
const initial = "CREATE TABLE orders(id INTEGER PRIMARY KEY, legacy TEXT NOT NULL)";
const rows = (db: DatabaseSync) => db.prepare("SELECT * FROM orders ORDER BY id").all().map((row) => ({ ...row }));

function restore(db: DatabaseSync, expanded: boolean) {
  const backup = rows(db);
  const scratch = new DatabaseSync(":memory:");
  try {
    scratch.exec(initial);
    if (expanded) scratch.exec("ALTER TABLE orders ADD COLUMN current TEXT");
    for (const row of backup) {
      if (expanded) scratch.prepare("INSERT INTO orders VALUES (?, ?, ?)").run(row.id!, row.legacy!, row.current!);
      else scratch.prepare("INSERT INTO orders VALUES (?, ?)").run(row.id!, row.legacy!);
    }
    deepStrictEqual(rows(scratch), rows(db));
    return checksum(JSON.stringify(rows(scratch)));
  } finally {
    scratch.close();
  }
}

export async function migrations(lab: Lab) {
  const db = new DatabaseSync(":memory:");
  try {
    db.exec(initial);
    db.exec(`
      INSERT INTO orders VALUES (1, 'order-a'), (2, 'order-b');
      CREATE TABLE ledger(version INTEGER PRIMARY KEY, checksum TEXT NOT NULL);
    `);
    const ledger = () => db.prepare("SELECT version, checksum FROM ledger ORDER BY version").all();
    const applied = (version: number) => db.prepare("SELECT checksum FROM ledger WHERE version=?").get(version);
    const acquired = Promise.withResolvers<void>();
    const unblock = Promise.withResolvers<void>();
    let restoreDigest = "none";
    let readable = true;
    let locked = false;
    let approval = "none";
    let readers = 2;
    let sequence = 7;
    const runner = lab.service(async (path, method) => {
      if (locked) return status(423);
      if (method === "GET" && path === "/ledger") return readable ? Response.json(ledger()) : status(503);
      if (method !== "POST" || (path !== "/expand" && path !== "/contract")) return status(405);
      const expanding = path === "/expand";
      const version = expanding ? 8 : 9;
      const sql = expanding ? expand : contract;
      const digest = checksum(sql);
      locked = true;
      db.exec("BEGIN IMMEDIATE");
      let committed = false;
      try {
        const tested = restoreDigest === checksum(JSON.stringify(rows(db)));
        const compatible = expanding || rows(db).every((row) => row.current === row.legacy);
        const input = {
          ...fixtures.migration.input,
          phase: expanding ? "expand" : "contract",
          version: String(version),
          occurrenceId: "schema-" + version,
          sequence: String(++sequence),
          checksum: digest,
          currentVersion: String(7 + ledger().length),
          appliedChecksum: String(applied(version)?.checksum ?? "none"),
          ambiguous: String(!readable),
          expansionComplete: String(applied(8)?.checksum === checksum(expand)),
          restoreTested: String(tested),
          compatible: String(compatible),
          oldReaders: String(readers),
          destructiveApproval: approval,
        };
        const result = await lab.handlers.run("migration", input);
        if (!readable || result.decision === "manual") return status(412);
        if (result.decision === "already-applied" && applied(version)?.checksum === digest) return status(204);
        if (
          result.decision !== "propose" || result.checksum !== digest ||
          result.version !== String(version) || result.subjectDigest !== candidate ||
          !tested || !compatible || start >= Number(result.expiresAt)
        ) return status(409);
        if (expanding) {
          acquired.resolve();
          await unblock.promise; // inject a second writer while holding the transaction
        } else if (approval !== digest || readers !== 0 || !applied(8)) return status(409);
        db.exec(sql);
        db.prepare("INSERT INTO ledger VALUES (?, ?)").run(version, digest);
        db.exec("COMMIT");
        committed = true;
        return status(expanding ? 503 : 204);
      } finally {
        if (!committed) db.exec("ROLLBACK");
        locked = false;
      }
    });

    await post(runner, "/expand", 409); // no restore yet
    restoreDigest = restore(db, false);
    await post(runner, "/contract", 409);
    const pending = post(runner, "/expand", 503);
    try {
      await Promise.race([
        acquired.promise,
        pending.then(() => {
          throw new Error("missing migration lock");
        }),
      ]);
      await post(runner, "/expand", 423);
    } finally {
      unblock.resolve();
      await pending;
    }
    readable = false;
    equal((await runner("/ledger")).status, 503);
    await post(runner, "/expand", 412);
    readable = true;
    const v8 = { version: 8, checksum: checksum(expand) };
    deepStrictEqual(JSON.parse(await read(runner, "/ledger")), [v8]);
    await post(runner, "/expand"); // recovery reads an exact immutable match
    restoreDigest = restore(db, true);
    await post(runner, "/contract", 409);
    readers = 0;
    await post(runner, "/contract", 409);
    approval = checksum(contract);
    readers = 1;
    await post(runner, "/contract", 409);
    readers = 0;
    await post(runner, "/contract");
    await post(runner, "/contract");
    const versions = JSON.parse(await read(runner, "/ledger"));
    deepStrictEqual(versions, [v8, { version: 9, checksum: approval }]);
    deepStrictEqual(rows(db), [{ id: 1, current: "order-a" }, { id: 2, current: "order-b" }]);
    return { versions, restored: [7, 8], retainedRows: rows(db).length, manualOnUncertainty: true };
  } finally {
    db.close();
  }
}
