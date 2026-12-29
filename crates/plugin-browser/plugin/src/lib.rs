//! The `browser` plugin.
//!
//! The plugin holds:
//!
//! - the `jush browser` group, every leaf bound to an operation of the
//!   `jush.browser` command package, which runs it on the device;
//! - the `browser` user stream of the live view;
//! - the tab list and tab methods of the work's `browser` kind;
//! - the kind's tabs on the backend;
//! - the wait after each conversation stops running, at whose end the
//!   agents' tabs close (`pruning`).
//!
//! It holds no browser logic. Commands are declared from the operation types of
//! `command-package-browser-protocol`, the tab methods and the work's tabs
//! call the browser's own operations as package calls, and the user stream only
//! names `browser.live`.
//!
//! A backend whose native catalog serves no browser has no `browser` plugin
//! methods, so the calls answer `unknown_plugin_method`.

mod browser;
pub mod page;
mod pruning;
mod tabs;
pub mod reason;

use std::rc::Rc;

use jush_command_declarations::NativeOperation;
use jush_command_package_browser_protocol::browser::{BrowserMessage, TabsChange};
use jush_command_package_browser_protocol::{PACKAGE, live};
use jush_plugin_interface::UserId;
use jush_plugin_interface::{
    CommandPlugin, Manifest, Placement, Plugin, PluginError, PluginFactory,
    PluginId, PluginPort, Reply, Request, Scope, Stops, Stream,
};
use futures_util::future::LocalBoxFuture;

/// The name of the live view's user stream.
pub const STREAM: &str = "browser";

/// The plugin's factory.
pub struct Browser {
    manifest: Manifest,
}

impl Browser {
    pub fn new() -> Self {
        let mut manifest = Manifest::new(
            PluginId::try_from("browser").expect("a valid plugin id"),
            "Browser",
            "Gives the agent a browser on the conversation's device, which it drives with jush browser and you watch and use in its window.",
        );
        manifest.commands = commands().manifest_commands();
        manifest.streams = vec![live_stream()];
        manifest.page = Some(page::page());
        manifest.running = true;
        Self { manifest }
    }
}

impl Default for Browser {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginFactory for Browser {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn instance(&self, _: &UserId) -> Rc<dyn Plugin> {
        Rc::new(Instance {
            commands: commands(),
            work: tabs::Work::default(),
            stops: Stops::default(),
        })
    }
}

/// The live view's user stream, with the
/// frame constants its two ends share.
fn live_stream() -> Stream {
    let operation = NativeOperation {
        package: PACKAGE.into(),
        operation: live::OPERATION.into(),
    };
    let count = |bytes: usize| u64::try_from(bytes).expect("a size fits in 64 bits");
    Stream::new::<live::LiveModuleMessage, live::LiveViewerMessage>(STREAM, operation)
        .constant(
            "LIVE_FILE_FRAME",
            "A file frame's kind: its header, then a chosen file's bytes.",
            live::FILE_FRAME,
        )
        .constant(
            "LIVE_FILE_CHUNK_BYTES",
            "A file frame's largest data.",
            count(live::FILE_CHUNK_BYTES),
        )
        .constant(
            "LIVE_FILE_HEADER_BYTES",
            "A file frame's header.",
            count(live::FileHeader::BYTES),
        )
        .constant(
            "LIVE_CAPTURE_UNAVAILABLE",
            "A notice's code when the device cannot capture the watched tab.",
            live::CAPTURE_UNAVAILABLE,
        )
        .constant(
            "LIVE_CAPTURE_FAILED",
            "A notice's code when the watched tab's capture failed.",
            live::CAPTURE_FAILED,
        )
        .constant(
            "LIVE_CAPTURE_STOPPED",
            "A notice's code when the device stopped trying to capture until the viewer asks again.",
            live::CAPTURE_STOPPED,
        )
}

/// The plugin's `jush browser` group.
fn commands() -> CommandPlugin {
    CommandPlugin::new(Placement::Jush, vec![browser::browser_group()])
        .expect("the browser group is a valid declaration")
}

/// One user's browser plugin: its commands are all native, so only its
/// conversation state, the tab list, the tab methods, its kind's tabs, the
/// browser package's messages and whether each conversation runs reach it.
struct Instance {
    commands: CommandPlugin,
    work: tabs::Work,
    stops: Stops,
}

impl Plugin for Instance {
    fn call(
        &self,
        request: Request,
        port: PluginPort,
    ) -> LocalBoxFuture<'_, Result<Reply, PluginError>> {
        Box::pin(async move {
            match request {
                Request::Command { invocation, .. } => {
                    self.commands.command(*invocation, &port).await
                }
                Request::PageCall {
                    method,
                    params,
                    conversation: Some(conversation),
                    ..
                } => {
                    let result = page::call(&method, params, &conversation, &port, &self.work).await?;
                    Ok(Reply::Result { result })
                }
                Request::PageCall {
                    conversation: None, ..
                } => Err(PluginError::undeclared("user method")),
                Request::TabClosed {
                    conversation, tab, ..
                } => {
                    self.work.removed(&conversation, &port, &tab).await?;
                    Ok(Reply::Done)
                }
                Request::PackageMessage {
                    conversation,
                    device,
                    message,
                    ..
                } => {
                    let BrowserMessage {
                        tabs: TabsChange::Tabs { revision, tabs },
                    } = serde_json::from_value(message).map_err(|error| {
                        PluginError::failed(format!("the browser's message does not decode: {error}"))
                    })?;
                    self.work
                        .sync(&conversation, &port, &device, revision, tabs)
                        .await?;
                    port.changed(Scope::Conversation).await?;
                    Ok(Reply::Done)
                }
                // The tabs stay as last reported until the next resident
                // reports them, so nothing the page reads changed.
                Request::PackageLost { .. } => {
                    self.work.lost(&port).await?;
                    Ok(Reply::Done)
                }
                Request::ReplyBlocks { .. } | Request::ReplyBlockDocument { .. } | Request::SourceBlock { .. } => {
                    Err(PluginError::undeclared("reply blocks"))
                }
                Request::ConversationCreated { .. }
                | Request::ConversationDeleted { .. }
                | Request::ConversationForked { .. }
                | Request::ConversationMoved { .. } => {
                    Err(PluginError::undeclared("conversations"))
                }
                Request::Starter { .. } => Err(PluginError::undeclared("starter messages")),
                // A saved end confirms an earlier stop. Its handoff must
                // not restart the wait for tabs or wait for it to finish.
                Request::ConversationRunning { saved: Some(_), .. } => Ok(Reply::Done),
                Request::ConversationRunning {
                    conversation,
                    running,
                    ..
                } => {
                    self.stops
                        .changed(&conversation, running, pruning::PRUNE_AFTER, async || pruning::prune(&port).await)
                        .await;
                    Ok(Reply::Done)
                }
                Request::PageState {
                    conversation: Some(_),
                    held: true,
                    ..
                } => Ok(match page::held_tabs(&port).await? {
                    Some(state) => Reply::State { state },
                    None => Reply::Done,
                }),
                Request::PageState {
                    conversation: Some(_),
                    ..
                } => Ok(Reply::State {
                    state: page::tabs(&port).await?,
                }),
                Request::PageState {
                    conversation: None, ..
                } => Err(PluginError::undeclared("user state")),
                Request::Context { .. } => Err(PluginError::undeclared("context source")),
                Request::ProjectSearch { .. } => Err(PluginError::undeclared("project search")),
                Request::WorkingDirectorySearch { .. } => Err(PluginError::undeclared("working directory search")),
                Request::HomeSearch { .. } => Err(PluginError::undeclared("home search")),
                Request::Opened { .. } => Err(PluginError::undeclared("opened")),
                Request::BeforeCommand { .. } => Err(PluginError::undeclared("before command")),
                Request::BeforeRun { .. } => Err(PluginError::undeclared("before run")),
                Request::Subagents { .. } => Err(PluginError::undeclared("subagents")),
                Request::ReadableHistory { .. } => Err(PluginError::undeclared("readable history")),
                Request::ShellDevice { .. } => Err(PluginError::undeclared("shell device")),
            }
        })
    }
}
