//! A plugin: the factory every shard thread shares, and the instance it
//! makes for one user's core.

use std::rc::Rc;

use jush_command_declarations::Node;
use jush_device_interface::{
    CommandSet, GroupBuilder, RegisterError, RpcError, RpcHandler, RpcInvocation, RpcPort,
};
use futures_util::future::LocalBoxFuture;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::{
    Commands, JUSH_ROOT, JUSH_SUMMARY, Manifest, Placement, PluginError, PluginPort, Reply, Request, UserId,
};

/// A plugin as the backend registers it.
pub trait PluginFactory: Send + Sync {
    fn manifest(&self) -> &Manifest;

    /// The instance that serves the core of `user`, on its thread.
    fn instance(&self, user: &UserId) -> Rc<dyn Plugin>;

    /// A file its pages load by name, such as a library a document it serves
    /// runs, which the backend serves to anyone: a file is the same for every
    /// user, and a sandboxed frame or a share's reader has no session. A name
    /// holds its version, so a file never changes under it.
    fn file(&self, _name: &str) -> Option<PluginFile> {
        None
    }
}

/// A file a plugin's pages load ([`PluginFactory::file`]), held in the
/// plugin's binary.
#[derive(Debug, Clone, Copy)]
pub struct PluginFile {
    /// Its media type, such as `text/javascript`.
    pub content_type: &'static str,
    pub bytes: &'static [u8],
    /// The same bytes compressed with gzip, which the backend answers a
    /// browser that accepts gzip with.
    pub gzip: Option<&'static [u8]>,
}

/// A plugin's instance for one user. It runs on its user's shard thread, so
/// it follows the core's rules:
///
/// - It never blocks the thread; blocking work, such as a git fetch, runs on
///   the blocking pool.
/// - It may keep state in memory, for its own user only, as a cache: the
///   instance ends with the core, and what must last is a value or a blob.
/// - Every task it starts ends when the instance is dropped, and the instance
///   saves nothing from a task that was cut off.
/// - A task may keep the port of the page call that started it, which answers
///   after the call's reply until the task ends. Over a wire that is a message
///   of a request that already has its reply, which an encoding must allow.
pub trait Plugin {
    fn call(
        &self,
        request: Request,
        port: PluginPort,
    ) -> LocalBoxFuture<'_, Result<Reply, PluginError>>;
}

/// A plugin whose requests are its commands, served by a command set of its
/// own whose handlers act through the request's rpc port. The set is laid
/// out as the plugin host places the trees, so a group under `jush` is not a
/// root and may take a name a root may not, such as `file`.
pub struct CommandPlugin {
    commands: CommandSet,
    placement: Placement,
}

impl CommandPlugin {
    /// Serves `trees`, each placed at `placement`.
    pub fn new(placement: Placement, trees: Vec<GroupBuilder>) -> Result<Self, RegisterError> {
        let mut commands = CommandSet::new();
        match placement {
            Placement::Jush => {
                let root = trees.into_iter().fold(
                    GroupBuilder::new(JUSH_ROOT, JUSH_SUMMARY),
                    GroupBuilder::group,
                );
                commands.register(root)?;
            }
            Placement::Root => {
                for tree in trees {
                    commands.register(tree)?;
                }
            }
        }
        Ok(Self {
            commands,
            placement,
        })
    }

    /// Its trees as its manifest declares them.
    pub fn manifest_commands(&self) -> Vec<Commands> {
        let trees = self.commands.declarations();
        let trees: Vec<_> = match self.placement {
            Placement::Jush => trees
                .flat_map(|root| match root {
                    Node::Group(jush) => jush.subcommands.clone(),
                    Node::Leaf(_) => unreachable!("the jush root is a group"),
                })
                .collect(),
            Placement::Root => trees.cloned().collect(),
        };
        trees
            .into_iter()
            .map(|tree| Commands {
                placement: self.placement,
                tree,
                calls: Vec::new(),
            })
            .collect()
    }
}

impl CommandPlugin {
    /// Runs the command `invocation` names, its path from the plugin's own
    /// tree, through the request's rpc port.
    pub async fn command(
        &self,
        mut invocation: RpcInvocation,
        port: &PluginPort,
    ) -> Result<Reply, PluginError> {
        if self.placement == Placement::Jush {
            invocation.path.insert(0, JUSH_ROOT.to_owned());
        }
        // The backend's dispatch, which forwarded the call, tells a usage
        // error with the leaf's usage.
        let code = self.commands.run(invocation, port.rpc()).await?;
        Ok(Reply::Exit { code })
    }

    /// Checks that `invocation`, its path from the plugin's own tree, names
    /// an `rpc` leaf whose input its arguments fit, for a plugin that
    /// answers its leaves itself with the whole port ([`PortHandled`]).
    pub fn check(&self, invocation: &RpcInvocation) -> Result<(), PluginError> {
        let mut invocation = invocation.clone();
        if self.placement == Placement::Jush {
            invocation.path.insert(0, JUSH_ROOT.to_owned());
        }
        self.commands.check(&invocation)?;
        Ok(())
    }
}

/// The arguments of `invocation` as the type its leaf declared as its input.
/// Arguments that passed [`CommandPlugin::check`] always decode, unless the
/// type has a rule its schema does not state.
pub fn decode_args<A: DeserializeOwned>(invocation: &RpcInvocation) -> Result<A, PluginError> {
    serde_json::from_value(Value::Object(invocation.args.clone()))
        .map_err(|error| PluginError::failed(format!("the arguments do not decode as declared: {error}")))
}

/// The handler of an `rpc` leaf its plugin answers itself, with the
/// request's whole port rather than its rpc port: the plugin checks the
/// call with [`CommandPlugin::check`] and runs it, so this handler is never
/// called.
pub struct PortHandled;

impl RpcHandler for PortHandled {
    fn call(
        &self,
        invocation: RpcInvocation,
        _: RpcPort,
    ) -> LocalBoxFuture<'_, Result<u8, RpcError>> {
        let named = invocation.path.join(" ");
        Box::pin(async move {
            Err(RpcError::Failed(format!(
                "\"{named}\" is answered by its plugin, not dispatched"
            )))
        })
    }
}

/// A plugin whose requests are its commands only.
impl Plugin for CommandPlugin {
    fn call(
        &self,
        request: Request,
        port: PluginPort,
    ) -> LocalBoxFuture<'_, Result<Reply, PluginError>> {
        Box::pin(async move {
            match request {
                Request::Command { invocation, .. } => self.command(*invocation, &port).await,
                Request::PageState { .. }
                | Request::PageCall { .. }
                | Request::TabClosed { .. }
                | Request::ReplyBlocks { .. }
                | Request::ReplyBlockDocument { .. }
                | Request::SourceBlock { .. } => Err(PluginError::undeclared("page")),
                Request::Context { .. } => Err(PluginError::undeclared("context source")),
                Request::ProjectSearch { .. } => Err(PluginError::undeclared("project search")),
                Request::WorkingDirectorySearch { .. } => Err(PluginError::undeclared("working directory search")),
                Request::HomeSearch { .. } => Err(PluginError::undeclared("home search")),
                Request::ConversationCreated { .. }
                | Request::ConversationDeleted { .. }
                | Request::ConversationForked { .. }
                | Request::ConversationMoved { .. } => {
                    Err(PluginError::undeclared("conversations"))
                }
                Request::ConversationRunning { .. } => Err(PluginError::undeclared("running")),
                Request::Starter { .. } => Err(PluginError::undeclared("starter messages")),
                Request::Opened { .. } => Err(PluginError::undeclared("opened")),
                Request::BeforeCommand { .. } => Err(PluginError::undeclared("before command")),
                Request::BeforeRun { .. } => Err(PluginError::undeclared("before run")),
                Request::Subagents { .. } => Err(PluginError::undeclared("subagents")),
                Request::ReadableHistory { .. } => Err(PluginError::undeclared("readable history")),
                Request::ShellDevice { .. } => Err(PluginError::undeclared("shell device")),
                Request::PackageMessage { .. } | Request::PackageLost { .. } => {
                    Err(PluginError::undeclared("package messages"))
                }
            }
        })
    }
}

/// The instance of a plugin that declares nothing but its identity, such as
/// one that only shows a page (`crates/xtask/src/contracts/registry.rs`): no request
/// reaches it, and one that did would be refused.
pub struct NoRequests;

impl Plugin for NoRequests {
    fn call(
        &self,
        request: Request,
        _: PluginPort,
    ) -> LocalBoxFuture<'_, Result<Reply, PluginError>> {
        let what = match request {
            Request::Command { .. } => "command",
            Request::PageState { .. }
            | Request::PageCall { .. }
            | Request::TabClosed { .. }
            | Request::ReplyBlocks { .. }
            | Request::ReplyBlockDocument { .. }
            | Request::SourceBlock { .. } => "page",
            Request::Context { .. } => "context source",
            Request::ProjectSearch { .. } => "project search",
            Request::WorkingDirectorySearch { .. } => "working directory search",
            Request::HomeSearch { .. } => "home search",
            Request::ConversationCreated { .. }
                | Request::ConversationDeleted { .. }
                | Request::ConversationForked { .. }
                | Request::ConversationMoved { .. } => {
                "conversations"
            }
            Request::ConversationRunning { .. } => "running",
            Request::Starter { .. } => "starter messages",
            Request::Opened { .. } => "opened",
            Request::BeforeCommand { .. } => "before command",
            Request::BeforeRun { .. } => "before run",
            Request::Subagents { .. } => "subagents",
            Request::ReadableHistory { .. } => "readable_history",
            Request::ShellDevice { .. } => "shell device",
            Request::PackageMessage { .. } | Request::PackageLost { .. } => "package messages",
        };
        Box::pin(async move { Err(PluginError::undeclared(what)) })
    }
}
