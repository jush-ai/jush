//! The `skydive.*` operations.

use std::sync::Arc;

use bytes::Bytes;
use serde::Serialize;

use jush_command_package_skydive_protocol::skydive::{
    Answer, AnswerResult, ListResult, NoticesResult, NotifiedResult, OfferResult, RunInput, SkydiveOperation, Speaker,
    SurfaceResult, Task, TaskState, TidyResult,
};
use jush_command_sdk::{InvocationContext, Output, ResidentError};
use tokio_util::sync::CancellationToken;

use crate::{
    error::SkydiveError,
    live::Hub,
    surface::GUIDE,
    tasks::{Named, Open, Tasks},
    terms::Terms,
    text,
};

/// The invocation an operation serves.
struct Call {
    conversation: String,
    json: bool,
    /// Whether the agent runs it; the user's calls come from the window.
    agent: bool,
    output: Output,
    cancel: CancellationToken,
}

/// Why an operation wrote no result.
pub enum Failure {
    /// It failed.
    Operation(SkydiveError),
    /// Its caller is gone.
    Output(ResidentError),
}

impl From<SkydiveError> for Failure {
    fn from(error: SkydiveError) -> Self {
        Self::Operation(error)
    }
}

impl From<ResidentError> for Failure {
    fn from(error: ResidentError) -> Self {
        Self::Output(error)
    }
}

impl Call {
    /// Who makes it.
    fn by(&self) -> Speaker {
        if self.agent { Speaker::Agent } else { Speaker::User }
    }

    async fn print(&self, text: String) -> Result<(), Failure> {
        if !self.json {
            self.output.stdout(Bytes::from(text)).await?;
        }
        Ok(())
    }

    /// Writes the operation's result: its JSON, or `text`.
    async fn result(&self, result: &impl Serialize, text: String) -> Result<(), Failure> {
        let bytes = if self.json {
            serde_json::to_vec(result).map_err(ResidentError::from)?
        } else {
            text.into_bytes()
        };
        Ok(self.output.stdout(Bytes::from(bytes)).await?)
    }
}

pub async fn run(
    tasks: &Arc<Tasks>,
    hub: &Hub,
    context: InvocationContext,
    operation: SkydiveOperation,
) -> Result<(), Failure> {
    let InvocationContext { request, mut input, output, cancellation } = context;
    let call = Call {
        json: request.json == Some(true),
        agent: request.context.caller.agent_number().is_some(),
        conversation: request.context.conversation,
        output,
        cancel: cancellation,
    };
    match operation {
        SkydiveOperation::Run(run) => {
            let RunInput { task, surface, via, context, effort, session, idle } = run;
            let screen = match (surface, via) {
                (Some(address), None) => Named::Address(address),
                (None, Some(command)) => Named::Program { command, cwd: request.cwd.into() },
                (Some(_), Some(_)) => return Err(SkydiveError::Usage("--surface and --via each name the screen: give one".into()).into()),
                (None, None) => return Err(SkydiveError::Usage("give the screen: --surface <address>, or --via <command> for a program of yours".into()).into()),
            };
            let terms = Terms::new(session, context, effort, idle)?;
            let (open, lines) = tasks.run(&call.conversation, &task, screen, terms, request.env, &call.cancel).await?;
            follow(&call, &open, lines, false).await
        }
        SkydiveOperation::Send(send) => {
            let open = tasks.get(&call.conversation, &send.id)?;
            let env = call.agent.then_some(request.env);
            let started = tasks.send(&open, call.by(), &send.text, env, &call.cancel).await?;
            // The user reads on in the window.
            if let Some(lines) = started.filter(|_| call.agent) {
                return follow(&call, &open, lines, true).await;
            }
            let task = open.task().borrow().clone();
            call.result(&task, text::told(&task, !open.is_unfollowed())).await
        }
        SkydiveOperation::Surface(_) => {
            call.result(&SurfaceResult { guide: GUIDE.to_owned() }, GUIDE.to_owned()).await
        }
        SkydiveOperation::List(_) => {
            let tasks: Vec<Task> = tasks.of(&call.conversation).iter().map(|open| open.task().borrow().clone()).collect();
            let text = text::list(&tasks);
            call.result(&ListResult { tasks }, text).await
        }
        SkydiveOperation::Show(show) => {
            let open = tasks.get(&call.conversation, &show.id)?;
            // A task at work shows its screen as it is now.
            open.save_picture().await;
            let task = open.task().borrow().clone();
            call.result(&task, text::shown(&task)).await
        }
        SkydiveOperation::Stop(stop) => {
            let open = tasks.get(&call.conversation, &stop.id)?;
            open.stop(call.by()).await;
            let task = open.task().borrow().clone();
            call.result(&task, text::shown(&task)).await
        }
        SkydiveOperation::Close(close) => {
            let open = tasks.get(&call.conversation, &close.id)?;
            open.close(close.window).await;
            let task = open.task().borrow().clone();
            call.result(&task, String::new()).await
        }
        SkydiveOperation::Tidy(_) => {
            let left = tasks.tidy(&call.conversation, |open| hub.is_looked_at(open)).await;
            call.result(&TidyResult { left }, String::new()).await
        }
        SkydiveOperation::Offer(offer) => {
            let offer = tasks.get(&call.conversation, &offer.id)?.offer();
            call.result(&OfferResult { offer }, String::new()).await
        }
        SkydiveOperation::Answer(answer) => {
            let open = tasks.get(&call.conversation, &answer.id)?;
            let mut bytes = Vec::new();
            while let Some(part) = input.next().await? {
                bytes.extend_from_slice(&part);
            }
            let answered: Answer =
                jush_shared_types::decode_slice(&bytes).map_err(|error| SkydiveError::Usage(error.to_string()))?;
            open.answer(&answer.attempt, answered);
            call.result(&AnswerResult {}, String::new()).await
        }
        SkydiveOperation::Notices(notices) => {
            let notices = tasks.get(&call.conversation, &notices.id)?.notices().await;
            call.result(&NoticesResult { notices }, String::new()).await
        }
        SkydiveOperation::Notified(notified) => {
            tasks.get(&call.conversation, &notified.id)?.notified(&notified.notice).await;
            call.result(&NotifiedResult {}, String::new()).await
        }
    }
}

/// Prints what is written in `open` past its first `printed` lines, until it
/// stops. A command that ends before that, such as one the agent stopped,
/// ends the connection.
async fn follow(call: &Call, open: &Arc<Open>, mut printed: usize, again: bool) -> Result<(), Failure> {
    let mut changes = open.task();
    let first = text::started(&changes.borrow(), again);
    let mut silent = true;
    let told = async {
        call.print(first).await?;
        loop {
            let task = changes.borrow_and_update().clone();
            for line in &task.lines[printed..] {
                silent &= line.by != Speaker::Skydive;
                // The agent knows what it wrote.
                if line.by != Speaker::Agent {
                    call.print(text::line(line)).await?;
                }
            }
            printed = task.lines.len();
            if task.state != TaskState::Working {
                return Ok::<Task, Failure>(task);
            }
            // The sender lives as long as the task.
            let _changed = changes.changed().await;
        }
    };
    let task = tokio::select! {
        () = call.cancel.cancelled() => {
            open.stop(Speaker::Agent).await;
            return Err(SkydiveError::Cancelled.into());
        }
        task = told => match task {
            Ok(task) => task,
            Err(failure) => {
                open.stop(Speaker::Agent).await;
                return Err(failure);
            }
        },
    };
    match task.failure.clone() {
        Some(reason) => Err(SkydiveError::Failed { id: task.id.clone(), after: text::lasted(&task), reason }.into()),
        None => call.result(&task, text::stopped(&task, silent)).await,
    }
}
