//! The `jush.skydive` package: tasks on a screen that Skydive, Codex's
//! real-time screen operator, carries out, as a resident of the device.
//!
//! The agent hands over one task on one screen and hears of it when Skydive
//! gives control back:
//!
//! ```text
//!               the backend: plugin-skydive
//!                  ^ offer      | answer          OpenAI
//!                  |            v                   ^
//! jush skydive --> tasks --> session -- WebRTC -----+
//! the window  <--- live         |  ^ pictures, commands
//!                               v  |
//!                 a surface: jush browser, jush mobile, any program
//! ```
//!
//! - A task (`tasks.rs`) is a text, a surface and what Skydive remembers. It
//!   lives in the conversation's scratch directory.
//! - A connection (`session.rs`) works on it until Skydive stops, on the
//!   agent's terms (`terms.rs`). It sends the screen's pictures
//!   (`pictures.rs`) and gives the screen what Skydive does (`operator.rs`).
//! - The task's log (`log.rs`) holds every message either side sent.
//! - A surface (`surface.rs`) is a screen another program offers, over a local
//!   socket or, one this program starts (`program.rs`), over its stdin and
//!   stdout. This program knows none by its kind.
//! - The backend holds the subscription's sign-in, so the offer of a
//!   connection goes through the plugin; the pictures go to OpenAI from here.
//! - The user's window (`live.rs`) shows the picture Skydive gets.
//!
//! The service has no public interface, so what `service.rs` knows of it was
//! seen from its own client, and may change at any time.

mod error;
mod live;
mod log;
mod memory;
mod operations;
mod operator;
mod peer;
mod pictures;
mod program;
mod service;
mod session;
mod surface;
mod tasks;
mod terms;
mod text;

use std::{future::Future, path::PathBuf, pin::Pin, sync::Arc};

use bytes::Bytes;

use jush_command_package_skydive_protocol::{
    Operation, OperationError,
    skydive::{FailureDocument, SkydiveFailure},
};
use jush_command_protocol::{CommandError, Completion, ConversationRequest, ConversationStatus, Invocation};
use jush_command_sdk::{ConversationContext, Handler, InvocationContext, Messages, Numbers, ResidentError};
use jush_shared_openh264::Cisco;

use crate::{error::SkydiveError, live::Hub, operations::Failure, tasks::Tasks};

/// The resident.
pub struct JushSkydive {
    tasks: Arc<Tasks>,
    hub: Arc<Hub>,
}

impl JushSkydive {
    pub fn new() -> Self {
        let home = std::env::var_os("JUSH_HOME").map(PathBuf::from);
        let codec = Arc::new(Cisco::in_installation(home.as_deref()));
        Self { tasks: Tasks::new(jush_command_protocol::scratch_root(), codec), hub: Arc::default() }
    }
}

impl Default for JushSkydive {
    fn default() -> Self {
        Self::new()
    }
}

const DONE: Completion = Completion { exit_code: 0, error: None };

impl Handler for JushSkydive {
    type Metadata = Invocation;

    fn operations(&self) -> Vec<String> {
        Operation::names().map(String::from).collect()
    }

    fn numbers(&self, numbers: Numbers) {
        self.tasks.attach_numbers(numbers);
    }

    fn messages(&self, messages: Messages) {
        self.tasks.attach_messages(messages);
    }

    fn conversation(
        &self,
        context: ConversationContext,
    ) -> Pin<Box<dyn Future<Output = Result<Completion, ResidentError>> + Send>> {
        let tasks = self.tasks.clone();
        Box::pin(async move {
            let body = match &context.request {
                ConversationRequest::Release { conversation } => {
                    tasks.release(conversation).await;
                    Bytes::from_static(b"{}")
                }
                ConversationRequest::Status {} => {
                    Bytes::from(serde_json::to_vec(&ConversationStatus { conversations: tasks.working() })?)
                }
            };
            context.output.stdout(body).await?;
            Ok(DONE)
        })
    }

    fn close(&self) -> Pin<Box<dyn Future<Output = Result<(), ResidentError>> + Send>> {
        let tasks = self.tasks.clone();
        let hub = self.hub.clone();
        Box::pin(async move {
            hub.close().await;
            tasks.close_all().await;
            Ok(())
        })
    }

    fn invoke(
        &self,
        context: InvocationContext,
    ) -> Pin<Box<dyn Future<Output = Result<Completion, ResidentError>> + Send>> {
        let tasks = self.tasks.clone();
        let hub = self.hub.clone();
        Box::pin(async move {
            let output = context.output.clone();
            let json = context.request.json == Some(true);
            let result = match Operation::parse(&context.request.operation, context.request.args.clone()) {
                Ok(Operation::Live) => return live::serve(tasks, hub, context).await,
                Ok(Operation::Skydive(operation)) => operations::run(&tasks, &hub, context, operation).await,
                Err(OperationError::Unknown(operation)) => return Err(ResidentError::UnknownOperation(operation)),
                Err(OperationError::Invalid(error)) => Err(SkydiveError::Usage(error.to_string()).into()),
            };
            let error = match result {
                Ok(()) => return Ok(DONE),
                Err(Failure::Output(error)) => return Err(error),
                Err(Failure::Operation(SkydiveError::Cancelled)) => return Err(ResidentError::Cancelled),
                Err(Failure::Operation(error)) => error,
            };
            let (code, exit_code, message) = (error.code(), error.exit_code(), error.to_string());
            if json {
                let document = serde_json::to_vec(&FailureDocument { error: SkydiveFailure { code, message } })?;
                output.stderr(Bytes::from(document)).await?;
                return Ok(Completion { exit_code, error: None });
            }
            Ok(Completion { exit_code, error: Some(CommandError { code: code.to_string(), message }) })
        })
    }
}
