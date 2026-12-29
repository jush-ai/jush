//! The pruning of the agents' tabs: once a conversation stops running and
//! stays stopped for [`PRUNE_AFTER`], its browser on each device closes the
//! tabs its agents opened that the user did not make theirs
//! (`browser.tab.prune`).

use std::time::Duration;

use jush_plugin_interface::{PluginPort, Tidied};

/// How long a conversation stays stopped before its agents' tabs close: a
/// user who comes back to a finished turn within it still finds the pages
/// the agent left, and a conversation the user left alone does not keep a
/// tab bar full of them.
pub(crate) const PRUNE_AFTER: Duration = Duration::from_secs(30 * 60);

/// Prunes the conversation's tabs on each device; a page never closes while
/// the user looks at it, and is left then. A device whose browser has no tab
/// to prune, as most have none, is asked nothing.
pub(crate) async fn prune(port: &PluginPort) -> Tidied {
    let devices = match crate::page::prunable(port).await {
        Ok(devices) => devices,
        Err(error) => {
            tracing::info!(event = "browser_tabs.prune_failed", %error, "the browser's tabs were not read");
            return Tidied::Whole;
        }
    };
    let mut tidied = Tidied::Whole;
    for device in devices {
        match crate::page::prune(&port.on(device)).await {
            Ok(pruned) if pruned.watched.is_empty() => {}
            Ok(_) => tidied = Tidied::Left,
            // A browser on a stopped Cloud or an offline device is out of
            // reach; its tabs wait for the conversation's next stop.
            Err(failure) => {
                tracing::info!(event = "browser_tabs.prune_failed", %failure, "the agents' tabs were not pruned");
            }
        }
    }
    tidied
}
