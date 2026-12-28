//! The action worker: one task per session runs one action at a time.
//!
//! An action holds the tree's admission while it runs, records how it ended,
//! attempts its closing save, and then starts the next waiting action.
//! A failed save leaves the checkpoint dirty. Idle is not a save receipt.

use std::rc::{Rc, Weak};

use jush_agent_transcript::{opens_input_turn, resume_point, resume_point_within, rewind, turn_of, unwind};
use jush_provider_common::{Ahead, ErrorCode};
use jush_shared_types::{Block, TurnId};
use tokio::sync::Notify;
use tracing::Instrument as _;

use jush_conversation_lane_protocol::AgentCode;

use super::{
    ActionReply,
    ActionEnd, ErrorReport, SessionEvent, SessionShared, Settle, TurnError, ahead,
    cancel::{CancelReason, TurnCancel},
    compaction,
    core::{ActionKind, SessionCore, StartedAction},
    editing::{self, EditError},
    persist, turn, window,
};

/// Delivers the events a turn's end held when the action ends, on every
/// path out of it.
struct ReleaseEvents<'a>(&'a SessionShared);

impl Drop for ReleaseEvents<'_> {
    fn drop(&mut self) {
        self.0.release_events();
    }
}

/// How an action's body ended.
enum Outcome {
    Completed,
    Aborted,
    Failed(ErrorReport),
}

/// The worker: waits for an action to start, runs every action that starts
/// until the session settles, and ends once the session is closed. It holds
/// the session only while an action runs.
pub(crate) async fn run(session: Weak<SessionShared>, work: Rc<Notify>) {
    loop {
        work.notified().await;
        let Some(s) = session.upgrade() else {
            return;
        };
        loop {
            while let Some(started) = s.update(|core| core.take_started()) {
                // The action's lines carry its turn, and no other.
                let span = tracing::info_span!(parent: &s.span, "turn", turn = %s.read(SessionCore::turn));
                run_action(&s, started).instrument(span).await;
            }
            // Idle now: what was asked to ready ahead is readied, unless an
            // action starts first.
            let Some(ahead) = s.update(SessionCore::take_ahead) else {
                break;
            };
            ahead::prepare(&s, ahead).await;
        }
        if s.read(|core| core.settle()) == Settle::Closed {
            return;
        }
    }
}

async fn run_action(s: &Rc<SessionShared>, started: StartedAction) {
    let StartedAction { kind, cancel, reply } = started;
    // What the turn's end held reaches clients with the action's end, the
    // phase it leaves included, however the action ends.
    let _end = ReleaseEvents(s);
    // A turn uses the conversation, or stops, fails or changes its model
    // before any answer could report again: the idle compaction the last
    // answer set is no longer due. A compaction reports when it ends.
    if !matches!(kind.as_ref(), ActionKind::Compact { .. }) {
        s.emit(SessionEvent::IdleCompactionDue { due: None });
    }
    let lease = cancel.guard(s.runtime.enter_action()).await;
    let body = match &lease {
        Ok(_) => execute(s, &kind, &cancel).await,
        Err(_) => Err(TurnError::Cancelled),
    };
    if matches!(kind.as_ref(), ActionKind::Switch { .. }) {
        end_switch(s, &cancel, body, reply).await;
        drop(lease);
        s.update(|core| core.start_next());
        return;
    }
    // A stop that came in while the body finished its last step still stops
    // it: no action completes after its abort.
    let body = if matches!(body, Err(TurnError::Failed(_))) {
        check_replies(s, &cancel).await.and(body)
    } else { body.and_then(|()| cancel.check()) };
    if matches!(body, Err(TurnError::Cancelled)) && cancel.reason() == Some(CancelReason::Shutdown)
    {
        // Dispose writes the final checkpoint: it says the turn was running,
        // or it holds the message again when its turn had not begun.
        let interrupted = s.update(SessionCore::shut_down);
        cancel.acknowledge(false);
        if let Some(reply) = reply {
            let end = if interrupted {
                ActionEnd::Aborted
            } else {
                ActionEnd::Detached
            };
            // A caller that dropped its handle wants no answer.
            let _ = reply.send(Ok(end));
        }
        return;
    }
    if s.read(|core| core.preparing_edit()) {
        // A rejected edit changed nothing: it leaves no stop marker and no
        // failure record, and answers through its acceptance.
        let error = match body {
            Err(TurnError::Failed(report)) => EditError::Failed(report),
            Err(TurnError::Cancelled) | Ok(()) => EditError::Stopped,
        };
        s.update(|core| core.reject_edit(error));
        cancel.acknowledge(s.read(|core| core.can_abort_again()));
        s.update(|core| core.end_action());
        if let Some(reply) = reply {
            // A caller that dropped its handle wants no answer.
            let _ = reply.send(Ok(ActionEnd::Dropped));
        }
        drop(lease);
        s.update(|core| core.start_next());
        return;
    }
    let outcome = conclude(s, &cancel, body);
    if matches!(outcome, Outcome::Aborted) {
        // A stop is answered once its record reached clients, and the
        // answer may go before the closing save ends.
        s.release_events();
    }
    cancel.acknowledge(s.read(|core| core.can_abort_again()));
    s.update(|core| core.end_action());
    // The closing save records the session idle, so a checkpoint that says
    // an action was running is one the process died in. Stop doesn't wait
    // for this save or for anyone who needs to read the saved answer.
    let outcome = match (outcome, persist::flush(s).await) {
        (outcome, Ok(())) => outcome,
        (Outcome::Completed, Err(error)) => {
            let report = ErrorReport::from(error);
            s.emit(SessionEvent::Error {
                report: report.clone(),
            });
            Outcome::Failed(report)
        }
        (outcome, Err(error)) => {
            s.emit(SessionEvent::Error {
                report: error.into(),
            });
            outcome
        }
    };
    // Clients see the usage the action left before the phase goes idle. A
    // stopped action's token is cancelled, so the estimate reads with one
    // nothing stops.
    compaction::report_context_usage(s, &TurnCancel::new()).await;
    let result = match outcome {
        Outcome::Completed => Ok(ActionEnd::Completed),
        Outcome::Aborted => Ok(ActionEnd::Aborted),
        Outcome::Failed(report) => {
            s.emit(SessionEvent::ActionFailed {
                report: report.clone(),
            });
            Err(Box::new(report))
        }
    };
    if let Some(reply) = reply {
        // A caller that dropped its handle wants no answer.
        let _ = reply.send(result);
    }
    drop(lease);
    s.update(|core| {
        // Nothing of the action runs any more; its requests have put the
        // runtime back in its slot.
        if let Some(runtime) = core.provider.held_mut() {
            runtime.idle();
        }
        // The action may have changed the history, and the token of a kept
        // process may be about to expire.
        core.ask_ahead(Ahead::Ended);
        core.start_next();
    });
}

/// A stop can commit while a response streams, before the session gets
/// its cancellation. A failed read authorizes neither use nor withdrawal.
pub(super) async fn check_replies(s: &SessionShared, cancel: &TurnCancel) -> Result<(), TurnError> {
    if !s.read(|core| core.inputs.has_scoped_reply()) { return Ok(()) }
    let scope = jush_agent_store::retry_handoff(
        cancel.child_token().cancelled_owned(), || s.runtime.reply_scope(),
        |error| tracing::warn!(event = "wake.check_failed", %error),
    ).await.ok_or(TurnError::Cancelled)?;
    cancel.check()?;
    s.update(|core| core.inputs.retain_replies(&scope));
    Ok(())
}

/// A failed admission normally writes the waiting input into a failed
/// turn. A requested reply must first have a turn of its own. Retry the
/// admission, not the model, without holding the assignment between tries.
async fn begin_reply(s: &SessionShared, cancel: &TurnCancel, asked: jush_agent_store::ReplyAddress) -> Result<bool, TurnError> {
    let turn = s.read(SessionCore::turn);
    let result = jush_agent_store::retry_handoff(cancel.child_token().cancelled_owned(), || async {
        let scope = s.runtime.reply_scope().await?;
        s.update(|core| core.inputs.retain_replies(&scope));
        if !scope.accepts(Some(asked)) { return Ok(false) }
        // Stop can hold the assignment while it waits for this action to
        // acknowledge cancellation. Don't wait for that same assignment.
        let open = s.runtime.begin_turn(turn.clone(), super::TurnSource::Reply(asked));
        let Ok(admitted) = cancel.guard(open).await else { return Ok(false) };
        admitted
    }, |error: &String| tracing::warn!(event = "wake.admission_failed", %turn, %error)).await;
    cancel.check()?;
    Ok(result.unwrap_or(false))
}

pub(super) async fn begin_turn(
    s: &SessionShared, cancel: &TurnCancel, source: super::TurnSource,
) -> Result<bool, TurnError> {
    let turn = s.read(SessionCore::turn);
    cancel.guard(s.runtime.begin_turn(turn, source)).await?
        .map_err(|why| TurnError::refused(AgentCode::AgentEnded, why))
}

async fn execute(
    s: &Rc<SessionShared>,
    kind: &ActionKind,
    cancel: &TurnCancel,
) -> Result<(), TurnError> {
    match kind {
        // The input is written before a recorded switch lands, so a switch
        // that fails or is stopped ends a turn that holds it.
        ActionKind::Send { content, comments, prompt } => {
            let save = begin_turn(s, cancel, prompt.source()).await?;
            let preamble = cancel.guard(s.runtime.preamble()).await?;
            s.update(|core| {
                let turn = core.turn();
                core.push_user(turn, content.clone(), comments.clone(), preamble, prompt.schedule());
            });
            if save || matches!(prompt, super::core::Prompt::Schedule(_)) {
                persist::save_input(s, cancel).await?;
            }
            turn::apply_switch(s, cancel).await?;
            compaction::preflight(s, cancel).await?;
            turn::run(s, cancel).await
        }
        ActionKind::Continue => {
            let Some(source) = s.update(SessionCore::continuation_source) else {
                // What woke it was taken by an earlier action.
                return Ok(());
            };
            if let super::TurnSource::Reply(asked) = source {
                if !begin_reply(s, cancel, asked).await? { return Ok(()) }
            } else {
                begin_turn(s, cancel, source).await?;
            }
            check_replies(s, cancel).await?;
            if !s.update(SessionCore::open_continuation) { return Ok(()) }
            persist::save_input(s, cancel).await?;
            turn::apply_switch(s, cancel).await?;
            compaction::preflight(s, cancel).await?;
            turn::run(s, cancel).await
        }
        ActionKind::Retry => retry(s, cancel).await,
        ActionKind::Resume { reason, source } => resume(s, cancel, reason.clone(), *source).await,
        ActionKind::Edit => editing::run(s, cancel).await,
        ActionKind::Switch { target, to } => editing::switch(s, cancel, target, *to).await,
        ActionKind::Clear => {
            clear(s);
            Ok(())
        }
        ActionKind::Compact { idle } => {
            // The server compared the estimate with the share from which the
            // user may compact before it took the frame; the log repeats it.
            // A usage that cannot be read only leaves it out of the log: the
            // pass reads what it needs itself and reports its own failure.
            let usage = compaction::context_usage(s, cancel).await.ok();
            let estimate = usage.as_ref().map(|usage| usage.tokens);
            let trigger = if *idle {
                compaction::Trigger::Idle { estimate }
            } else {
                compaction::Trigger::UserAction {
                    estimate,
                    compact_from: usage.and_then(|usage| usage.compact_from),
                }
            };
            // What arrives during the pass waits for the scheduler, which
            // opens the next turn with it once the pass ends.
            let pass = compaction::compacting(s, compaction::run_pass(s, cancel, &trigger)).await;
            match pass {
                // Nobody asked for an idle pass, so its failure is the log's
                // alone, which `run_pass` wrote: the cache it would have read
                // has expired by any later try.
                Err(TurnError::Failed(_)) if *idle => Ok(()),
                pass => pass.map(drop),
            }
        }
    }
}

/// Clears the model's context: a `clear` block, from which replay starts.
///
/// The model is asked nothing. The next request takes an account again, as
/// after a compaction, since it writes its prefix anew. Nothing is awaited
/// once the block is written, so no Stop or shutdown comes between it and
/// the action's end: the action's closing save keeps it and reports the
/// usage it leaves.
fn clear(s: &SessionShared) {
    s.update(|core| {
        let model = core.model.clone();
        core.transcript.push_clear(&model);
        core.reset_audio_eviction();
        core.commit();
        core.take_account(None);
        // The media before the clear are no longer replayed.
        core.release_media();
    });
}

/// Discards the last input turn and runs it again from its input: the block
/// that opened it stays, with the turn's steers and every agent message after
/// it.
async fn retry(s: &Rc<SessionShared>, cancel: &TurnCancel) -> Result<(), TurnError> {
    let turn = {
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
    rerun(s, cancel, turn, super::TurnSource::User).await
}

/// Runs `turn` again from its input, which is the history's last turn.
async fn rerun(s: &Rc<SessionShared>, cancel: &TurnCancel, turn: TurnId, source: super::TurnSource) -> Result<(), TurnError> {
    s.update(|core| core.take_over_turn(turn));
    begin_turn(s, cancel, source).await?;
    turn::apply_switch(s, cancel).await?;
    compaction::preflight(s, cancel).await?;
    turn::run(s, cancel).await
}

/// Finishes an unfinished turn.
///
/// It unwinds the turn to its resume point, keeping the compactions after it,
/// marks the stop it continues as resumed, appends a `resume` block and infers
/// again. A turn that left nothing but leftovers runs again from its input, as
/// a retry does. A turn a filtered reply ended tells the model so, as one
/// that goes on after a filtered reply does.
async fn resume(
    s: &Rc<SessionShared>,
    cancel: &TurnCancel,
    mut reason: Option<String>,
    source: super::TurnSource,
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
            reason.get_or_insert_with(|| turn::FILTERED_REASON.to_owned());
        }
        (point, started_at)
    };
    if let Some(turn) = point.rerun {
        return rerun(s, cancel, turn, source).await;
    }
    let save = begin_turn(s, cancel, source).await?;
    // A stop that came during the save is recorded after the published
    // rewrite, and no `resume` block without a turn is left.
    cancel.check()?;
    s.update(|core| {
        if let Some(at) = resumed_turn_started_at {
            core.latch_turn_started_at(at);
        }
        core.mark_abort_resumed();
    });
    turn::apply_switch(s, cancel).await?;
    s.update(|core| core.push_resume(reason));
    if save {
        persist::save_input(s, cancel).await?;
    }
    compaction::preflight(s, cancel).await?;
    turn::run(s, cancel).await
}

/// Ends a switch of versions, unless dispose stopped it.
///
/// A switch that failed or was stopped changed nothing, so it leaves no stop
/// marker and no failure record. One that completed is answered as completed
/// whatever came after its commit. The closing save records the session idle
/// again.
async fn end_switch(
    s: &SessionShared,
    cancel: &TurnCancel,
    body: Result<(), TurnError>,
    reply: Option<ActionReply>,
) {
    cancel.acknowledge(s.read(|core| core.can_abort_again()));
    // The new path's usage reaches clients before the phase goes idle. A
    // stopped switch's token is cancelled, so the estimate reads with one
    // nothing stops.
    if body.is_ok() {
        compaction::report_context_usage(s, &TurnCancel::new()).await;
    }
    s.update(|core| core.end_action());
    let result = match (body, persist::flush(s).await) {
        (Ok(()), _) => Ok(ActionEnd::Completed),
        (Err(TurnError::Cancelled), _) => Ok(ActionEnd::Dropped),
        (Err(TurnError::Failed(report)), _) => Err(report),
    };
    if let Some(reply) = reply {
        // A caller that dropped its handle wants no answer.
        let _ = reply.send(result);
    }
}

fn conclude(s: &SessionShared, cancel: &TurnCancel, body: Result<(), TurnError>) -> Outcome {
    match body {
        Ok(()) => {
            s.read(|core| core.log_turn_ended("answered", None));
            Outcome::Completed
        }
        Err(TurnError::Cancelled) => {
            let reason = cancel
                .reason()
                .expect("a stopped action's token was cancelled with its reason");
            s.update(|core| core.record_stop(reason));
            s.read(|core| core.log_turn_ended("stopped", None));
            Outcome::Aborted
        }
        Err(TurnError::Failed(report)) => {
            s.update(|core| core.fail(&report));
            s.read(|core| core.log_turn_ended("failed", report.code.as_deref()));
            Outcome::Failed(*report)
        }
    }
}
