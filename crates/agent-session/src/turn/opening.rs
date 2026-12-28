//! The worker can ask for a turn, not a first request. Each entry owns
//! the order in which its input becomes part of the history and the
//! runtime admits the work. Checking the queue before a request can't
//! establish either fact for input already in the history.

use std::rc::Rc;

use jush_agent_transcript::{opens_input_turn, resume_point, resume_point_within, rewind, turn_of, unwind};
use jush_conversation_lane_protocol::AgentCode;
use jush_provider_common::ErrorCode;
use jush_shared_types::{Block, MessageComment, TurnId, UserContentBlock};

use super::Turn;
use crate::{
    SessionShared, TurnError, TurnSource, cancel::TurnCancel,
    core::{Prompt, SessionCore}, editing, persist, window,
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
    run_opened(turn).await
}

async fn run_opened(turn: Turn<'_>) -> Result<(), TurnError> {
    super::apply_switch(turn.session, turn.cancel).await?;
    super::run_turn(turn, true).await
}

/// Finishes an unfinished turn.
///
/// It unwinds the turn to its resume point, keeping the compactions after it,
/// marks the stop it continues as resumed, appends a `resume` block and infers
/// again. A turn that left nothing but leftovers runs again from its input, as
/// a retry does. A turn a filtered reply ended tells the model so, as one
/// that goes on after a filtered reply does.
pub(crate) async fn resume(
    s: &Rc<SessionShared>,
    cancel: &TurnCancel,
    mut reason: Option<String>,
    source: TurnSource,
) -> Result<(), TurnError> {
    let (point, resumed_turn_started_at) = {
        let _turn = s.persist_gate.acquire().await;
        // The scan may pass the whole window, as one that holds a
        // compaction and leftovers: it goes on before it.
        let point = loop {
            let found = s.read(|core| {
                let blocks = core.transcript.blocks();
                resume_point_within(blocks).or_else(|| (core.transcript.start() == 0).then(|| resume_point(blocks)))
            });
            if let Some(found) = found {
                break found;
            }
            window::reach_further(s).await?;
        };
        // The unwind comes before a pending switch lands: a switch that
        // compacts would move the cut.
        let (kept, filtered, started_at) = s.read(|core| {
            let blocks = core.transcript.blocks();
            let filtered = blocks[point.cut..].iter().any(|block| {
                matches!(block, Block::Error(error) if error.code.as_deref() == Some(ErrorCode::Filtered.as_str()))
            });
            let started_at = blocks[..point.cut]
                .iter()
                .rev()
                .find_map(turn_of)
                .and_then(|resumed_turn| {
                    blocks
                        .iter()
                        .find(|block| turn_of(block) == Some(resumed_turn))
                        .map(Block::created_at)
                });
            (unwind(blocks, point.cut), filtered, started_at)
        });
        persist::commit_rewrite_held(s, kept).await?;
        s.update(SessionCore::reset_audio_eviction);
        if filtered {
            reason.get_or_insert_with(|| super::FILTERED_REASON.to_owned());
        }
        (point, started_at)
    };
    let turn = Turn { session: s, cancel };
    if let Some(id) = point.rerun {
        return rerun(turn, id, source).await;
    }
    let admission = turn.begin_turn(source).await?;
    // A stop that came during the save is recorded after the published
    // rewrite, and no `resume` block without a turn is left.
    cancel.check()?;
    s.update(|core| {
        if let Some(at) = resumed_turn_started_at {
            core.latch_turn_started_at(at);
        }
        core.mark_abort_resumed();
    });
    super::apply_switch(s, cancel).await?;
    s.update(|core| core.push_resume(reason));
    if admission.needs_opening_save() {
        persist::save_input(s, cancel).await?;
    }
    super::run_turn(turn, true).await
}
