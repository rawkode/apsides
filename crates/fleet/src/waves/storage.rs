//! Local, serialized deployment ledger. Every accepted change extends the
//! audit chain. A separate witness must attest the exact head before use.
use super::{Book, CHECKPOINT, Checkpoint, Command, Head, Policy, Reply, Review, Ticket, timely};
use crate::{Error, Result, decode, require, signature::Signed};
use compiler_core::digest;
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::Read as _,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const CORRUPT: Error = Error::Invalid("delivery journal unavailable or inconsistent");
const LIMIT: usize = 16 * 1024 * 1024;
const SCHEMA: &str = "CREATE TABLE waves_v1 (
    seq INTEGER PRIMARY KEY CHECK(seq>=0),
    body TEXT NOT NULL CHECK(length(CAST(body AS BLOB)) BETWEEN 1 AND 16777216),
    checksum TEXT NOT NULL CHECK(length(checksum)=71)
) STRICT";
const CLOCK: &str =
    "CREATE TABLE clock_v1 (id INTEGER PRIMARY KEY CHECK(id=1), now INTEGER NOT NULL) STRICT";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Record {
    policy_digest: String,
    parent: Head,
    sequence: u64,
    command: Command,
    book: Book,
}

/// Replay result for a separate compare-and-swap witness. This is not
/// permission to deploy and carries no signing key or checkpoint.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Proposal {
    pub parent: Head,
    pub head: Head,
    pub command_digest: String,
    pub accepted_at: i64,
}

/// Carry this evidence limit across any subsequent I/O. It never extends
/// an approval, observation, TLS validity interval or witness checkpoint.
pub struct Authorization {
    pub review: Review,
    pub checked_at: i64,
    pub expires_at: i64,
}

impl Authorization {
    /// # Errors
    /// Rejects clock rollback or a crossed deadline before the protected effect.
    pub fn check_at(&self, now: i64) -> Result<()> {
        require(
            now >= self.checked_at && now < self.expires_at,
            "delivery authority expired during validation",
        )
    }
}

pub struct Journal {
    db: Connection,
    policy: Policy,
}

fn clock() -> Result<i64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| CORRUPT)?
        .as_secs()
        .try_into()
        .map_err(|_| CORRUPT)
}

fn connect(path: &Path, create: bool) -> Result<Connection> {
    require(path.is_absolute(), "absolute journal path required")?;
    if create {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        opts.open(path).map_err(|_| CORRUPT)?;
    }
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| CORRUPT)?;
    db.busy_timeout(Duration::from_secs(3))
        .map_err(|_| CORRUPT)?;
    if create {
        db.execute_batch("PRAGMA journal_mode=WAL;")
            .map_err(|_| CORRUPT)?;
    }
    db.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA synchronous=FULL; PRAGMA wal_autocheckpoint=64;",
    )
    .map_err(|_| CORRUPT)?;
    let mode: String = db
        .query_one("PRAGMA journal_mode", [], |r| r.get(0))
        .map_err(|_| CORRUPT)?;
    let sync: i64 = db
        .query_one("PRAGMA synchronous", [], |r| r.get(0))
        .map_err(|_| CORRUPT)?;
    require(
        mode == "wal" && sync == 2,
        "unsafe delivery journal settings",
    )?;
    Ok(db)
}

fn insert(db: &Connection, record: &Record) -> Result<Head> {
    let body = serde_json::to_string(record).map_err(|_| CORRUPT)?;
    let head = record.head()?;
    require(
        body.len() <= LIMIT,
        "delivery journal record exceeds size limit",
    )?;
    db.execute(
        "INSERT INTO waves_v1 VALUES (?1,?2,?3)",
        params![
            i64::try_from(record.sequence).map_err(|_| CORRUPT)?,
            body,
            head.checksum
        ],
    )
    .map_err(|_| CORRUPT)?;
    Ok(head)
}

fn read(db: &Connection, policy: &Policy) -> Result<(Record, Head)> {
    let (seq, body, checksum): (i64, String, String) = db
        .query_one(
            "SELECT seq, CASE WHEN length(CAST(body AS BLOB))<=16777216 THEN body END, checksum
         FROM waves_v1 ORDER BY seq DESC LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(|_| CORRUPT)?;
    let record: Record = decode(&body, LIMIT, "journal record")?;
    let head = record.head()?;
    require(
        record.policy_digest == digest(policy)?
            && record.parent.fleet_id == policy.fleet_id
            && head.sequence == u64::try_from(seq).map_err(|_| CORRUPT)?
            && head.checksum == checksum,
        "unexpected delivery policy, state or checksum",
    )?;
    Ok((record, head))
}

fn anchored(policy: &Policy, head: &Head, now: i64) -> Result<i64> {
    let path = &policy.checkpoint_path;
    require(
        fs::symlink_metadata(path).is_ok_and(|m| m.is_file()),
        "missing independent delivery checkpoint",
    )?;
    let mut data = String::new();
    fs::File::open(path)
        .map_err(|_| CORRUPT)?
        .take(8193)
        .read_to_string(&mut data)
        .map_err(|_| CORRUPT)?;
    let signed: Signed<Checkpoint> = decode(&data, 8192, "delivery checkpoint")?;
    let checkpoint = signed.verify(CHECKPOINT, &policy.checkpoint_key)?;
    if checkpoint.head.fleet_id == head.fleet_id && checkpoint.head.sequence < head.sequence {
        return Err(Error::Unwitnessed("delivery"));
    }
    require(
        &checkpoint.head == head
            && timely(checkpoint.issued_at, now, 300)
            && now < checkpoint.expires_at
            && checkpoint.expires_at <= checkpoint.issued_at.saturating_add(300),
        "independent witness has not anchored this delivery head",
    )?;
    Ok(checkpoint.expires_at)
}

impl Record {
    fn head(&self) -> Result<Head> {
        Ok(Head {
            fleet_id: self.parent.fleet_id.clone(),
            sequence: self.sequence,
            checksum: digest(self)?,
        })
    }
}

fn watermark(db: &Connection, now: i64) -> Result<()> {
    require(
        db.execute("UPDATE clock_v1 SET now=?1 WHERE id=1 AND now<=?1", [now])
            .map_err(|_| CORRUPT)?
            == 1,
        "delivery clock regressed",
    )
}

impl Journal {
    /// # Errors
    /// Rejects existing files and unsafe or malformed policy.
    pub fn create(path: &Path, policy: Policy) -> Result<Self> {
        policy.validate()?;
        let mut db = connect(path, true)?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| CORRUPT)?;
        tx.execute_batch(SCHEMA).map_err(|_| CORRUPT)?;
        tx.execute_batch(CLOCK).map_err(|_| CORRUPT)?;
        tx.execute("INSERT INTO clock_v1 VALUES(1,0)", [])
            .map_err(|_| CORRUPT)?;
        let parent = Head {
            fleet_id: policy.fleet_id.clone(),
            sequence: 0,
            checksum: digest(&("delivery-v1", &policy))?,
        };
        insert(
            &tx,
            &Record {
                policy_digest: digest(&policy)?,
                parent,
                sequence: 0,
                command: Command::Status,
                book: Book::default(),
            },
        )?;
        tx.commit().map_err(|_| CORRUPT)?;
        Ok(Self { db, policy })
    }

    /// # Errors
    /// Missing or damaged storage never initializes an empty fleet.
    pub fn open(path: &Path, policy: Policy) -> Result<Self> {
        policy.validate()?;
        let db = connect(path, false)?;
        Self::check_schema(&db)?;
        read(&db, &policy)?;
        Ok(Self { db, policy })
    }

    fn check_schema(db: &Connection) -> Result<()> {
        for (name, expected) in [("waves_v1", SCHEMA), ("clock_v1", CLOCK)] {
            let sql: String = db
                .query_one("SELECT sql FROM sqlite_schema WHERE name=?1", [name], |r| {
                    r.get(0)
                })
                .map_err(|_| CORRUPT)?;
            require(sql == expected, "unknown delivery journal schema")?;
        }
        Ok(())
    }

    /// Read a witnessed point-in-time diagnosis without updating the clock.
    /// This connection cannot authorize a reservation or mutate the journal.
    ///
    /// # Errors
    /// Rejects untrusted state, clock regression and absent or expired witnesses.
    pub fn diagnose(path: &Path, policy: &Policy) -> Result<super::Diagnosis> {
        policy.validate()?;
        require(path.is_absolute(), "absolute journal path required")?;
        let mut db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|_| CORRUPT)?;
        db.busy_timeout(Duration::from_secs(3))
            .map_err(|_| CORRUPT)?;
        db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;")
            .map_err(|_| CORRUPT)?;
        let tx = db.transaction().map_err(|_| CORRUPT)?;
        let mode: String = tx
            .query_one("PRAGMA journal_mode", [], |r| r.get(0))
            .map_err(|_| CORRUPT)?;
        require(mode == "wal", "unsafe delivery journal settings")?;
        Self::check_schema(&tx)?;
        let (record, head) = read(&tx, policy)?;
        let high: i64 = tx
            .query_one("SELECT now FROM clock_v1 WHERE id=1", [], |r| r.get(0))
            .map_err(|_| CORRUPT)?;
        let now = clock()?;
        require(
            now >= high && high >= record.book.clock,
            "delivery clock regressed",
        )?;
        let until = anchored(policy, &head, now)?;
        let diagnosis = record.book.diagnosis(head, policy, now, until)?;
        tx.commit().map_err(|_| CORRUPT)?;
        let end = clock()?;
        require(
            now <= end && end < until,
            "checkpoint expired during diagnosis",
        )?;
        Ok(diagnosis)
    }

    /// # Errors
    /// Every mutation requires the current independent checkpoint. Status
    /// remains available for diagnostics and out-of-band recovery.
    pub fn execute_live(&mut self, command: Command) -> Result<Reply> {
        self.execute(command, clock)
    }

    fn execute(
        &mut self,
        command: Command,
        read_clock: impl FnOnce() -> Result<i64>,
    ) -> Result<Reply> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| CORRUPT)?;
        let (mut record, mut head) = read(&tx, &self.policy)?;
        let now = read_clock()?;
        watermark(&tx, now)?;
        let mut witnessed = anchored(&self.policy, &head, now).is_ok();
        let mut subject = None;
        match &command {
            Command::Status => {}
            Command::Preview { target } => {
                let preview = record.book.current(now).and_then(|r| r.subject(target));
                match preview {
                    Ok(value) => subject = Some(value),
                    Err(err) => {
                        tx.commit().map_err(|_| CORRUPT)?;
                        return Err(err);
                    }
                }
            }
            _ => {
                let result = require(witnessed, "new independent delivery checkpoint required")
                    .and_then(|()| {
                        record
                            .book
                            .apply(&self.policy, &command, now, &head.checksum)
                    });
                if let Err(error) = result {
                    tx.commit().map_err(|_| CORRUPT)?;
                    return Err(error);
                }
                record.sequence = head.sequence.checked_add(1).ok_or(CORRUPT)?;
                record.command = command;
                record.parent = head;
                head = insert(&tx, &record)?;
                witnessed = false;
            }
        }
        tx.commit().map_err(|_| CORRUPT)?;
        let eligible = if witnessed && record.book.available(&self.policy) {
            record
                .book
                .progress
                .iter()
                .filter(|(id, p)| {
                    p.pending.is_none()
                        && p.interrupted.is_none()
                        && p.retained.is_none()
                        && record.book.gate(&self.policy, id, now).is_ok()
                })
                .map(|(id, _)| id.clone())
                .collect()
        } else {
            Vec::new()
        };
        let revalidatable = record
            .book
            .progress
            .iter()
            .filter(|(id, p)| {
                witnessed && p.retained.is_some() && record.book.gate(&self.policy, id, now).is_ok()
            })
            .map(|(id, _)| id.clone())
            .collect();
        let verified = record
            .book
            .progress
            .keys()
            .filter(|id| witnessed && record.book.verified(&self.policy, id, now).is_ok())
            .cloned()
            .collect();
        let revision = record
            .book
            .review
            .as_ref()
            .map_or(0, |r| r.payload.revision);
        Ok(Reply {
            head,
            anchored: witnessed,
            revision,
            eligible,
            revalidatable,
            verified,
            progress: record.book.progress,
            requested_subject: subject,
        })
    }

    /// Re-read just before crossing a deployment boundary. This does not
    /// replace conditional writes or the independent profile-wide fence.
    ///
    /// # Errors
    /// An unanchored, expired, superseded or mismatched ticket cannot proceed.
    pub fn authorize_live(&mut self, ticket: &Ticket) -> Result<Authorization> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| CORRUPT)?;
        let (record, head) = read(&tx, &self.policy)?;
        let now = clock()?;
        watermark(&tx, now)?;
        let result = anchored(&self.policy, &head, now).and_then(|pin_until| {
            let (review, until) = record.book.authorized(&self.policy, ticket, now)?;
            Ok(Authorization {
                review: review.clone(),
                checked_at: now,
                expires_at: until.min(pin_until),
            })
        });
        tx.commit().map_err(|_| CORRUPT)?;
        let authorization = result?;
        authorization.check_at(clock()?)?;
        Ok(authorization)
    }

    /// Recompute the audit head for a witness *before* it signs a checkpoint.
    /// Compare this parent, command digest, and time to independently retained
    /// state and the intended command, even for the first transaction.
    ///
    /// # Errors
    /// Rejects divergent replay, future records and a racing change of head.
    pub fn proposal(&self) -> Result<Proposal> {
        let verified = self.audit()?;
        let (record, head) = read(&self.db, &self.policy)?;
        require(
            verified == head && record.book.clock <= clock()?,
            "unverified delivery head",
        )?;
        Ok(Proposal {
            parent: record.parent,
            head,
            command_digest: digest(&record.command)?,
            accepted_at: record.book.clock,
        })
    }

    /// Validate retained history and reproduce every previously authorized
    /// transition. A witness must also compare the resulting head independently.
    ///
    /// # Errors
    /// Rejects a broken link, missing row or state differing from replay.
    pub fn audit(&self) -> Result<Head> {
        let mut statement = self
            .db
            .prepare("SELECT seq,body,checksum FROM waves_v1 ORDER BY seq")
            .map_err(|_| CORRUPT)?;
        let mut rows = statement.query([]).map_err(|_| CORRUPT)?;
        let mut previous = Head {
            fleet_id: self.policy.fleet_id.clone(),
            sequence: 0,
            checksum: digest(&("delivery-v1", &self.policy))?,
        };
        let mut expected = 0_u64;
        let mut book = Book::default();
        while let Some(row) = rows.next().map_err(|_| CORRUPT)? {
            let seq =
                u64::try_from(row.get::<_, i64>(0).map_err(|_| CORRUPT)?).map_err(|_| CORRUPT)?;
            let body: String = row.get(1).map_err(|_| CORRUPT)?;
            let checksum: String = row.get(2).map_err(|_| CORRUPT)?;
            let r: Record = decode(&body, LIMIT, "audit record")?;
            let head = r.head()?;
            require(
                head.sequence == seq
                    && seq == expected
                    && r.parent == previous
                    && head.checksum == checksum
                    && r.policy_digest == digest(&self.policy)?,
                "delivery audit chain broken",
            )?;
            if seq == 0 {
                require(
                    matches!(r.command, Command::Status),
                    "invalid delivery genesis",
                )?;
            } else {
                require(
                    !matches!(r.command, Command::Status | Command::Preview { .. }),
                    "non-mutating delivery record",
                )?;
                book.apply(&self.policy, &r.command, r.book.clock, &previous.checksum)?;
            }
            require(
                digest(&book)? == digest(&r.book)?,
                "delivery replay diverged",
            )?;
            previous = head;
            expected = expected.checked_add(1).ok_or(CORRUPT)?;
        }
        require(expected > 0, "missing delivery genesis")?;
        Ok(previous)
    }
}
