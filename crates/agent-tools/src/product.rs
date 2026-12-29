//! What a product supplies for its agents besides the data the agent server is
//! given.
//!
//! The product supplies:
//!
//! - the commands a tree opens with;
//! - the device a node's shell tools reach;
//! - the context sources asked before each request.

use std::rc::Rc;

use jush_agent_store::Placement;
use jush_device_interface::{CommandSet, Device, DeviceError, DeviceErrorKind};
use jush_shared_types::{CapabilityRecord, ContextBlockKind, NodeId, TurnId};
use futures_util::future::LocalBoxFuture;

/// The commands every node of a tree starts from, which live trees refresh in
/// place when plugins or features change; `revision` tells two toolsets with
/// other commands apart.
#[derive(Clone)]
pub struct Toolset {
    pub commands: Rc<CommandSet>,
    pub revision: Rc<str>,
}

/// Where a tree that opens takes its toolset from: the product's current one
/// for its conversation, which may change while the server runs, and may
/// differ by conversation.
///
/// The server composes a revision once and every node holds that one set, so it
/// asks for the revision first and for the commands only when it holds none of
/// that revision.
pub trait ToolsetSource {
    /// The revision of the toolset [`current`](Self::current) would give
    /// now, read without composing it.
    fn revision<'a>(&'a self, root: &'a NodeId, side: bool) -> LocalBoxFuture<'a, Result<Rc<str>, String>>;
    /// The toolset the product gives now to the conversation `root`,
    /// composed afresh.
    fn current<'a>(&'a self, root: &'a NodeId, side: bool) -> LocalBoxFuture<'a, Result<Toolset, String>>;
}

/// A toolset that never changes, the same for every conversation.
impl ToolsetSource for Toolset {
    fn revision<'a>(&'a self, _root: &'a NodeId, _side: bool) -> LocalBoxFuture<'a, Result<Rc<str>, String>> {
        let revision = self.revision.clone();
        Box::pin(async move { Ok(revision) })
    }

    fn current<'a>(&'a self, _root: &'a NodeId, _side: bool) -> LocalBoxFuture<'a, Result<Toolset, String>> {
        let toolset = self.clone();
        Box::pin(async move { Ok(toolset) })
    }
}

/// Where a `shell` call that names a device runs.
pub enum Named<D> {
    /// The node's own device, whose shell starts in `directory`, or where
    /// the node works for none, as if the call named no device.
    Own { directory: Option<String> },
    /// Another device, whose shell starts in `directory`, the one
    /// `jush device list` shows for it, or in its home where that is not known
    /// before its runner first connects, and which the user calls `name`.
    Other { device: Rc<D>, directory: Option<String>, name: String },
}

/// The node a question is about.
#[derive(Debug, Clone, Copy)]
pub struct NodeContext<'a> {
    /// The node whose request or tool call it is.
    pub node: &'a NodeId,
    /// The conversation's root node, which works on the conversation's
    /// execution target.
    pub root: &'a NodeId,
    /// Whether the node answers a side question, for a context source; false
    /// for a tool call.
    pub side: bool,
    /// The placement the question is about, a device and a directory there: a
    /// child's own now (`crates/agent-server/src/node/mod.rs`), or one its
    /// caller read; none for where the conversation works now, as for the
    /// root.
    pub placement: Option<&'a Placement>,
    /// The active request's thinking effort, when known (set during context
    /// collection, `None` for tool calls).
    pub thinking_effort: Option<&'a str>,
    /// Persistent-mode turn budget advertised by the active model's catalog,
    /// in seconds (`None` outside context collection or when not advertised).
    pub persistent_budget_seconds: Option<u32>,
    /// When the active turn began (`None` outside context collection).
    pub turn_started_at: Option<jush_shared_types::Timestamp>,
}

/// Where a conversation's nodes run. Its futures run on the user's core, so
/// they need not be `Send`, and the agent calls it through the concrete type.
#[expect(
    async_fn_in_trait,
    reason = "a resolver runs on the user's core: its futures are never sent to another thread"
)]
pub trait DeviceResolver: 'static {
    /// The devices the conversations' shell tools run on. The agent only asks
    /// one for its key; the product's shell environment factory
    /// (`ServerDeps::shells`) makes a node's environment on it.
    type Device: Device;

    /// The device a node's shell tools reach now: a child's own placement's, and
    /// the conversation's current execution target for the root
    /// (`crates/core-device-access/src/access.rs`).
    ///
    /// Two answers for the same target have equal keys, so a node keeps one
    /// shell environment per target it used. By default there is none, and a
    /// shell tool's call fails.
    async fn device(&self, _context: NodeContext<'_>) -> Result<Rc<Self::Device>, DeviceError> {
        Err(DeviceError::new(
            DeviceErrorKind::Unavailable,
            "this agent runs no shell tools",
        ))
    }

    /// The device a node's commands are taken up on, which admits nothing:
    /// what [`Self::device`] answers, without waiting for the device to be
    /// reachable or waking it. By default the device itself.
    async fn adopted_device(&self, context: NodeContext<'_>) -> Result<Rc<Self::Device>, DeviceError> {
        self.device(context).await
    }

    /// Whether a `shell` call may name another device: the tool has its
    /// field `device` only then. By default not.
    fn names_devices(&self) -> bool {
        false
    }

    /// Where a `shell` call that names `device` runs: the device the product
    /// gives for the name, and the directory a shell starts in there;
    /// [`Named::Own`] for the node's own device, where the call runs as one
    /// that names none. A refusal fails the call. By default there is none.
    async fn named_device(&self, _context: NodeContext<'_>, _device: &str) -> Result<Named<Self::Device>, DeviceError> {
        Err(DeviceError::new(
            DeviceErrorKind::Unavailable,
            "this agent runs no shell tools",
        ))
    }

    /// The device a command the node ran on the device `device`, by its id,
    /// is taken up on, which admits nothing, as [`Self::adopted_device`];
    /// [`Named::Own`] for the node's own device, which `adopted_device`
    /// answers. By default the node's own.
    async fn adopted_named_device(
        &self,
        _context: NodeContext<'_>,
        _device: &str,
    ) -> Result<Named<Self::Device>, DeviceError> {
        Ok(Named::Own { directory: None })
    }

    /// The name of the device whose device is `device`, as the user's pages
    /// name it; none when it is not known, and by default.
    async fn device_name(&self, _device: &str) -> Option<String> {
        None
    }

    /// Where the conversation works now: its primary device's device and its
    /// directory there, which a child's working directory is read against
    /// (`crates/agent-server/src/node/mod.rs`).
    ///
    /// By default its device's key and the directory the device starts its work in
    /// ([`Device::default_cwd`]).
    async fn placement(&self, context: NodeContext<'_>) -> Result<Placement, DeviceError> {
        let remote = self.device(context).await?;
        Ok(Placement {
            device: Some(remote.key().to_string()),
            directory: remote.default_cwd().to_owned(),
        })
    }
}

/// What a context source tells the node: its block's text, how a request
/// sends it, what the page is told of it, and for capability sources the
/// active capability snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextAnswer {
    pub text: String,
    pub kind: ContextBlockKind,
    pub facts: Option<jush_shared_types::SourceFacts>,
    pub capabilities: Option<Vec<CapabilityRecord>>,
}

impl ContextAnswer {
    /// `text`, sent as `kind` says.
    pub fn of(text: String, kind: ContextBlockKind) -> Self {
        Self { kind, ..Self::from(text) }
    }
}

impl From<String> for ContextAnswer {
    fn from(text: String) -> Self {
        Self {
            text,
            kind: ContextBlockKind::default(),
            facts: None,
            capabilities: None,
        }
    }
}

/// One of a source's context blocks the model receives.
#[derive(Debug, Clone, Copy)]
pub struct SeenBlock<'a> {
    pub text: &'a str,
    /// What the source told the page of the block.
    pub facts: Option<&'a jush_shared_types::SourceFacts>,
    /// Written by the node's running action: since its turn started, or
    /// since the turn last resumed, was retried or ran again.
    pub current: bool,
    /// When the block was written.
    pub created_at: jush_shared_types::Timestamp,
    /// The capability snapshot recorded by a capability context block.
    pub capabilities: Option<&'a [CapabilityRecord]>,
}

/// The product's context sources as they are now, in their order: a plugin
/// the program declares while it runs is one from then on.
pub trait ContextSources {
    fn sources(&self) -> Rc<[Rc<dyn ContextSource>]>;
}

/// One source of what the model must learn before a request, such as the
/// conversation's execution context, the instructions or a plugin.
///
/// What the model must learn between its requests, and what differs by user or
/// conversation, reaches it as `context` blocks, never through the system
/// prompt. For example, when the user moves the conversation from the Cloud to
/// a laptop, the execution context source answers the new device before the
/// node's next request.
///
/// The session asks each source before every request and appends each answer
/// as one block that names its source, by the answers' places
/// ([`jush_shared_types::ContextPlace`]) and then in the product's order. It
/// saves them at once, so a request never carries a context its transcript
/// does not hold.
///
/// A source sees only the blocks the model still receives, those from the last
/// compaction boundary on, so after a compaction it tells the model again what
/// the summary may have left out.
pub trait ContextSource {
    /// The name its blocks record: `user_time`, `execution`,
    /// `side_questions`, or a plugin's id.
    fn name(&self) -> &str;

    /// What the node must learn now, or nothing.
    ///
    /// `seen` is the source's own blocks the model receives, oldest first,
    /// and `turn` the input turn the request belongs to. A failure adds
    /// no block; the source is asked again before the next request.
    fn context<'a>(
        &'a self,
        node: NodeContext<'a>,
        turn: &'a TurnId,
        seen: &'a [SeenBlock<'a>],
    ) -> LocalBoxFuture<'a, Result<Option<ContextAnswer>, String>>;
}
