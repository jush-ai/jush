//! Hooks for a native owner of work. The core always runs exactly the
//! addressed conversation. An owner can reserve its input, contribute
//! commands and hold its rest. None of these hooks cross a plugin port.

use std::any::Any;

use futures_util::future::LocalBoxFuture;
use jush_agent_server::ConversationControl;
use jush_agent_tools::CapabilityEntry;
use jush_device_interface::{CommandList, CommandSet, RegisterError};
use jush_shared_types::NodeId;
use jush_web_api_protocol::ids::ConversationId;

/// Read the revision without building the commands. A cached set can be
/// shared only when every handler looks up its actual caller at invocation.
#[derive(Default)]
pub struct NativeTools {
    pub revision: &'static str,
    pub guide: &'static str,
    /// The transcript resolver accepts numbered targets in this revision.
    pub numbered_history: bool,
    pub entry: Option<CapabilityEntry>,
    pub install: Option<Box<dyn FnOnce(&mut CommandSet) -> Result<(), RegisterError>>>,
}

/// A command can address a transcript relative to its own conversation.
/// The owner knows whose messages its prompts are.
pub struct Transcript {
    pub conversation: ConversationId,
    pub author: &'static str,
}

pub trait Control: ConversationControl + Any {
    /// Called once the weak host can be upgraded, before a program can
    /// restore a conversation or receive a command.
    fn started(&self) {}

    /// An offer of commands or settings changed for the named conversations,
    /// or for all of them. Only their owner knows which work inherited it.
    fn offers_changed<'a>(&'a self, _roots: Option<&'a [ConversationId]>) -> LocalBoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn tools<'a>(
        &'a self, _root: &'a NodeId, _side: bool, _named: Option<&'a CommandList>,
    ) -> LocalBoxFuture<'a, Result<NativeTools, String>> {
        Box::pin(async { Ok(NativeTools::default()) })
    }

    /// The view of a wait for status changes. Never establishes a rest.
    fn working(&self, _id: &ConversationId) -> bool { false }

    /// Check durable work before binding a result or releasing resources.
    /// A plugin that can't read its records must not let the wait go.
    fn waiting<'a>(&'a self, _id: &'a ConversationId) -> LocalBoxFuture<'a, Result<bool, jush_core_store::StorageError>> {
        Box::pin(async { Ok(false) })
    }

    /// A hint from a session or job, never a durable proof of rest.
    fn recheck(&self, _id: &ConversationId) {}

    /// Work without a live session can still have a command or delivery
    /// to recover after a shutdown.
    fn outstanding(&self) -> LocalBoxFuture<'_, Result<Vec<ConversationId>, String>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Wait for any earlier ownership decisions before reading a session.
    /// A missing owner must leave the mark for the next start.
    fn before_restore<'a>(&'a self, _id: &'a ConversationId) -> LocalBoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    /// Remove the addressed conversation and any records the owner must
    /// remove with it. A nonempty result starts with the requested id.
    fn remove<'a>(
        &'a self, store: &'a jush_core_store::store::CoreStore, id: ConversationId,
    ) -> LocalBoxFuture<'a, Result<Vec<jush_core_store::deletions::Removed>, jush_core_store::StorageError>> {
        Box::pin(store.remove(id))
    }

    fn usage_changed(&self, _id: &ConversationId) {}

    /// Names exported by this scope to a program's plugins. Only these
    /// addresses can be used in a call made against this scope.
    fn agents<'a>(
        &'a self, id: &'a ConversationId,
    ) -> LocalBoxFuture<'a, Result<Vec<jush_plugin_interface::AgentFacts>, String>> {
        Box::pin(async move { Ok(vec![jush_plugin_interface::AgentFacts {
            id: jush_core_device_access::root_of(id), number: 0, description: String::new(),
        }]) })
    }

    fn caller<'a>(
        &'a self, id: &'a ConversationId,
    ) -> LocalBoxFuture<'a, Result<jush_plugin_interface::CallingAgent, String>> {
        Box::pin(async move { Ok(jush_plugin_interface::CallingAgent {
            id: jush_core_device_access::root_of(id), number: 0, profile: None,
            description: String::new(), ancestors: Vec::new(),
        }) })
    }

    /// An optional numbered target of a transcript read. Resolve it in
    /// the named scope, not by treating a number as a storage identity.
    fn transcript<'a>(
        &'a self, id: &'a ConversationId, number: Option<u64>,
    ) -> LocalBoxFuture<'a, Result<Option<Transcript>, String>> {
        Box::pin(async move {
            Ok(matches!(number, None | Some(0)).then(|| Transcript { conversation: id.clone(), author: "user" }))
        })
    }
}

impl Control for () {}
