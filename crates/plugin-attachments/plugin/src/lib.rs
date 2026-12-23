//! The `attachments` plugin: the `jush attachment` group, with which an agent
//! gives the user files of a device and fetches the files the user sent.
//!
//! `upload` copies files of the device into the conversation as attachments
//! `a1`, `a2`, …, which the agent's replies then deliver as
//! `<attachment id="a3" />` blocks. It returns no medium: the attachment is for
//! the user. `download` writes attachments, the user's or the agent's, on the
//! device. The model reads an image, a video, audio or a PDF from the message
//! that carries it, so it downloads a file only for a command that works on it.
//!
//! The conversation keeps the attachments, their numbers and their bytes; the
//! plugin asks for each copy through its port
//! (`crates/core-device-access/src/attachments.rs`).
//!
//! The plugin is fixed: every user has it on.

mod commands;

use std::rc::Rc;

use futures_util::future::LocalBoxFuture;
use jush_plugin_interface::{
    CommandPlugin, Manifest, Plugin, PluginError, PluginFactory, PluginId, PluginPort, Reply, Request, UserId,
};

/// The plugin's factory.
pub struct Attachments {
    manifest: Manifest,
}

impl Attachments {
    pub fn new() -> Self {
        let mut manifest = Manifest::new(
            PluginId::try_from("attachments").expect("a valid plugin id"),
            "Jush Attachment Commands",
            "Gives you files of a device in the conversation and fetches the files you sent, with jush attachment.",
        );
        manifest.commands = commands::commands().manifest_commands();
        manifest.fixed = true;
        Self { manifest }
    }
}

impl Default for Attachments {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginFactory for Attachments {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn instance(&self, _: &UserId) -> Rc<dyn Plugin> {
        Rc::new(Instance(commands::commands()))
    }
}

/// One user's plugin, which answers its commands with the request's whole
/// port and is asked nothing else.
struct Instance(CommandPlugin);

impl Plugin for Instance {
    fn call(&self, request: Request, port: PluginPort) -> LocalBoxFuture<'_, Result<Reply, PluginError>> {
        match request {
            Request::Command { invocation, .. } => Box::pin(async move {
                self.0.check(&invocation)?;
                Ok(Reply::Exit { code: commands::run(*invocation, &port).await? })
            }),
            request => self.0.call(request, port),
        }
    }
}
