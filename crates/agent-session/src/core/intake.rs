//! The points where a session consumes input, including the last one when
//! an action ends. A queued reply can lose its assignment during admission.
//! Check it after the last wait, then take it here instead of handing a
//! checked batch to a caller that might wait again.

use jush_agent_store::{ReplyAddress, ReplyScope, retry_handoff};
use jush_conversation_lane_protocol::AgentCode;
use jush_shared_types::{BlockId, MessageComment, TurnId, UserContentBlock};
use tokio_util::sync::CancellationToken;

use super::{ActionKind, Activity, Prompt, SessionCore, Written};
use crate::{
    ActionEnd, ActionResult, SessionShared, TurnAdmission, TurnError, TurnSource,
    cancel::{CancelReason, TurnCancel}, editing::EditError, input::Take, persist, turn::Turn,
};

pub(crate) enum InputBoundary {
    BeforeRequest,
    AfterStream,
    AfterStep,
    Yield,
}

/// Only a turn end needs the worker's closing save. A rejected edit changed
/// nothing. Disposal saves an interrupted turn or puts its message back.
pub(crate) enum Conclusion {
    Shutdown(ActionEnd),
    RejectedEdit,
    Turn(ActionResult),
}

impl TurnAdmission {
    pub(crate) fn needs_opening_save(self) -> bool {
        match self {
            Self::Local => false,
            Self::Assignment(_) => true,
        }
    }
}

impl Turn<'_> {
    /// Write the opening before a model switch. If the switch fails or is
    /// stopped, the turn that ends must already contain the message.
    pub(crate) async fn open_message(
        &self,
        content: &[UserContentBlock],
        comments: &[MessageComment],
        prompt: &Prompt,
    ) -> Result<(), TurnError> {
        let (s, cancel) = self.parts();
        let admission = self.begin_turn(prompt.source()).await?;
        let preamble = cancel.guard(s.runtime.preamble()).await?;
        let schedule = prompt.schedule();
        let save = admission.needs_opening_save() || schedule.is_some();
        s.update(|core| {
            core.push_user(core.turn(), content.to_vec(), comments.to_vec(), preamble, schedule);
        });
        if save {
            persist::save_input(s, cancel).await?;
        }
        Ok(())
    }

    /// False if the input that woke the worker no longer opens a turn.
    pub(crate) async fn open_continuation(&self) -> Result<bool, TurnError> {
        let (s, cancel) = self.parts();
        let Some(source) = s.update(SessionCore::continuation_source) else { return Ok(false) };
        if let TurnSource::Reply(asked) = source {
            if !s.begin_reply(cancel, asked).await? { return Ok(false) }
        } else {
            self.begin_turn(source).await?;
        }
        s.take_checked(cancel, |core| {
            if matches!(source, TurnSource::Reply(_)) && core.inputs.opening().is_none() {
                return Written::Nothing;
            }
            core.open_continuation()
        }).await
    }

    pub(crate) async fn take_input(&self, at: InputBoundary) -> Result<(), TurnError> {
        let (s, cancel) = self.parts();
        s.take_checked(cancel, |core| match at {
            InputBoundary::BeforeRequest => core.write_inputs(Take::Everything, "before_request"),
            InputBoundary::AfterStream => core.write_inputs(Take::AgentMessages, "after_stream"),
            InputBoundary::AfterStep => core.write_inputs(Take::AllButSteers, "after_step"),
            InputBoundary::Yield => core.write_inputs(Take::AllButSteers, "yield"),
        }).await?;
        Ok(())
    }

    /// A refused timer owns no input. Don't record another failure or
    /// consume messages that arrived while checking the assignment.
    pub(crate) async fn open_after_failure(&self, error: &BlockId) -> Result<Option<TurnAdmission>, TurnError> {
        let (s, cancel) = self.parts();
        let Some((input, address)) = s.read(|core| {
            if &core.transcript.turn_failure()?.id != error { return None }
            let Activity::Running(run) = &core.activity else { return None };
            let address = core.assignment_progress.as_ref().filter(|saved| saved.end() == Some(error)).map(|saved| saved.address);
            let input = match run.kind.as_ref() {
                ActionKind::GoOn { input, .. } if address.is_some() => input,
                _ => &run.turn,
            };
            Some((input.clone(), address))
        }) else { return Ok(None) };
        match cancel.guard(s.admit_turn(input.clone(), TurnSource::AfterFailure(address))).await? {
            Ok(admission) => Ok(Some(admission)),
            Err(error) => {
                tracing::warn!(event = "turn.resume_refused", %input, %error);
                Ok(None)
            }
        }
    }

    pub(crate) async fn begin_turn(&self, source: TurnSource) -> Result<TurnAdmission, TurnError> {
        let (s, cancel) = self.parts();
        let turn = s.read(SessionCore::turn);
        cancel.guard(s.admit_turn(turn, source)).await?
            .map_err(|why| TurnError::refused(AgentCode::AgentEnded, why))
    }
}

impl SessionShared {
    /// Save the address from the admission itself. A later read could
    /// already describe the next assignment, even within the same round.
    async fn admit_turn(&self, turn: TurnId, source: TurnSource) -> Result<TurnAdmission, String> {
        let admission = self.runtime.begin_turn(turn, source).await?;
        match (source, admission) {
            (TurnSource::Reply(asked), TurnAdmission::Local) => {
                let scope = self.runtime.reply_scope().await?;
                if !matches!(scope, ReplyScope::Conversation(_)) || !scope.accepts(Some(asked)) {
                    return Err("the conversation no longer accepts this reply".to_owned());
                }
            }
            (TurnSource::AfterFailure(Some(_)), TurnAdmission::Local) => {
                return Err("the turn needs assignment admission".to_owned());
            }
            (TurnSource::AfterFailure(None), TurnAdmission::Assignment(_)) => {
                return Err("the failure has no assignment address".to_owned());
            }
            (TurnSource::Reply(asked), TurnAdmission::Assignment(now)) if !ReplyScope::Assignment(now).accepts(Some(asked)) => {
                return Err("the admission doesn't accept the reply".to_owned());
            }
            (TurnSource::AfterFailure(Some(failed)), TurnAdmission::Assignment(now)) if !now.resumes(failed) => {
                return Err("the admission belongs to a different assignment".to_owned());
            }
            (_, TurnAdmission::Assignment(address)) => self.update(|core| {
                if let Activity::Running(run) = &mut core.activity {
                    run.assignment = Some(address);
                }
            }),
            (_, TurnAdmission::Local) => {}
        }
        Ok(admission)
    }

    async fn take_checked(
        &self,
        cancel: &TurnCancel,
        write: impl FnOnce(&mut SessionCore) -> Written,
    ) -> Result<bool, TurnError> {
        self.check_replies(cancel).await?;
        match self.update(write) {
            Written::Nothing => Ok(false),
            Written::Buffered => Ok(true),
            Written::SaveBeforeUse => {
                persist::save_input(self, cancel).await?;
                Ok(true)
            }
        }
    }

    /// A failure can take waiting input. Cancellation during the check must
    /// still get the same priority as cancellation during the action itself.
    pub(crate) async fn conclude(&self, cancel: &TurnCancel, body: Result<(), TurnError>) -> Conclusion {
        let body = match body {
            Ok(()) => cancel.check(),
            Err(TurnError::Failed(..)) => self.check_replies(cancel).await.and(body),
            Err(TurnError::Cancelled) => body,
        };
        if matches!(body, Err(TurnError::Cancelled)) && cancel.reason() == Some(CancelReason::Shutdown) {
            let interrupted = self.update(SessionCore::shut_down);
            return Conclusion::Shutdown(if interrupted { ActionEnd::Aborted } else { ActionEnd::Detached });
        }
        if self.read(SessionCore::preparing_edit) {
            let error = match body {
                Err(TurnError::Failed(report, _)) => EditError::Failed(report),
                Err(TurnError::Cancelled) | Ok(()) => EditError::Stopped,
            };
            self.update(|core| core.reject_edit(error));
            return Conclusion::RejectedEdit;
        }
        Conclusion::Turn(match body {
            Ok(()) => {
                self.read(|core| core.log_turn_ended("answered", None));
                Ok(ActionEnd::Completed)
            }
            Err(TurnError::Cancelled) => {
                let reason = cancel.reason().expect("a stopped action's token was cancelled with its reason");
                // A hold can still have replies. A read started for the
                // canceled action can't authorize the stop's own write.
                let scope = if self.read(|core| core.inputs.has_scoped_reply()) {
                    self.runtime.reply_scope().await.map_err(|error| {
                        tracing::warn!(event = "wake.check_failed", %error);
                    }).ok()
                } else { None };
                self.update(|core| core.record_stop(reason, scope.as_ref()));
                self.read(|core| core.log_turn_ended("stopped", None));
                Ok(ActionEnd::Aborted)
            }
            Err(TurnError::Failed(report, selected)) => {
                self.update(|core| core.fail(&report, selected.as_deref()));
                self.read(|core| core.log_turn_ended("failed", report.code.as_deref()));
                Err(report)
            }
        })
    }

    /// A failed turn takes waiting input without opening another action.
    /// If a hold left the addresses unknown, wait for the hold to end and
    /// check before letting the scheduler write. Reconsider any work that
    /// arrived in the meantime. Canceling this read starts no cleanup turn.
    pub(crate) async fn recheck_held_replies(&self) -> bool {
        let Some(cancel) = self.read(|core| match &core.activity {
            Activity::CheckingReplies(cancel) => Some(cancel.clone()),
            _ => None,
        }) else { return false };
        let lease = cancel.run_until_cancelled(self.runtime.enter_action()).await;
        if lease.is_some() { self.retry_check(&cancel).await }
        self.update(SessionCore::start_next);
        true
    }

    /// A stop can commit while a response streams, before the session gets
    /// its cancellation. A failed read authorizes neither use nor withdrawal.
    async fn check_replies(&self, cancel: &TurnCancel) -> Result<(), TurnError> {
        if self.read(|core| core.inputs.has_scoped_reply()) {
            self.retry_check(&cancel.child_token()).await;
        }
        cancel.check()
    }

    async fn retry_check(&self, cancel: &CancellationToken) {
        retry_handoff(
            cancel.cancelled(), || self.refresh_replies(cancel),
            |error| tracing::warn!(event = "wake.check_failed", %error),
        ).await;
    }

    /// Even when the read and cancellation are ready together, leave the
    /// queue to the stop or to recovery. A read never owns a write.
    async fn refresh_replies(&self, cancel: &CancellationToken) -> Result<(), String> {
        if cancel.is_cancelled() { return Ok(()) }
        let Some(result) = cancel.run_until_cancelled(self.runtime.reply_scope()).await else { return Ok(()) };
        if cancel.is_cancelled() { return Ok(()) }
        let scope = result?;
        self.update(|core| core.retain_replies(&scope));
        Ok(())
    }

    /// A failed admission normally writes the waiting input into a failed
    /// turn. A requested reply must first have a turn of its own. Retry the
    /// admission, not the model, without holding the assignment between tries.
    async fn begin_reply(&self, cancel: &TurnCancel, asked: ReplyAddress) -> Result<bool, TurnError> {
        let turn = self.read(SessionCore::turn);
        let stop = cancel.child_token();
        let result = retry_handoff(stop.cancelled(), || async {
            self.refresh_replies(&stop).await?;
            if stop.is_cancelled() || self.read(|core| core.inputs.reply_for(&turn)) != Some(asked) {
                return Ok(false);
            }
            // Stop can hold the assignment while it waits for this action to
            // acknowledge cancellation. Don't wait for that same assignment.
            let open = self.admit_turn(turn.clone(), TurnSource::Reply(asked));
            let Ok(admission) = cancel.guard(open).await else { return Ok(false) };
            admission?;
            Ok(self.update(|core| core.inputs.admit_opening(&turn)))
        }, |error: &String| tracing::warn!(event = "wake.admission_failed", %turn, %error)).await;
        cancel.check()?;
        Ok(result.unwrap_or(false))
    }
}
