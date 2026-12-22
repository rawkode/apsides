//! Shared command handling for isolated durable lanes. The constructor never
//! falls back to creating a new lane after an open or verification error.
use super::document;
use crate::{
    Result,
    cli::fleet::{Lane, Store},
    report,
};
use fleet::{fence, inbox, waves};
use serde::{Serialize, de::DeserializeOwned};
use std::path::Path;

fn run<P, C, L, R>(
    lane: &Lane,
    status: C,
    create: fn(&Path, P) -> fleet::Result<L>,
    open: fn(&Path, P) -> fleet::Result<L>,
    execute: fn(&mut L, C) -> fleet::Result<R>,
) -> Result<()>
where
    P: DeserializeOwned + Serialize,
    C: DeserializeOwned + Serialize,
    R: Serialize,
{
    let policy = document(&lane.store.policy, "protected journal policy")?;
    let operation = lane
        .command
        .as_ref()
        .map(|p| document(p, "journal command"))
        .transpose()?
        .unwrap_or(status);
    let mut journal = if lane.initialize {
        create(&lane.store.database, policy)?
    } else {
        open(&lane.store.database, policy)?
    };
    report::emit(&execute(&mut journal, operation)?)
}

pub(super) fn inbox(lane: &Lane) -> Result<()> {
    use inbox::Inbox;
    run(
        lane,
        inbox::Command::Status,
        Inbox::create,
        Inbox::open,
        Inbox::execute_live,
    )
}
pub(super) fn waves(lane: &Lane) -> Result<()> {
    use waves::Journal;
    run(
        lane,
        waves::Command::Status,
        Journal::create,
        Journal::open,
        Journal::execute_live,
    )
}
pub(super) fn fence(lane: &Lane) -> Result<()> {
    use fence::Fence;
    run(
        lane,
        fence::Command::Status,
        Fence::create,
        Fence::open,
        Fence::execute_live,
    )
}
pub(super) fn proposal(store: &Store) -> Result<()> {
    let policy = document(&store.policy, "delivery policy")?;
    report::emit(&waves::Journal::open(&store.database, policy)?.proposal()?)
}
pub(super) fn audit(store: &Store) -> Result<()> {
    let policy = document(&store.policy, "delivery policy")?;
    let mut book = waves::Journal::open(&store.database, policy)?;
    let head = book.audit()?;
    let current = book.execute_live(waves::Command::Status)?;
    if !current.anchored || current.head != head {
        return Err("history replayed but the independent audit checkpoint does not match".into());
    }
    report::emit(&serde_json::json!({"head":head,"anchored":true,"replayed":true}))
}
