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
use jush_shared_types::{Block, CommandId, SessionPhase, TurnId};
use tokio::sync::Notify;

use super::{SessionEvent, SessionShared, TurnError, cancel::TurnCancel};

/// The stop and its session stay together across the wait for a member's
/// coordinator, even if another session opens under the same name.
pub struct StopSave {
    pub(super) session: Rc<SessionShared>,
    pub(super) position: u64,
}

impl StopSave {
    /// Joins the save order only if the stop still needs a checkpoint.
    pub async fn confirm(self) -> Result<(), StoreError> {
        if self.session.read(|core| core.persist.saved_stops >= self.position) {
            return Ok(());
        }
        request(&self.session, Some(self.position)).await
    }
}

/// Whether a save is due and which rows it writes.
#[derive(Debug)]
pub(crate) struct PersistMarks {
    pub(crate) dirty: bool,
    pub(crate) rows: DirtyRows,
    pub(crate) withdrawn_schedules: Vec<TurnId>,
    pub(crate) command_kinds: Vec<(CommandId, bool)>,
    /// The phase the last save the session prepared records.
    pub(crate) recorded: SessionPhase,
    /// Stops recorded here and in the last successful checkpoint. Neither
    /// the transcript revision nor the queue alone covers both kinds.
    stops: u64,
    saved_stops: u64,
}

impl Default for PersistMarks {
    fn default() -> Self {
        Self {
            dirty: false,
            rows: DirtyRows::default(),
            withdrawn_schedules: Vec::new(),
            command_kinds: Vec::new(),
            recorded: SessionPhase::Idle,
            stops: 0,
            saved_stops: 0,
        }
    }
}

impl PersistMarks {
    pub(super) fn stopped(&mut self) -> u64 {
        self.stops += 1;
        self.stops
    }
}

/// The caller holds the save order through the result, including putting
/// back the rows if the store refused them.
struct Save {
    update: CheckpointUpdate,
    rows: Option<DirtyRows>,
    stops: u64,
}

fn prepare(s: &SessionShared) -> Option<Save> {
    s.update(|core| {
        let stops = core.persist.stops;
        let Some((update, rows)) = core.prepare_checkpoint() else {
            core.persist.saved_stops = stops;
            core.release_settled();
            return None;
        };
        Some(Save { update, rows, stops })
    })
}

async fn write(s: &SessionShared, Save { update, rows, stops }: Save) -> Result<(), StoreError> {
    let sent = update.withdrawn_schedules.len();
    let kinds = update.command_kinds.len();
    let saved = s.store.save(update).await;
    match &saved {
        Ok(()) => s.update(|core| {
            core.persist.saved_stops = stops;
            core.persist.withdrawn_schedules.drain(..sent);
            core.persist.command_kinds.drain(..kinds);
            core.release_settled();
        }),
        Err(_) => {
            if let Some(rows) = rows { s.update(|core| core.restore_marks(rows)) }
        }
    }
    saved
}

/// An outside request can give up its place in line, but not abandon a
/// prepared checkpoint. The final save waits on the same permit.
pub(super) async fn request(s: &Rc<SessionShared>, stop: Option<u64>) -> Result<(), StoreError> {
    let turn = s.persist_gate.acquire().await;
    if stop.is_some_and(|position| s.read(|core| core.persist.saved_stops >= position)) {
        return Ok(());
    }
    if s.persister.borrow().is_none() {
        return Err(StoreError::Failed(super::AdmissionError::Closed.to_string()));
    }
    let Some(save) = prepare(s) else { return Ok(()) };
    let session = s.clone();
    tokio::task::spawn_local(async move {
        let _turn = turn;
        write(&session, save).await
    }).await.expect("the session's save runs to completion")
}

/// A save by the session itself. The worker stops before the final save,
/// which takes the persister out of service under the same order.
pub(super) async fn flush(s: &SessionShared) -> Result<(), StoreError> {
    let _turn = s.persist_gate.acquire().await;
    write_if_dirty(s).await
}

pub(super) async fn write_if_dirty(s: &SessionShared) -> Result<(), StoreError> {
    let Some(save) = prepare(s) else { return Ok(()) };
    write(s, save).await
}

/// Only retry the input save, never a request or a tool. Failing the action
/// here would leave a received message after the last answer without any
/// action to process it. Even while waiting for the save order, the last
/// checkpoint can still list this input as queued. Stop can interrupt the
/// wait between attempts, not the attempt itself.
pub(super) async fn save_input(s: &SessionShared, cancel: &TurnCancel) -> Result<(), TurnError> {
    save_opening(s, cancel, || flush(s)).await
}

/// An admitted member's first save can also be a history rewrite. Each
/// attempt joins the save order anew, so backoff never holds the order.
pub(super) async fn save_opening<T, F: Future<Output = Result<T, StoreError>>>(
    s: &SessionShared, cancel: &TurnCancel, attempt: impl FnMut() -> F,
) -> Result<T, TurnError> {
    let saved = jush_agent_store::retry_handoff(cancel.child_token().cancelled_owned(), attempt, |error| {
        tracing::warn!(event = "input.save_failed", %error, "the turn waits for its input to be saved");
        s.emit(SessionEvent::Error { report: error.clone().into() });
    }).await;
    cancel.check()?;
    saved.ok_or(TurnError::Cancelled)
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
    // A final stop can leave nothing to unwind. Until admission there is
    // no new turn to record as running, and no replacement to publish.
    if s.read(|core| core.transcript.blocks() == blocks) {
        return Ok(());
    }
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
