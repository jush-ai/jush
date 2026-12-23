//! The `widget` plugin: `jush widget`, and the widgets a reply shows in place.
//!
//! An agent writes an HTML page into `jush widget create`, which keeps it as
//! the user's next widget, `w1`, draws it with the device's browser light and
//! dark for the agent to see, and prints its ID. The reply places it on a
//! line of its own, `<widget id="w1" />`, and the page's reply block draws it
//! there in a sandboxed frame, the size its page declares
//! (`crates/plugin-widget/page/src/index.ts`).
//!
//! ```text
//!   agent ── jush widget create ──> plugin ── keeps ──> value w1 + blob
//!                                     │ draw, light and dark
//!                                     v
//!                        browser package on the device ──> two screenshots
//!   reply "<widget id="w1" />" ── its facts, frame and title, with the reply
//!                             └── page ── frames the widget's document
//! ```
//!
//! A Markdown document holds the same page in a fenced block `jush-widget`,
//! which its preview draws as the same block: the plugin reads the frame and
//! the title from the page it is sent and keeps nothing of it.

mod commands;
mod frame;
mod markup;
mod page;
mod store;
mod widget;

use std::rc::Rc;

use jush_plugin_interface::UserId;
use jush_plugin_interface::{
    CommandPlugin, Manifest, Page, Plugin, PluginError, PluginFactory, PluginFile, PluginId, PluginPort,
    Reply, Request,
};

pub use frame::{AspectRatio, FrameSize};
pub use widget::specimens;

/// The plugin's id, which the address of its files holds too.
const PLUGIN: &str = "widget";

/// The plugin's factory.
pub struct Widgets {
    manifest: Manifest,
}

impl Widgets {
    pub fn new() -> Self {
        let mut manifest = Manifest::new(
            PluginId::try_from(PLUGIN).expect("a valid plugin id"),
            "Widgets",
            "Agents put charts, diagrams and interactive pages into their replies with jush widget.",
        );
        manifest.commands = commands::manifest_commands(&commands::commands());
        manifest.conversations = true;
        manifest.page = Some(Page::new("@jush-agent/plugin-widget").source_block::<widget::WidgetFacts>("widget"));
        Self { manifest }
    }
}

impl Default for Widgets {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginFactory for Widgets {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn instance(&self, _: &UserId) -> Rc<dyn Plugin> {
        Rc::new(Instance(commands::commands()))
    }

    fn file(&self, name: &str) -> Option<PluginFile> {
        page::LIBRARIES
            .iter()
            .find(|library| library.name == name)
            .map(|library| library.file())
    }
}

/// One user's widget plugin; its values keep the widgets.
struct Instance(CommandPlugin);

impl Plugin for Instance {
    fn call(
        &self,
        request: Request,
        port: PluginPort,
    ) -> futures_util::future::LocalBoxFuture<'_, Result<Reply, PluginError>> {
        Box::pin(async move {
            match request {
                Request::Command { invocation, .. } => {
                    self.0.check(&invocation)?;
                    let code = match invocation.path.last().map(String::as_str) {
                        Some("create") => widget::create(&invocation, &port).await?,
                        Some("guide") => widget::guide(&invocation, &port).await?,
                        _ => {
                            return Err(PluginError::failed(format!(
                                "no command \"{}\"",
                                invocation.path.join(" ")
                            )));
                        }
                    };
                    Ok(Reply::Exit { code })
                }
                Request::ReplyBlocks { ids, .. } => Ok(Reply::ReplyBlocks {
                    facts: widget::facts(ids, &port).await?,
                }),
                Request::ReplyBlockDocument { id, conversation, .. } => Ok(Reply::ReplyBlockDocument {
                    document: widget::document(&id, conversation.as_ref().map(|conversation| conversation.as_str()), &port).await?,
                }),
                Request::SourceBlock { source, .. } => Ok(Reply::SourceBlock {
                    block: widget::source_block(&source)?,
                }),
                Request::PageCall { .. } => Err(PluginError::undeclared("method")),
                Request::PageState { .. } => Err(PluginError::undeclared("page state")),
                Request::TabClosed { .. } => Err(PluginError::undeclared("tab kind")),
                Request::Context { .. } => Err(PluginError::undeclared("context source")),
                Request::ProjectSearch { .. } => Err(PluginError::undeclared("project search")),
                Request::WorkingDirectorySearch { .. } => Err(PluginError::undeclared("working directory search")),
                Request::HomeSearch { .. } => Err(PluginError::undeclared("home search")),
                // The browser package it draws with keeps nothing of a
                // conversation's for it: what the package says is not its.
                Request::PackageMessage { .. } | Request::PackageLost { .. } => Ok(Reply::Done),
                Request::ConversationRunning { .. } => Err(PluginError::undeclared("running")),
                Request::Starter { .. } => Err(PluginError::undeclared("starter messages")),
                Request::Opened { .. } => Err(PluginError::undeclared("opened")),
                Request::BeforeCommand { .. } => Err(PluginError::undeclared("before command")),
                Request::BeforeRun { .. } => Err(PluginError::undeclared("before run")),
                Request::Subagents { .. } => Err(PluginError::undeclared("subagents")),
                Request::ReadableHistory { .. } => Err(PluginError::undeclared("readable history")),
                Request::ShellDevice { .. } => Err(PluginError::undeclared("shell device")),
                Request::ConversationDeleted { conversation, .. } => {
                    store::deleted(&port, conversation.as_str()).await?;
                    Ok(Reply::Done)
                }
                Request::ConversationForked { conversation, from, .. } => {
                    store::forked(&port, from.as_str(), conversation.as_str()).await?;
                    Ok(Reply::Done)
                }
                // A widget stays while its conversation is archived.
                Request::ConversationCreated { .. } | Request::ConversationMoved { .. } => Ok(Reply::Done),
            }
        })
    }
}
