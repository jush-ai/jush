//! The worker can ask for a turn, not a first request. Each entry owns
//! the order in which its input becomes part of the history and the
//! runtime admits the work. Checking the queue before a request can't
//! establish either fact for input already in the history.

use std::rc::Rc;

use jush_agent_store::StoreError;
use jush_agent_transcript::{ResumePoint, opens_input_turn, resume_point, resume_point_within, rewind, turn_of, unwind};
use jush_conversation_lane_protocol::AgentCode;
use jush_provider_common::ErrorCode;
use jush_shared_types::{Block, BlockId, MessageComment, Timestamp, TurnId, UserContentBlock};

use super::Turn;
use crate::{
    SessionShared, TurnAdmission, TurnError, TurnSource, cancel::TurnCancel,
    core::{Prompt, Resume, SessionCore}, editing, persist, window,
};

pub(crate) async fn send(
    s: &Rc<SessionShared>,
    cancel: &TurnCancel,
    content: &[UserContentBlock],
    comments: &[MessageComment],
    prompt: &Prompt,
) -> Result<(), TurnError> {
    let turn = Turn { session: s, cancel };
    turn.open_message(content, comments, prompt).await?;
    run_opened(turn).await
}

pub(crate) async fn continue_queued(s: &Rc<SessionShared>, cancel: &TurnCancel) -> Result<(), TurnError> {
    let turn = Turn { session: s, cancel };
    if !turn.open_continuation().await? {
        return Ok(());
    }
    run_opened(turn).await
}

/// Input taken during the failure is already in the transcript. Keep the
/// turn and the original address; a refused admission starts nothing.
pub(crate) async fn continue_taken(
    s: &Rc<SessionShared>, cancel: &TurnCancel, error: &BlockId,
) -> Result<(), TurnError> {
    let turn = Turn { session: s, cancel };
    if turn.open_after_failure(error).await?.is_none() { return Ok(()) }
    s.update(SessionCore::continue_turn);
    persist::save_input(s, cancel).await?;
    run_opened(turn).await
}

pub(crate) async fn edit(s: &Rc<SessionShared>, cancel: &TurnCancel) -> Result<(), TurnError> {
    let turn = Turn { session: s, cancel };
    editing::replace(&turn).await?;
    turn.begin_turn(TurnSource::User).await?;
    // The replacement's first request lands no switch, so its facts are
    // brought up to date here, before its preflight reads them.
    super::refresh_facts(s, cancel).await?;
    super::run_turn(turn, false).await
}

/// Discards the last input turn and runs it again from its input: the block
/// that opened it stays, with the turn's steers and every agent message after
/// it.
pub(crate) async fn retry(s: &Rc<SessionShared>, cancel: &TurnCancel) -> Result<(), TurnError> {
    let input = {
        let _turn = s.persist_gate.acquire().await;
        // The input turn may have begun before the window, as when a
        // compaction ran inside it: the window then holds no block that
        // opens it, or only an agent message of a turn that began before.
        // A turn before the last clear is given up, never retried; one after
        // it began after it, since the user clears only while nothing runs.
        let rewind = loop {
            let (found, cleared) = s.read(|core| {
                let blocks = core.transcript.blocks();
                let clear = blocks.iter().rposition(|block| matches!(block, Block::Clear(_)));
                let found = rewind(blocks).filter(|rewind| match clear {
                    Some(clear) => rewind.input > clear,
                    None => core.transcript.start() == 0 || opens_input_turn(&blocks[rewind.input]),
                });
                (found, clear.is_some())
            });
            if let Some(found) = found {
                break found;
            }
            if cleared || !window::reach_further(s).await? {
                return Err(TurnError::refused(AgentCode::NothingToRetry, "There is no input turn to retry"));
            }
        };
        persist::commit_rewrite_held(s, rewind.retained).await?;
        s.update(SessionCore::reset_audio_eviction);
        rewind.turn
    };
    rerun(Turn { session: s, cancel }, input, TurnSource::User).await
}

/// Runs the last turn again after the rewrite committed its input.
async fn rerun(turn: Turn<'_>, id: TurnId, source: TurnSource) -> Result<(), TurnError> {
    turn.session.update(|core| core.take_over_turn(id));
    turn.begin_turn(source).await?;
    turn.session.update(SessionCore::continue_turn);
    run_opened(turn).await
}

async fn run_opened(turn: Turn<'_>) -> Result<(), TurnError> {
    super::apply_switch(turn.session, turn.cancel).await?;
    super::run_turn(turn, true).await
}

/// The scan can pass the whole window, for example a compaction and
/// leftovers. The caller holds the session's save order while reading.
async fn find_resume_point(s: &SessionShared) -> Result<ResumePoint, StoreError> {
    loop {
        let found = s.read(|core| {
            let blocks = core.transcript.blocks();
            resume_point_within(blocks).or_else(|| (core.transcript.start() == 0).then(|| resume_point(blocks)))
        });
        if let Some(found) = found { return Ok(found) }
        window::reach_further(s).await?;
    }
}

struct Unwound {
    filtered: bool,
    started_at: Option<Timestamp>,
    stop: Option<BlockId>,
}

async fn unwind_held(s: &SessionShared, cut: usize) -> Result<Unwound, StoreError> {
    // The unwind comes before a pending switch lands: a switch that
    // compacts would move the cut.
    let (kept, filtered, started_at, stop) = s.read(|core| {
        let blocks = core.transcript.blocks();
        let filtered = blocks[cut..].iter().any(|block| {
            matches!(block, Block::Error(error) if error.code.as_deref() == Some(ErrorCode::Filtered.as_str()))
        });
        let started_at = blocks[..cut]
            .iter()
            .rev()
            .find_map(turn_of)
            .and_then(|resumed_turn| {
                blocks
                    .iter()
                    .find(|block| turn_of(block) == Some(resumed_turn))
                    .map(Block::created_at)
            });
        let stop = match cut.checked_sub(1).map(|at| &blocks[at]) {
            Some(Block::Abort(abort)) => Some(abort.id.clone()),
            _ => None,
        };
        (unwind(blocks, cut), filtered, started_at, stop)
    });
    persist::commit_rewrite_held(s, kept).await?;
    s.update(SessionCore::reset_audio_eviction);
    Ok(Unwound { filtered, started_at, stop })
}

/// A turn that left nothing but leftovers runs again from its input. For
/// any other turn, append a resume block before asking the model again.
pub(crate) async fn resume(s: &Rc<SessionShared>, cancel: &TurnCancel, why: &Resume) -> Result<(), TurnError> {
    let turn = Turn { session: s, cancel };
    let (source, reason) = match why {
        Resume::User(reason) => (TurnSource::User, reason.clone()),
        Resume::AfterRestart(reason) => (TurnSource::Continuation, Some(reason.clone())),
        Resume::AtRetry(error) => return timed_resume(turn, error).await,
    };
    let (rerun_id, saved) = {
        let _order = s.persist_gate.acquire().await;
        let point = find_resume_point(s).await?;
        (point.rerun, unwind_held(s, point.cut).await?)
    };
    if let Some(id) = rerun_id { return rerun(turn, id, source).await }
    let admission = turn.begin_turn(source).await?;
    continue_unwound(turn, admission, saved, reason).await
}

/// A timer has no authority to remove an error. Ask for the turn that
/// will actually run, without holding the save order across admission.
async fn timed_resume(turn: Turn<'_>, error: &BlockId) -> Result<(), TurnError> {
    let (s, cancel) = turn.parts();
    let rerun = {
        let _order = s.persist_gate.acquire().await;
        find_resume_point(s).await?.rerun
    };
    if let Some(id) = &rerun {
        s.update(|core| core.take_over_turn(id.clone()));
    }
    let Some(admission) = turn.open_after_failure(error).await? else { return Ok(()) };
    let write = || async {
        let _order = s.persist_gate.acquire().await;
        // A save during admission or backoff can release an earlier part
        // of the window. Never reuse an index from a previous read.
        let point = find_resume_point(s).await?;
        if cancel.is_cancelled() || point.rerun != rerun { return Ok(None) }
        unwind_held(s, point.cut).await.map(Some)
    };
    let saved = if admission.needs_opening_save() {
        persist::save_opening(s, cancel, write).await?
    } else {
        write().await?
    };
    let Some(saved) = saved else {
        cancel.check()?;
        return Err(TurnError::refused(AgentCode::AgentEnded, "The unfinished turn changed"));
    };
    if rerun.is_some() { return run_opened(turn).await }
    continue_unwound(turn, admission, saved, None).await
}

async fn continue_unwound(
    turn: Turn<'_>, admission: TurnAdmission, saved: Unwound, mut reason: Option<String>,
) -> Result<(), TurnError> {
    let (s, cancel) = turn.parts();
    if saved.filtered {
        reason.get_or_insert_with(|| super::FILTERED_REASON.to_owned());
    }
    // A stop that came during the save is recorded after the published
    // rewrite, and no `resume` block without a turn is left.
    cancel.check()?;
    s.update(|core| {
        core.continue_turn();
        if let Some(at) = saved.started_at {
            core.latch_turn_started_at(at);
        }
        if let Some(stop) = &saved.stop { core.mark_abort_resumed(stop); }
    });
    super::apply_switch(s, cancel).await?;
    s.update(|core| core.push_resume(reason));
    if admission.needs_opening_save() {
        persist::save_input(s, cancel).await?;
    }
    super::run_turn(turn, true).await
}
