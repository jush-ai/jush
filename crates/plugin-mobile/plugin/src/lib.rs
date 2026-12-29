//! The `mobile` plugin (`crates/plugin-mobile/command/src/lib.rs`).
//!
//! The plugin holds:
//!
//! - the `jush mobile` group, whose leaves are bound to the operations of the
//!   `jush.mobile` command package, which runs them on the device;
//! - Settings › Simulators: the user's switch of human input, which every
//!   command carries to the device, and the phones of their devices;
//! - the `mobile` user stream of the live view, one per device a page shows;
//! - the methods behind the window's controls, each the operation of the command
//!   that does the same;
//! - the `mobile` kind's tabs on the backend.
//!
//! It is a plugin as the browser is: the commands, the window and the device-side
//! drivers are its own, and nothing in the agent, the backend or the runner
//! knows a simulator.

mod commands;
pub mod page;
pub mod reason;
mod settings;
mod tabs;

use std::rc::Rc;

use jush_command_declarations::NativeOperation;
use jush_command_package_mobile_protocol::mobile::{DevicesChange, MobileMessage};
use jush_command_package_mobile_protocol::{PACKAGE, live};
use jush_plugin_interface::UserId;
use jush_plugin_interface::{
    CommandPlugin, Manifest, Placement, Plugin, PluginError, PluginFactory,
    PluginId, PluginPort, Reply, Request, Scope, Stream,
};
use futures_util::future::LocalBoxFuture;

pub use commands::leaf_operations;

/// The name of the live view's user stream.
pub const STREAM: &str = "mobile";

/// The plugin's factory.
pub struct Mobile {
    manifest: Manifest,
}

impl Mobile {
    pub fn new() -> Self {
        let mut manifest = Manifest::new(
            PluginId::try_from("mobile").expect("a valid plugin id"),
            "Simulators",
            "Gives the agent the iOS simulators of the conversation's device, which it drives with jush mobile and you watch and use in its window.",
        );
        manifest.commands = commands().manifest_commands();
        manifest.streams = vec![live_stream()];
        manifest.page = Some(page::page());
        Self { manifest }
    }
}

impl Default for Mobile {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginFactory for Mobile {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn instance(&self, _: &UserId) -> Rc<dyn Plugin> {
        Rc::new(Instance {
            commands: commands(),
            work: tabs::Work::default(),
        })
    }
}

/// The live view's user stream, with the
/// notice codes its two ends share.
fn live_stream() -> Stream {
    let operation = NativeOperation {
        package: PACKAGE.into(),
        operation: live::OPERATION.into(),
    };
    Stream::new::<live::LiveModuleMessage, live::LiveViewerMessage>(STREAM, operation)
        .constant(
            "LIVE_CAPTURE_FAILED",
            "A notice's code when the device's capture failed.",
            live::CAPTURE_FAILED,
        )
        .constant(
            "LIVE_CAPTURE_UNAVAILABLE",
            "A notice's code when the device cannot capture the simulator.",
            live::CAPTURE_UNAVAILABLE,
        )
        .constant(
            "LIVE_INPUT_FAILED",
            "A notice's code when the viewer's input did not reach the device.",
            live::INPUT_FAILED,
        )
        .constant(
            "LIVE_NO_FOCUSED_FIELD",
            "A notice's code when the viewer's text found no focused field; its message is that text.",
            live::NO_FOCUSED_FIELD,
        )
}

/// The plugin's `jush mobile` group.
fn commands() -> CommandPlugin {
    CommandPlugin::new(Placement::Jush, vec![commands::mobile_group()])
        .expect("the mobile group is a valid declaration")
}

/// One user's mobile plugin: its commands are all native, so only its page's
/// state and calls, its kind's tabs and the package's messages reach it.
struct Instance {
    commands: CommandPlugin,
    work: tabs::Work,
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
                    conversation: Some(_),
                    ..
                } => {
                    let result = page::call(&method, params, &port).await?;
                    Ok(Reply::Result { result })
                }
                Request::PageCall {
                    method,
                    params,
                    conversation: None,
                    ..
                } => {
                    let result = page::user_call(&method, params, &port).await?;
                    Ok(Reply::Result { result })
                }
                Request::PageState { .. } => Ok(Reply::State {
                    state: page::state(&port).await?,
                }),
                // The user closed a device's tab. The plugin adds the
                // kind's tabs itself, for each device the conversation
                // opens, by the agent's command or the user's Open.
                Request::TabClosed {
                    conversation, tab, ..
                } => {
                    self.work.removed(&conversation, &port, &tab).await?;
                    Ok(Reply::Done)
                }
                Request::PackageMessage {
                    conversation,
                    message,
                    ..
                } => {
                    let MobileMessage {
                        devices: DevicesChange::Changed,
                    } = serde_json::from_value(message).map_err(|error| {
                        PluginError::failed(format!("the mobile package's message does not decode: {error}"))
                    })?;
                    self.work.sync(&conversation, &port).await?;
                    port.changed(Scope::Conversation).await?;
                    Ok(Reply::Done)
                }
                // What the package kept on a device ended without its word, as
                // when the runner restarted: the device's resident takes its open
                // devices back, which listing them starts, and the tabs follow
                // what it lists.
                Request::PackageLost { conversation, .. } => {
                    self.work.sync(&conversation, &port).await?;
                    port.changed(Scope::Conversation).await?;
                    Ok(Reply::Done)
                }
                Request::Context { .. } => Err(PluginError::undeclared("context source")),
                Request::ProjectSearch { .. } => Err(PluginError::undeclared("project search")),
                Request::WorkingDirectorySearch { .. } => Err(PluginError::undeclared("working directory search")),
                Request::HomeSearch { .. } => Err(PluginError::undeclared("home search")),
                Request::ReplyBlocks { .. } | Request::ReplyBlockDocument { .. } | Request::SourceBlock { .. } => {
                    Err(PluginError::undeclared("reply blocks"))
                }
                Request::ConversationRunning { .. } => Err(PluginError::undeclared("running")),
                Request::Starter { .. } => Err(PluginError::undeclared("starter messages")),
                Request::Opened { .. } => Err(PluginError::undeclared("opened")),
                Request::BeforeCommand { .. } => Err(PluginError::undeclared("before command")),
                Request::BeforeRun { .. } => Err(PluginError::undeclared("before run")),
                Request::Subagents { .. } => Err(PluginError::undeclared("subagents")),
                Request::ReadableHistory { .. } => Err(PluginError::undeclared("readable history")),
                Request::ShellDevice { .. } => Err(PluginError::undeclared("shell device")),
                Request::ConversationCreated { .. }
                | Request::ConversationDeleted { .. }
                | Request::ConversationForked { .. }
                | Request::ConversationMoved { .. } => {
                    Err(PluginError::undeclared("conversations"))
                }
            }
        })
    }
}
