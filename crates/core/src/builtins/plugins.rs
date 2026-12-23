//! The built-in plugins, one per plugin crate, in their order of registration.
//!
//! This is the list a program's process registers, and the server with its
//! own after it (`jush_backend::server_plugins`). A plugin leaves a release
//! by leaving this list.

use jush_plugin_attachments::Attachments;
use jush_plugin_audio::Audio;
use jush_plugin_browser::Browser;
use jush_plugin_changes::Changes;
use jush_plugin_file::File;
use jush_plugin_file_browser::FileBrowser;
use jush_plugin_image::Image;
use jush_plugin_video::Video;
use jush_plugin_interface::PluginFactory;
use jush_plugin_mobile::Mobile;
use jush_plugin_skills::Skills;
use jush_plugin_web::Web;
use jush_plugin_widget::Widgets;

/// The built-in plugins, with `skills`, which knows the user's workspaces
/// where there are any.
pub fn plugins(skills: Skills) -> Vec<Box<dyn PluginFactory>> {
    vec![
        Box::new(File::new()),
        Box::new(Attachments::new()),
        Box::new(Browser::new()),
        Box::new(Mobile::new()),
        Box::new(skills),
        Box::new(Web::new()),
        Box::new(Image::new()),
        Box::new(Video::new()),
        Box::new(Audio::new()),
        Box::new(Widgets::new()),
        Box::new(Changes::new()),
        Box::new(FileBrowser::new()),
    ]
}
