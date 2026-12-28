//! Saving a session's checkpoint: only what changed, one save at a time.
//!
//! A save runs one second after the first unsaved change, or at once where the
//! session must not lose it. A save that started always finishes, and a failed
//! one leaves its rows to the next. The worker and the persister finish
//! their own saves. A caller outside the session can leave at any time,
//! so the session takes over its write before it yields.
//!
//! Saves, history rewrites and edit commits run in the order they were
//! requested. A running turn never holds that order while it waits for a
//! provider, a tool or a context source, so its scheduled saves commit
//! meanwhile.
//!
//! A save is due when the transcript, the edit receipts, the queue, the waiting
//! agent messages or the model selection changed. The phase alone never makes
//! one due.
//!
//! A save is made at once:
//!
//! - before tools are dispatched;
//! - after a `context` block;
//! - when an action ends;
//! - when an agent message is admitted or written, or a command report is written;
//! - on a history rewrite or an edit commit;
//! - on dispose.
//!
//! The save at the end of an action records the phase idle, so a checkpoint
//! that says an action was running is one the process died in.
//!
//! Failed saves:
//!
//! - A scheduled save that fails is reported as an `error` event and its rows
//!   go with the next change.
//! - The failed save at an action's end fails the action.
//!
//! A history rewrite is saved before it is published. A save stores no blob:
//! media are references whose blobs were stored when the medium entered.

use std::{
    rc::{Rc, Weak},
    time::Duration,
};

use jush_agent_store::{CheckpointUpdate, StoreError};
use jush_agent_transcript::DirtyRows;
use jush_shared_types::{Block, SessionPhase, TurnId};
use tokio::sync::Notify;

use super::{SessionEvent, SessionShared, TurnError, cancel::TurnCancel};

/// Whether a save is due and which rows it writes.
#[derive(Debug)]
pub(crate) struct PersistMarks {
    pub(crate) dirty: bool,
    pub(crate) rows: DirtyRows,
    pub(crate) withdrawn_schedules: Vec<TurnId>,
    /// The phase the last save the session prepared records.
    pub(crate) recorded: SessionPhase,
}

impl Default for PersistMarks {
    fn default() -> Self {
        Self {
            dirty: false,
            rows: DirtyRows::default(),
            withdrawn_schedules: Vec::new(),
            recorded: SessionPhase::Idle,
        }
    }
}

/// The caller holds the save order through the result, including putting
/// back the rows if the store refused them.
fn prepare(s: &SessionShared) -> Option<(CheckpointUpdate, DirtyRows)> {
    let pending = s.update(|core| core.prepare_checkpoint());
    if pending.is_none() {
        s.update(|core| core.release_settled());
    }
    pending
}

async fn write(s: &SessionShared, update: CheckpointUpdate, rows: DirtyRows) -> Result<(), StoreError> {
    let sent = update.withdrawn_schedules.len();
    let saved = s.store.save(update).await;
    match &saved {
        Ok(()) => s.update(|core| {
            core.persist.withdrawn_schedules.drain(..sent);
            core.release_settled();
        }),
        Err(_) => s.update(|core| core.restore_marks(rows)),
    }
    saved
}

/// An outside request can give up its place in line, but not abandon a
/// prepared checkpoint. The final save waits on the same permit.
pub(super) async fn request(s: &Rc<SessionShared>) -> Result<(), StoreError> {
    let turn = s.persist_gate.acquire().await;
    if s.persister.borrow().is_none() {
        return Err(StoreError::Failed(super::AdmissionError::Closed.to_string()));
    }
    let Some((update, rows)) = prepare(s) else { return Ok(()) };
    let session = s.clone();
    tokio::task::spawn_local(async move {
        let _turn = turn;
        write(&session, update, rows).await
    }).await.expect("the session's save runs to completion")
}

/// A save by the session itself. The worker stops before the final save,
/// which takes the persister out of service under the same order.
pub(super) async fn flush(s: &SessionShared) -> Result<(), StoreError> {
    let _turn = s.persist_gate.acquire().await;
    write_if_dirty(s).await
}

pub(super) async fn write_if_dirty(s: &SessionShared) -> Result<(), StoreError> {
    let Some((update, rows)) = prepare(s) else { return Ok(()) };
    write(s, update, rows).await
}

/// Only retry the input save, never a request or a tool. Failing the action
/// here would leave a received message after the last answer without any
/// action to process it. Even while waiting for the save order, the last
/// checkpoint can still list this input as queued. Stop can interrupt the
/// wait between attempts, not the attempt itself.
pub(super) async fn save_input(s: &SessionShared, cancel: &TurnCancel) -> Result<(), TurnError> {
    jush_agent_store::retry_handoff(cancel.child_token().cancelled_owned(), || flush(s), |error| {
        tracing::warn!(event = "input.save_failed", %error, "the turn waits for its input to be saved");
        s.emit(SessionEvent::Error { report: error.clone().into() });
    }).await;
    cancel.check()
}

/// Commits a history rewrite of the session's own, a retry, an unwind or a
/// dropped attempt.
///
/// In the session's save order, the store commits the new branch, which stands
/// in for what it replaces and leaves it stored, and only then does the session
/// adopt it and publish one `replace` patch. A failed save changes nothing.
pub(crate) async fn commit_rewrite(
    s: &SessionShared,
    blocks: Vec<Block>,
) -> Result<(), StoreError> {
    let _turn = s.persist_gate.acquire().await;
    commit_rewrite_held(s, blocks).await
}

/// [`commit_rewrite`] of `blocks`, the path from the window's start on,
/// for a caller that holds the session's save order.
pub(crate) async fn commit_rewrite_held(
    s: &SessionShared,
    blocks: Vec<Block>,
) -> Result<(), StoreError> {
    let update = s.read(|core| core.rewrite_update(&blocks, false));
    s.store.save(update).await?;
    s.update(|core| core.adopt_rewrite(blocks, false));
    Ok(())
}

/// The persister: one second after the first unsaved change, it saves. A
/// failed save is reported, and its rows wait for the next change.
pub(crate) async fn run(session: Weak<SessionShared>, wake: Rc<Notify>, interval: Duration) {
    loop {
        wake.notified().await;
        tokio::time::sleep(interval).await;
        let Some(s) = session.upgrade() else {
            return;
        };
        if let Err(error) = flush(&s).await {
            s.emit(SessionEvent::Error {
                report: error.into(),
            });
        }
    }
}
