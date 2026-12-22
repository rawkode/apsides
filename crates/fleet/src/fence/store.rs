//! Linearize journal transitions under SQLite's writer lock. A separately
//! protected checkpoint file is re-read on every admission and mutation.

use super::{
    CHECKPOINT_PURPOSE, Checkpoint, Command, Error, Fence, Head, Policy, Reply, Request, Result,
    Signed, State, journal::timely, require,
};
use crate::{decode, sha256};
use compiler_core::digest;
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::{fs, io::Read, path::Path, time::Duration};

const STORAGE: Error = Error::Invalid("profile journal unavailable or corrupt");
const UNWITNESSED: Error = Error::Invalid("profile checkpoint unavailable, stale or divergent");
const SCHEMA: &str = "CREATE TABLE profile_v1 (
  id INTEGER PRIMARY KEY CHECK(id=1),
  state TEXT NOT NULL CHECK(length(CAST(state AS BLOB)) BETWEEN 1 AND 1048576)
) STRICT";
const CLOCK_SCHEMA: &str = "CREATE TABLE clock_v1 (
  id INTEGER PRIMARY KEY CHECK(id=1),
  policy TEXT NOT NULL,
  watermark INTEGER NOT NULL CHECK(watermark>=0)
) STRICT";

pub(super) fn now() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    clock: i64,
    accepted_at: i64,
    head: Head,
    previous: String,
    event: String,
    state: State,
}

impl Record {
    fn genesis(policy: &Policy) -> Result<Self> {
        let mut record = Self {
            clock: 0,
            accepted_at: 0,
            head: Head {
                policy_digest: digest(policy)?,
                sequence: 0,
                digest: String::new(),
            },
            previous: "genesis".into(),
            event: "initialize".into(),
            state: State::new(policy),
        };
        record.head.digest = record.commitment()?;
        Ok(record)
    }

    fn commitment(&self) -> Result<String> {
        Ok(digest(&(
            "apsides.dev/profile-head/v1",
            &self.head.policy_digest,
            self.head.sequence,
            self.accepted_at,
            &self.previous,
            &self.event,
            &self.state,
        ))?)
    }

    fn anchored(&self, policy: &Policy, now: i64) -> Result<i64> {
        let path = &policy.checkpoint_path;
        let meta = fs::symlink_metadata(path).map_err(|_| UNWITNESSED)?;
        require(
            meta.is_file() && meta.len() <= 4096,
            "invalid checkpoint file",
        )?;
        let mut raw = String::new();
        fs::File::open(path)
            .map_err(|_| UNWITNESSED)?
            .take(4097)
            .read_to_string(&mut raw)
            .map_err(|_| UNWITNESSED)?;
        let signed: Signed<Checkpoint> = decode(&raw, 4096, "profile checkpoint")?;
        let pin = signed.verify(CHECKPOINT_PURPOSE, &policy.checkpoint_key)?;
        if pin.head.policy_digest == self.head.policy_digest
            && pin.head.sequence < self.head.sequence
        {
            return Err(Error::Unwitnessed("profile"));
        }
        timely(pin.issued_at, pin.expires_at, now)?;
        require(
            pin.head == self.head,
            "profile journal and external checkpoint disagree",
        )?;
        Ok(pin.expires_at)
    }

    fn apply(&mut self, policy: &Policy, command: Command, time: i64) -> Result<bool> {
        let Command::Apply { request } = command else {
            return Ok(false);
        };
        self.anchored(policy, time)?;
        self.advance(policy, &request, time)?;
        Ok(true)
    }

    fn advance(&mut self, policy: &Policy, request: &Signed<Request>, time: i64) -> Result<()> {
        let proposal = request.verify(
            super::COMMAND_PURPOSE,
            policy.authority(&request.payload.operation),
        )?;
        timely(proposal.issued_at, proposal.expires_at, time)?;
        require(proposal.expected == self.head, "stale profile command")?;
        let id = digest(request)?;
        self.state.apply(policy, proposal, &id, time)?;
        self.previous.clone_from(&self.head.digest);
        self.event = id;
        self.accepted_at = time;
        self.head.sequence = self.head.sequence.checked_add(1).ok_or(STORAGE)?;
        self.head.digest = self.commitment()?;
        Ok(())
    }
}

/// Independently retained state for the checkpoint signer. Keep this in a
/// separate, monotonic store. Never initialize it from a journal status.
#[derive(Clone, Deserialize, Serialize)]
#[serde(transparent)]
pub struct Witness(Record);

impl Witness {
    /// Derive the sole empty head from protected policy.
    ///
    /// # Errors
    /// Rejects invalid policy and canonical encoding errors.
    pub fn genesis(policy: &Policy) -> Result<Self> {
        policy.validate_pins()?;
        Ok(Self(Record::genesis(policy)?))
    }

    /// Head to pin only after independently persisting the witness.
    #[must_use]
    pub const fn head(&self) -> &Head {
        &self.0.head
    }

    /// Re-execute a retained signed request against independent prior state.
    /// Persist the result with compare-and-swap before signing a checkpoint.
    ///
    /// # Errors
    /// Rejects stale or altered input, an invalid transition, or a different
    /// resulting head. `now` comes from the witness's own trusted clock.
    pub fn confirm(
        &self,
        policy: &Policy,
        request: &Signed<Request>,
        candidate: &Head,
        accepted_at: i64,
        now: i64,
    ) -> Result<Self> {
        timely(request.payload.issued_at, request.payload.expires_at, now)?;
        self.replay(policy, request, candidate, accepted_at, now)
    }

    /// Recover a physically committed but still unwitnessed successor after
    /// the original signing window. No external work is authorized here.
    ///
    /// # Errors
    /// Requires an independent, current recovery attestation for this exact
    /// committed head and a valid original command at its recorded acceptance.
    pub fn reconcile(
        &self,
        policy: &Policy,
        request: &Signed<Request>,
        certificate: &Signed<super::Reconciliation>,
        now: i64,
    ) -> Result<Self> {
        let proof = certificate.verify(super::RECONCILIATION_PURPOSE, &policy.recovery_key)?;
        timely(proof.issued_at, proof.expires_at, now)?;
        require(
            request.payload.expires_at <= proof.issued_at
                && proof.accepted_at <= proof.issued_at
                && sha256(&proof.evidence_digest),
            "invalid delayed witness reconciliation",
        )?;
        self.replay(policy, request, &proof.candidate, proof.accepted_at, now)
    }

    fn replay(
        &self,
        policy: &Policy,
        request: &Signed<Request>,
        candidate: &Head,
        accepted_at: i64,
        now: i64,
    ) -> Result<Self> {
        let mut next = self.0.clone();
        require(
            next.head.policy_digest == digest(policy)?
                && next.head.digest == next.commitment()?
                && next.accepted_at <= accepted_at
                && accepted_at <= now,
            "invalid witness state or transaction time",
        )?;
        next.advance(policy, request, accepted_at)?;
        require(
            next.head == *candidate,
            "unexpected profile journal successor",
        )?;
        next.clock = accepted_at;
        Ok(Self(next))
    }
}

fn connect(path: &Path, create: bool) -> Result<Connection> {
    require(path.is_absolute(), "absolute profile journal path required")?;
    if create {
        let mut options = fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(path).map_err(|_| STORAGE)?;
    }
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| STORAGE)?;
    db.busy_timeout(Duration::from_secs(3))
        .map_err(|_| STORAGE)?;
    if create {
        db.execute_batch("PRAGMA journal_mode=WAL;")
            .map_err(|_| STORAGE)?;
    }
    db.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA synchronous=FULL;
        PRAGMA wal_autocheckpoint=64; PRAGMA journal_size_limit=4194304;",
    )
    .map_err(|_| STORAGE)?;
    let mode: String = db
        .query_one("PRAGMA journal_mode", [], |r| r.get(0))
        .map_err(|_| STORAGE)?;
    let sync: i64 = db
        .query_one("PRAGMA synchronous", [], |r| r.get(0))
        .map_err(|_| STORAGE)?;
    require(
        mode == "wal" && sync == 2,
        "profile journal durability unavailable",
    )?;
    Ok(db)
}

pub(super) fn clock(path: &Path, policy: &Policy, create: bool) -> Result<Connection> {
    let mut db = connect(&path.with_added_extension("clock"), create)?;
    if create {
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| STORAGE)?;
        tx.execute_batch(CLOCK_SCHEMA).map_err(|_| STORAGE)?;
        tx.execute("INSERT INTO clock_v1 VALUES (1,?1,0)", [digest(policy)?])
            .map_err(|_| STORAGE)?;
        tx.commit().map_err(|_| STORAGE)?;
    }
    watermark(&db, &digest(policy)?)?;
    Ok(db)
}

fn watermark(db: &Connection, policy_digest: &str) -> Result<i64> {
    let schema: String = db
        .query_one("SELECT sql FROM sqlite_schema", [], |r| r.get(0))
        .map_err(|_| STORAGE)?;
    require(schema == CLOCK_SCHEMA, "unsupported profile clock schema")?;
    db.query_one(
        "SELECT watermark FROM clock_v1 WHERE id=1 AND policy=?1",
        [policy_digest],
        |r| r.get(0),
    )
    .map_err(|_| STORAGE)
}

// Complete the clock update independently of any rejected authorization.
// The admission process does not need mutation rights to the profile journal.
fn tick(db: &mut Connection, policy_digest: &str, clock: impl FnOnce() -> i64) -> Result<i64> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| STORAGE)?;
    let floor = watermark(&tx, policy_digest)?;
    let time = clock();
    require(time > 0 && time >= floor, "profile clock regressed")?;
    if time > floor {
        let count = tx
            .execute("UPDATE clock_v1 SET watermark=?1 WHERE id=1", [time])
            .map_err(|_| STORAGE)?;
        require(count == 1, "missing profile clock")?;
    }
    tx.commit().map_err(|_| STORAGE)?;
    Ok(time)
}

pub(super) fn create(path: &Path, policy: &Policy) -> Result<Connection> {
    let record = Record::genesis(policy)?;
    let mut db = connect(path, true)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| STORAGE)?;
    tx.execute_batch(SCHEMA).map_err(|_| STORAGE)?;
    tx.execute(
        "INSERT INTO profile_v1 VALUES (1,?1)",
        params![serde_json::to_string(&record).map_err(|_| STORAGE)?],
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

pub(super) fn open_read_only(path: &Path, policy: &Policy) -> Result<Connection> {
    require(path.is_absolute(), "absolute profile journal path required")?;
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| STORAGE)?;
    db.busy_timeout(Duration::from_secs(3))
        .map_err(|_| STORAGE)?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;")
        .map_err(|_| STORAGE)?;
    let mode: String = db
        .query_one("PRAGMA journal_mode", [], |r| r.get(0))
        .map_err(|_| STORAGE)?;
    require(mode == "wal", "profile journal durability unavailable")?;
    load(&db, policy)?;
    Ok(db)
}

fn load(db: &Connection, policy: &Policy) -> Result<Record> {
    let schema: String = db
        .query_one("SELECT sql FROM sqlite_schema", [], |r| r.get(0))
        .map_err(|_| STORAGE)?;
    require(schema == SCHEMA, "unsupported profile journal schema")?;
    let raw: String = db
        .query_one(
            "SELECT state FROM profile_v1 WHERE id=1 AND length(CAST(state AS BLOB)) <= 1048576",
            [],
            |r| r.get(0),
        )
        .map_err(|_| STORAGE)?;
    let record: Record = decode(&raw, 1_048_576, "profile journal")?;
    require(
        record.clock >= record.accepted_at
            && record.head.policy_digest == digest(policy)?
            && record.head.digest == record.commitment()?,
        "profile journal commitment mismatch",
    )?;
    Ok(record)
}

pub(super) fn execute(
    fence: &mut Fence,
    command: Command,
    clock: impl FnOnce() -> i64,
) -> Result<Reply> {
    let policy = &fence.policy;
    let tx = fence
        .db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| STORAGE)?;
    let mut record = load(&tx, policy)?;
    let time = tick(&mut fence.clock, &record.head.policy_digest, clock)?;
    require(time > 0 && time >= record.clock, "profile clock regressed")?;
    let changed = record.apply(policy, command, time);
    if changed.is_err() {
        // Reject every tentative change while preserving the observed clock.
        record = load(&tx, policy)?;
    }
    let anchored = record.anchored(policy, time).is_ok();
    if record.clock != time || matches!(changed, Ok(true)) {
        record.clock = time;
        let payload = serde_json::to_string(&record).map_err(|_| STORAGE)?;
        let count = tx
            .execute("UPDATE profile_v1 SET state=?1 WHERE id=1", [payload])
            .map_err(|_| STORAGE)?;
        require(count == 1, "missing profile journal")?;
    }
    tx.commit().map_err(|_| STORAGE)?;
    changed?;
    Ok(Reply {
        head: record.head,
        accepted_at: record.accepted_at,
        anchored,
        state: record.state,
    })
}

pub(super) fn read<T>(
    fence: &mut Fence,
    check: impl Fn(&State, &Policy, i64, i64) -> Result<T>,
) -> Result<T> {
    let policy = &fence.policy;
    let tx = fence.db.transaction().map_err(|_| STORAGE)?;
    let record = load(&tx, policy)?;
    let time = tick(&mut fence.clock, &record.head.policy_digest, now)?;
    require(time > 0 && time >= record.clock, "profile clock regressed")?;
    let until = record.anchored(policy, time)?;
    let checked = check(&record.state, policy, time, until)?;
    tx.commit().map_err(|_| STORAGE)?;
    let finished = now();
    require(
        finished >= time && finished < until,
        "profile checkpoint expired during validation",
    )?;
    if finished != time {
        return check(&record.state, policy, finished, until);
    }
    Ok(checked)
}
