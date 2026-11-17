//! The `file-browser` plugin: its identity, its page package, and the
//! `device-file`, `attachment` and `media` tab kinds its page shows.
//!
//! Its page, `@jush-agent/plugin-file-browser`, shows:
//!
//! - the Files window's File view over the product's file routes
//!   (`crates/xtask/src/contracts/registry.rs`);
//! - a file of another device the conversation reaches in a tab of the
//!   `device-file` kind, which the page opens for a link that names the
//!   device;
//! - an attachment's stored copy in a tab of the `attachment` kind, which the
//!   page opens for an attachment block's card;
//! - the conversation's pictures and videos in its one tab of the `media`
//!   kind, which the page opens for a picture or a video of the conversation.

use std::rc::Rc;

use jush_plugin_interface::UserId;
use jush_plugin_interface::{
    Manifest, NoRequests, Page, Plugin, PluginError, PluginFactory, PluginId, PluginPort, Reply,
    Request,
};
use futures_util::future::LocalBoxFuture;

/// The tab kind of a file of another device, whose tabs the backend keeps.
const DEVICE_FILE_KIND: &str = "device-file";

/// The tab kind of an attachment's tab, whose tabs the backend keeps.
const ATTACHMENT_KIND: &str = "attachment";

/// The tab kind of the Media tab, whose tab the backend keeps.
const MEDIA_KIND: &str = "media";

/// The plugin's factory.
pub struct FileBrowser {
    manifest: Manifest,
}

impl FileBrowser {
    pub fn new() -> Self {
        let mut manifest = Manifest::new(
            PluginId::try_from("file-browser").expect("a valid plugin id"),
            "File Browser",
            "Opens the conversation's files in the Files window to read them, with a tree of the working directory.",
        );
        manifest.page = Some(Page::new("@jush-agent/plugin-file-browser")
            .tab_kind(DEVICE_FILE_KIND)
            .tab_kind(ATTACHMENT_KIND)
            .tab_kind(MEDIA_KIND));
        Self { manifest }
    }
}

impl Default for FileBrowser {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginFactory for FileBrowser {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn instance(&self, _: &UserId) -> Rc<dyn Plugin> {
        Rc::new(Instance)
    }
}

/// One user's plugin. A tab of the `device-file`, `attachment` or `media`
/// kind the user removed needs nothing of it: the file and the attachment
/// stay where they are, and the tab held only which file of which device it
/// shows, where its copy loads from, or where its medium stands in the
/// conversation's series. Any other request is refused, as one to a plugin
/// that declares nothing else.
struct Instance;

impl Plugin for Instance {
    fn call(&self, request: Request, port: PluginPort) -> LocalBoxFuture<'_, Result<Reply, PluginError>> {
        match request {
            Request::TabClosed { .. } => Box::pin(async { Ok(Reply::Done) }),
            other => NoRequests.call(other, port),
        }
    }
}
