//! The `skydive` plugin (`crates/plugin-skydive/command/src/lib.rs`).
//!
//! The plugin holds:
//!
//! - the `jush skydive` group, every leaf bound to an operation of the
//!   `jush.skydive` command package, which runs it on the device;
//! - the answers to the package's offers: it hands each to the Providers
//!   service, which sends it with the subscription's sign-in (`offers.rs`);
//! - the package's notices for the agent, which wake it (`notices.rs`);
//! - the `skydive` user stream of a task's window, and the methods behind the
//!   window's controls;
//! - the `skydive` kind's tabs on the backend, one for each task's window,
//!   which close once the conversation stops running (`tabs.rs`).
//!
//! It knows no browser and no simulator: a task names its screen by an
//! address that only the package on the device reads.

mod commands;
mod notices;
mod offers;
pub mod page;
pub mod reason;
mod tabs;

use std::rc::Rc;
use std::time::Duration;

use futures_util::future::LocalBoxFuture;
use jush_command_declarations::NativeOperation;
use jush_command_package_skydive_protocol::{PACKAGE, live, skydive::SkydiveMessage};
use jush_plugin_interface::{
    CommandPlugin, Manifest, Placement, Plugin, PluginError, PluginFactory, PluginId, PluginPort, Reply, Request,
    Stops, Stream,
};

/// The name of a window's user stream.
pub const STREAM: &str = "skydive";

/// The plugin's factory.
pub struct Skydive {
    manifest: Manifest,
}

impl Skydive {
    pub fn new() -> Self {
        let mut manifest = Manifest::new(
            PluginId::try_from("skydive").expect("a valid plugin id"),
            "Skydive",
            "Lets the agent hand a task on a screen to Skydive, Codex's real-time operator, while you watch it in its window. It uses your ChatGPT subscription.",
        );
        manifest.commands = commands().manifest_commands();
        manifest.streams = vec![live_stream()];
        manifest.page = Some(page::page());
        manifest.running = true;
        Self { manifest }
    }
}

impl Default for Skydive {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginFactory for Skydive {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn instance(&self) -> Rc<dyn Plugin> {
        Rc::new(Instance {
            commands: commands(),
            work: tabs::Work::default(),
            offers: offers::Offers::default(),
            stops: Stops::default(),
        })
    }
}

/// A window's user stream, with the notice code its two ends share.
fn live_stream() -> Stream {
    let operation = NativeOperation { package: PACKAGE.into(), operation: live::OPERATION.into() };
    Stream::new::<live::LiveModuleMessage, live::LiveViewerMessage>(STREAM, operation).constant(
        "LIVE_PICTURE_FAILED",
        "A notice's code when the device could not code the picture.",
        live::PICTURE_FAILED,
    )
}

/// The plugin's `jush skydive` group.
fn commands() -> CommandPlugin {
    CommandPlugin::new(Placement::Jush, vec![commands::skydive_group()]).expect("the skydive group is a valid declaration")
}

/// One user's skydive plugin: its commands are all native, so only its page
/// calls, its kind's tabs, the package's messages and whether each
/// conversation runs reach it.
struct Instance {
    commands: CommandPlugin,
    work: tabs::Work,
    offers: offers::Offers,
    stops: Stops,
}

impl Plugin for Instance {
    fn call(&self, request: Request, port: PluginPort) -> LocalBoxFuture<'_, Result<Reply, PluginError>> {
        Box::pin(async move {
            match request {
                Request::Command { invocation, .. } => self.commands.command(*invocation, &port).await,
                Request::PageCall { method, params, conversation: Some(_), .. } => {
                    let result = page::call(&method, params, &port).await?;
                    Ok(Reply::Result { result })
                }
                Request::PageCall { conversation: None, .. } => Err(PluginError::undeclared("user method")),
                // The user closed a task's window, which stops the task.
                Request::TabClosed { conversation, tab, .. } => {
                    self.work.removed(&conversation, &port, &tab).await;
                    Ok(Reply::Done)
                }
                Request::PackageMessage { conversation, message, .. } => {
                    let SkydiveMessage { offering, notifying } = serde_json::from_value(message).map_err(|error| {
                        PluginError::failed(format!("the skydive package's message does not decode: {error}"))
                    })?;
                    let (synced, answered, told) = futures_util::join!(
                        self.work.sync(&conversation, &port),
                        futures_util::future::join_all(offering.iter().map(|task| self.offers.answer(task, &port))),
                        futures_util::future::join_all(notifying.iter().map(|task| notices::tell(task, &port))),
                    );
                    synced?;
                    answered.into_iter().chain(told).collect::<Result<Vec<()>, _>>()?;
                    Ok(Reply::Done)
                }
                // The user reads an ended task's words in the conversation,
                // so its window goes at once.
                Request::ConversationRunning { conversation, running, .. } => {
                    self.stops.changed(&conversation, running, Duration::ZERO, async || tabs::tidy(&port).await).await;
                    Ok(Reply::Done)
                }
                // The device's program ended, and its tasks' connections with
                // it: the next one reads the tasks from their files.
                Request::PackageLost { conversation, .. } => {
                    self.work.sync(&conversation, &port).await?;
                    Ok(Reply::Done)
                }
                Request::PageState { .. } => Err(PluginError::undeclared("page state")),
                Request::Context { .. } => Err(PluginError::undeclared("context source")),
                Request::ProjectSearch { .. } => Err(PluginError::undeclared("project search")),
                Request::HomeSearch { .. } => Err(PluginError::undeclared("home search")),
                Request::ReplyBlocks { .. } | Request::ReplyBlockDocument { .. } | Request::SourceBlock { .. } => {
                    Err(PluginError::undeclared("reply blocks"))
                }
                Request::ConversationDeleted { .. } | Request::ConversationForked { .. } => {
                    Err(PluginError::undeclared("conversations"))
                }
            }
        })
    }
}
