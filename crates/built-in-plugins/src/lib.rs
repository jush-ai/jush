//! The built-in plugins, one per plugin crate, in their order of registration.
//!
//! ```text
//! built-in-plugins --> jush-server   on in every core, with the server's own
//!                 \--> jush-core     each once a program adds it
//! ```
//!
//! The list is a crate of its own so that the core links no plugin: whoever
//! runs cores hands them theirs (`crates/core/src/services.rs`). The SDK
//! names each for a program (`packages/sdk/src/plugins.ts`). A plugin leaves a
//! release by leaving this list.

use jush_plugin_attachments::Attachments;
use jush_plugin_audio::Audio;
use jush_plugin_browser::Browser;
use jush_plugin_changes::Changes;
use jush_plugin_file::File;
use jush_plugin_image::Image;
use jush_plugin_interface::PluginFactory;
use jush_plugin_mobile::Mobile;
pub use jush_plugin_skills::Skills;
use jush_plugin_skydive::Skydive;
pub use jush_plugin_subagents::Subagents;
use jush_plugin_video::Video;
use jush_plugin_web::Web;
use jush_plugin_widget::Widgets;

/// The built-in plugins, with `skills`, which knows the user's workspaces
/// where there are any.
pub fn plugins(skills: Skills, subagents: Subagents) -> Vec<Box<dyn PluginFactory>> {
    vec![
        Box::new(File::new()),
        Box::new(Attachments::new()),
        Box::new(Browser::new()),
        Box::new(Mobile::new()),
        Box::new(Skydive::new()),
        Box::new(skills),
        Box::new(subagents),
        Box::new(Web::new()),
        Box::new(Image::new()),
        Box::new(Video::new()),
        Box::new(Audio::new()),
        Box::new(Widgets::new()),
        Box::new(Changes::new()),
    ]
}
