//! The server's plugins, in registration order. `xtask contracts` reads their
//! page manifests from the same list without compiling the server. A program
//! running its own cores chooses from `built-in-plugins` alone.

use std::path::Path;

use jush_built_in_plugins::Skills;
use jush_plugin_interface::PluginFactory;

/// The plugins of the server whose data is under `data_dir`. Devices comes
/// first so its context follows the core's about the agent's device.
pub fn builtin(data_dir: &Path) -> Vec<Box<dyn PluginFactory>> {
    let skills = Skills::new(data_dir.join("tmp/skill-fetches")).with_workspaces();
    let mut plugins: Vec<Box<dyn PluginFactory>> = vec![Box::new(jush_plugin_devices::Devices::new())];
    plugins.extend(jush_built_in_plugins::plugins(skills, jush_built_in_plugins::Subagents::fixed()));
    plugins.push(Box::new(jush_plugin_file_browser::FileBrowser::new()));
    plugins.push(Box::new(jush_plugin_conversations::Conversations::new()));
    plugins.push(Box::new(jush_plugin_providers::Providers::new()));
    plugins.push(Box::new(jush_plugin_instructions::Instructions::new()));
    plugins.push(Box::new(jush_plugin_pins::Pins::new()));
    plugins.push(Box::new(jush_plugin_workflows::Workflows::new()));
    plugins.push(Box::new(jush_plugin_persistent_mode::PersistentMode::new()));
    plugins.push(Box::new(jush_plugin_credentials::Credentials::new()));
    plugins.push(Box::new(jush_plugin_schedules::Schedules::new()));
    plugins.push(Box::new(jush_plugin_notifications::Notifications::new()));
    plugins
}
