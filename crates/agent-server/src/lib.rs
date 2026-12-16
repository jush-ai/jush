//! The agent server: the agents of every conversation of one user core.
//!
//! An [`AgentServer`] holds each open conversation's [`Tree`]. A tree's
//! [`Node`]s each run an [`AgentSession`](jush_agent_session::AgentSession)
//! with the standard tools (`jush_agent_tools`), and save their checkpoints
//! through the tree store (`jush_agent_store`). A [`Connection`] handles the
//! decoded frames of one conversation lane, which the backend owns.
//!
//! ```text
//! web app (ConversationClient)    backend: the user's core           device
//!   send ---------------------->  conversation lane
//!                                   -> Connection -> Tree -> root Node
//!                                        provider request;
//!                                        tool call ------------------> runner
//!   transcript_patch <----------  one outbox per connection
//!                                   tree store -> conversation database
//! ```
//!
//! A product supplies:
//!
//! - the commands, the identity and the harness guide of each conversation,
//!   and the context sources every node is assembled with;
//! - the user's subagent settings each spawn reads;
//! - the device its shell tools reach
//!   ([`DeviceResolver`](jush_agent_tools::DeviceResolver));
//! - each conversation's model selection and the provider runtimes
//!   ([`ProviderResolver`]);
//! - a tree store per conversation.
//!
//! The agent server knows no product and no plugin.
//!
//! When a change reaches a conversation:
//!
//! - The command set may change while the server runs: a tree takes it when it
//!   opens and records its revision. A change of every conversation's reaches
//!   each live node's commands at once and leaves the list in its system
//!   prompt; a change of one conversation's reaches the list too.
//! - The profiles and the Subagents switch are asked at each spawn instead, so
//!   a change reaches the next spawn.
//! - A node's system prompt is rendered for each request from what it was
//!   assembled with; of that, the identity and the guide the product gives
//!   may change, for every node of the tree at once, and so may the list of
//!   commands, as above.
//!
//! Everything here runs on the user's core, a single-threaded runtime: nothing
//! is `Send`, and shared state sits in `Rc` and `RefCell` behind synchronous
//! methods, so no borrow crosses an await.
//!
//! The node assembly is the one place that creates a node's session; the
//! supervisor asks it for a child and never builds one. A session stores and
//! reads media only through its tree store: the product's store decides where
//! media bytes go, and `AgentServer` never sees a blob store.
//!
//! The crate:
//!
//! - depends on no concrete provider, device implementation or user interface;
//! - owns no shell interpreter;
//! - owns no socket: the backend owns the conversation lane and hands the
//!   server decoded frames.

pub mod instructions;
mod node;
mod server;

/// A duration as the whole milliseconds a log line's `_ms` field holds: an
/// integer, never the `u128` that `as_millis` gives, which a log line records
/// as a string.
pub(crate) fn millis(duration: std::time::Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}
#[cfg(feature = "testing")]
pub mod testing;
pub mod small_request;
pub mod suggested_replies;
pub mod title;

pub use node::{CODE_PATHS_MAX, Node, ReplyFiles, code_path};
pub use server::{
    AgentServer, AgentsSource, AskError, Connection, ContentError, ContentResolver, FileReference, FrameRx, KeptAgents, Taken,
    resolve_content,
    Outgoing, SideCard, side_instruction, Follows,
    ProductPrompt, PromptSource, ProviderResolver, ResolveError, ResolvedFiles, RestoreError, ServerConfig,
    SubagentMessageError, ServerDeps, Tree,
    TreeStores, Wake, Working,
};
