//! Synchronous decisions and short, local reads at the point where the
//! session takes input. The default is an independent conversation.

use futures_util::future::LocalBoxFuture;
use jush_agent_session::{AgentSession, InputPermit, InputPolicy, Stopped, TurnAdmission, TurnSource};
use jush_agent_store::{CommandScope, ExecutionInput};
use jush_conversation_lane_protocol::ClientFrame;
use jush_shared_types::{ModelSelection, NodeId, TurnId};

/// Which work to restore after a restart. An orderly end preserves later
/// messages. A stop can have committed before the queue was cleared.
#[derive(Debug, Clone)]
pub enum Recovery {
    Active { commands: CommandScope, first_input: Option<ExecutionInput> },
    Ended,
    Stopped,
}

/// Overrides supplied by the owner of an execution. They are not part of
/// the root's persistent identity and never confer authority over a job.
#[derive(Debug, Clone)]
pub struct ExecutionSetup {
    pub number: u64,
    pub preamble: String,
    pub instructions: Option<String>,
    pub web_search: bool,
    pub context_limit: Option<u32>,
    pub model: Option<ModelSelection>,
    pub recovery: Recovery,
}

/// The host, not a remote caller, issues input permits and chooses an owner.
/// A failed lookup must return an error, not a local admission.
pub trait ConversationControl {
    fn setup<'a>(&'a self, _root: &'a NodeId) -> LocalBoxFuture<'a, Result<Option<ExecutionSetup>, String>> {
        Box::pin(async { Ok(None) })
    }

    /// Retain the loaded session while work outside the tree needs it.
    fn retain(&self, _root: &NodeId) -> bool { false }

    fn issued(&self, _permit: &InputPermit) -> bool { false }

    fn input_policy<'a>(&'a self, _root: &'a NodeId) -> LocalBoxFuture<'a, Result<InputPolicy, String>> {
        Box::pin(async { Ok(InputPolicy::Local) })
    }

    fn begin_turn<'a>(
        &'a self, _root: &'a NodeId, _turn: TurnId, _source: TurnSource,
    ) -> LocalBoxFuture<'a, Result<TurnAdmission, String>> {
        Box::pin(async { Ok(TurnAdmission::Local) })
    }

    fn stop<'a>(&'a self, _root: &'a NodeId, session: &'a AgentSession) -> LocalBoxFuture<'a, Result<Stopped, String>> {
        Box::pin(async move { Ok(session.abort_with_save().await) })
    }

    /// Called with the path reserved, before an edit or branch switch.
    fn check_edit<'a>(&'a self, _root: &'a NodeId) -> LocalBoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    fn command<'a>(&'a self, _root: &'a NodeId, _frame: &'a ClientFrame) -> LocalBoxFuture<'a, Result<(), String>> {
        Box::pin(async { Err("the command is not available".to_owned()) })
    }

    /// Whether to show the message as a step of the recipient's work.
    fn is_response(&self, _recipient: &NodeId, _sender: &NodeId) -> bool { false }

    fn running_notes<'a>(&'a self, _node: &'a NodeId) -> LocalBoxFuture<'a, Vec<String>> {
        Box::pin(async { Vec::new() })
    }
}

impl ConversationControl for () {}
