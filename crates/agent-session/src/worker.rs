//! The action worker: one task per session runs one action at a time.
//!
//! An action holds the tree's admission while it runs, records how it ended,
//! attempts its closing save, and then starts the next waiting action.
//! A failed save leaves the checkpoint dirty. Idle is not a save receipt.

use std::rc::{Rc, Weak};

use jush_provider_common::Ahead;
use tokio::sync::Notify;
use tracing::Instrument as _;

use super::{
    ActionEnd, ActionReply, ErrorReport, SessionEvent, SessionShared, Settle, TurnError, ahead,
    cancel::TurnCancel,
    compaction,
    core::{ActionKind, Conclusion, SessionCore, StartedAction},
    editing, persist, turn::opening,
};

/// Delivers the events a turn's end held when the action ends, on every
/// path out of it.
struct ReleaseEvents<'a>(&'a SessionShared);

impl Drop for ReleaseEvents<'_> {
    fn drop(&mut self) {
        self.0.release_events();
    }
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
            if s.recheck_held_replies().await { continue }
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
    let result = match s.conclude(&cancel, body).await {
        Conclusion::Shutdown(end) => {
            cancel.acknowledge(s, false);
            if let Some(reply) = reply {
                let _ = reply.send(Ok(end));
            }
            return;
        }
        Conclusion::RejectedEdit => {
            cancel.acknowledge(s, s.read(|core| core.can_abort_again()));
            s.update(|core| core.end_action());
            if let Some(reply) = reply {
                let _ = reply.send(Ok(ActionEnd::Dropped));
            }
            drop(lease);
            s.update(|core| core.start_next());
            return;
        }
        Conclusion::Turn(result) => result,
    };
    if matches!(result, Ok(ActionEnd::Aborted)) {
        // A stop is answered once its record reached clients, and the
        // answer may go before the closing save ends.
        s.release_events();
    }
    cancel.acknowledge(s, s.read(|core| core.can_abort_again()));
    s.update(|core| core.end_action());
    // The closing save records the session idle, so a checkpoint that says
    // an action was running is one the process died in. Stop doesn't wait
    // for this save or for anyone who needs to read the saved answer.
    let result = match (result, persist::flush(s).await) {
        (result, Ok(())) => result,
        (Ok(ActionEnd::Completed), Err(error)) => {
            let report = ErrorReport::from(error);
            s.emit(SessionEvent::Error { report: report.clone() });
            Err(Box::new(report))
        }
        (result, Err(error)) => {
            s.emit(SessionEvent::Error { report: error.into() });
            result
        }
    };
    // Clients see the usage the action left before the phase goes idle. A
    // stopped action's token is cancelled, so the estimate reads with one
    // nothing stops.
    compaction::report_context_usage(s, &TurnCancel::new()).await;
    if let Err(report) = &result {
        s.emit(SessionEvent::ActionFailed { report: report.as_ref().clone() });
    }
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

async fn execute(
    s: &Rc<SessionShared>,
    kind: &ActionKind,
    cancel: &TurnCancel,
) -> Result<(), TurnError> {
    match kind {
        ActionKind::Send { content, comments, prompt } => {
            opening::send(s, cancel, content, comments, prompt).await
        }
        ActionKind::GoOn { error, .. } => opening::continue_taken(s, cancel, error).await,
        ActionKind::Continue | ActionKind::OpenReply => opening::continue_queued(s, cancel).await,
        ActionKind::Retry => opening::retry(s, cancel).await,
        ActionKind::Resume(why) => opening::resume(s, cancel, why).await,
        ActionKind::Edit => opening::edit(s, cancel).await,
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
                Err(TurnError::Failed(..)) if *idle => Ok(()),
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
    cancel.acknowledge(s, s.read(|core| core.can_abort_again()));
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
        (Err(TurnError::Failed(report, _)), _) => Err(report),
    };
    if let Some(reply) = reply {
        // A caller that dropped its handle wants no answer.
        let _ = reply.send(result);
    }
}
