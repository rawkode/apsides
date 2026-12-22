//! One bounded journal row. BEGIN IMMEDIATE serializes readers that can
//! transition state, including independent processes holding separate handles.
//! The checksum detects accidental corruption. It is not a trust anchor.

use super::{
    Command, Error, Lane, Pending, Phase, Policy, Reply, Result, decisions, digest, require,
};
use crate::{decode, sha256};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use std::{fs::OpenOptions, path::Path, time::Duration};

const STORAGE: Error = Error::Invalid("occurrence storage unavailable or corrupt");
const BOUND: usize = 65_536;
const SCHEMA: &str = "CREATE TABLE occurrence_v1 (
  lane INTEGER PRIMARY KEY CHECK (lane=1),
  body TEXT NOT NULL CHECK (length(CAST(body AS BLOB)) BETWEEN 1 AND 65536),
  checksum TEXT NOT NULL CHECK (length(checksum)=71)
) STRICT";

fn connect(path: &Path, initialize: bool) -> Result<Connection> {
    require(
        path.is_absolute(),
        "absolute occurrence database path required",
    )?;
    if initialize {
        // Never turn an open failure into a fresh replay cursor.
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(path).map_err(|_| STORAGE)?;
    }
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| STORAGE)?;
    connection
        .busy_timeout(Duration::from_secs(3))
        .map_err(|_| STORAGE)?;
    if initialize {
        connection
            .execute_batch("PRAGMA journal_mode=WAL;")
            .map_err(|_| STORAGE)?;
    }
    connection
        .execute_batch(
            "PRAGMA trusted_schema=OFF; PRAGMA synchronous=FULL;
         PRAGMA wal_autocheckpoint=64; PRAGMA journal_size_limit=1048576;",
        )
        .map_err(|_| STORAGE)?;
    let mode: String = connection
        .query_one("PRAGMA journal_mode", [], |r| r.get(0))
        .map_err(|_| STORAGE)?;
    let sync: i64 = connection
        .query_one("PRAGMA synchronous", [], |r| r.get(0))
        .map_err(|_| STORAGE)?;
    require(
        mode == "wal" && sync == 2,
        "occurrence store requires WAL and FULL sync",
    )?;
    Ok(connection)
}

pub(super) fn create(path: &Path, policy: &Policy) -> Result<Connection> {
    let mut db = connect(path, true)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| STORAGE)?;
    tx.execute_batch(SCHEMA).map_err(|_| STORAGE)?;
    let state = Lane {
        policy: digest(policy)?,
        clock: 0,
        cursor: policy.first_sequence - 1,
        pending: None,
        receipts: Vec::new(),
    };
    let body = serde_json::to_string(&state).map_err(|_| STORAGE)?;
    tx.execute(
        "INSERT INTO occurrence_v1 VALUES (1, ?1, ?2)",
        params![body, digest(&state)?],
    )
    .map_err(|_| STORAGE)?;
    tx.commit().map_err(|_| STORAGE)?;
    Ok(db)
}

pub(super) fn open(path: &Path, policy: &Policy) -> Result<Connection> {
    let db = connect(path, false)?;
    load(&db, policy)?;
    Ok(db)
}

fn load(connection: &Connection, policy: &Policy) -> Result<Lane> {
    let schema: String = connection
        .query_one("SELECT sql FROM sqlite_schema", [], |r| r.get(0))
        .map_err(|_| STORAGE)?;
    require(schema == SCHEMA, "unsupported occurrence store schema")?;
    let (raw, checksum): (String, String) = connection.query_one(
        "SELECT body, checksum FROM occurrence_v1 WHERE lane=1 AND length(CAST(body AS BLOB))<=65536",
        [], |r| Ok((r.get(0)?, r.get(1)?)),
    ).map_err(|_| STORAGE)?;
    let state: Lane = decode(&raw, BOUND, "occurrence journal")?;
    require(
        checksum == digest(&state)?,
        "occurrence journal checksum mismatch",
    )?;
    state.validate(policy)?;
    Ok(state)
}

impl Lane {
    fn validate(&self, policy: &Policy) -> Result<()> {
        require(
            self.policy == digest(policy)?
                && self.cursor >= policy.first_sequence - 1
                && self.cursor <= super::MAX_SEQUENCE
                && self.clock <= super::MAX_TIME,
            "occurrence policy or cursor mismatch",
        )?;
        let count = (self.cursor + 1 - policy.first_sequence).min(u64::from(policy.receipt_limit));
        require(
            u64::try_from(self.receipts.len()).ok() == Some(count)
                && self
                    .receipts
                    .iter()
                    .rev()
                    .zip((0..=self.cursor).rev())
                    .all(|(r, seq)| {
                        r.sequence == seq && sha256(&r.key) && sha256(&r.evidence_digest)
                    }),
            "inconsistent occurrence receipts",
        )?;
        if let Some(pending) = &self.pending {
            pending.validate(policy, self)?;
        }
        Ok(())
    }
}

impl Pending {
    fn validate(&self, policy: &Policy, lane: &Lane) -> Result<()> {
        let event = decisions::verify(&self.input, policy, self.accepted_at)?;
        let s = &self.status;
        require(
            self.accepted_at <= lane.clock
                && event.sequence == lane.cursor + 1
                && event.key == s.key
                && event.expires == s.expires_at
                && s.input_digest == digest(&self.input)?
                && lane.receipts.iter().all(|receipt| receipt.key != s.key)
                && s.attempts <= policy.max_attempts + u8::from(s.phase != Phase::Ready)
                && s.ready_at >= self.accepted_at
                && (s.phase == Phase::Dead) == s.dead_at.is_some()
                && s.dead_at
                    .is_none_or(|t| self.accepted_at <= t && t <= lane.clock)
                && (s.phase == Phase::Uncertain) == s.ticket.is_some(),
            "inconsistent pending occurrence",
        )?;
        if let Some(t) = &s.ticket {
            require(
                t.attempt > 0
                    && t.attempt == s.attempts
                    && t.key == s.key
                    && t.input_digest == s.input_digest
                    && t.issued_at >= s.ready_at
                    && t.issued_at <= lane.clock
                    && t.issued_at < s.expires_at
                    && t.expires_at == s.expires_at
                    && t.decision_digest == digest(&decisions::expected(&self.input.payload)?)?,
                "inconsistent occurrence dispatch",
            )?;
        }
        Ok(())
    }
}

pub(super) fn execute(
    db: &mut Connection,
    policy: &Policy,
    command: Command,
    clock: impl FnOnce() -> Result<u64>,
) -> Result<Reply> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| STORAGE)?;
    let mut lane = load(&tx, policy)?;
    let now = clock()?;
    lane.observe(now)?;
    // Rejecting a command must not rewind independently observed time or
    // expiry. Discard *only* its tentative changes, then commit the observation.
    let mut candidate = lane.clone();
    let publication = candidate.apply(policy, command, now);
    if publication.is_ok() {
        lane = candidate;
    }
    lane.validate(policy)?;
    let checkpoint = digest(&lane)?;
    let body = serde_json::to_string(&lane).map_err(|_| STORAGE)?;
    let changed = tx
        .execute(
            "UPDATE occurrence_v1 SET body=?1, checksum=?2 WHERE lane=1",
            params![body, checkpoint],
        )
        .map_err(|_| STORAGE)?;
    require(changed == 1, "missing occurrence lane")?;
    tx.commit().map_err(|_| STORAGE)?;
    Ok(Reply {
        cursor: lane.cursor,
        checkpoint,
        outstanding: lane.pending.map(|p| p.status),
        receipts: lane.receipts,
        publication: publication?,
    })
}
