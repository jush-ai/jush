//! The command set every node starts from: the `jush` root with the product's
//! groups and the plugins' groups, and the plugins' roots, each `rpc` leaf
//! served by a handler that forwards the call to its plugin as a command
//! request.
//!
//! A plugin of this repository adds named groups to `jush`. A plugin from
//! outside it adds root commands of its own, such as `jira`, never a group of
//! `jush`. The groups of the agent runtime and the product are taken.
//!
//! Every registered plugin is checked against every other, so any set of them a
//! user turns on is free of conflicts and a conflict is never found while a
//! conversation runs.
//!
//! A group with a `native` leaf whose package or operation the startup catalog
//! does not serve is left out whole, and the log says which. So a plugin needs
//! no check of its own for a deployment without, say, a browser release.

use std::collections::BTreeMap;
use std::rc::Rc;

use jush_command_declarations::Node;
use jush_device_interface::{
    CommandList, CommandSet, Declared, GroupBuilder, RpcError, RpcHandler, RpcInvocation, RpcPort,
};
use jush_plugin_interface::{JUSH_ROOT, JUSH_SUMMARY, Feature, Placement, Reply, Request};
use jush_web_api_protocol::ids::ConversationId;
use futures_util::future::LocalBoxFuture;

use crate::features::narrow;
use crate::user::Shared;
use crate::{Registry, RegistryError};

/// The `jush` groups the agent runtime and the product own.
pub(crate) const TAKEN_GROUPS: &[&str] = &["agent", "shell", "device", "attachment", "conversation"];

/// The command set of the plugins of `registry` that `include` takes, by
/// their index, each in the version `versions` names of it by its id or
/// the current one ([`Registry::chosen`]), narrowed to the features of
/// each that `on` takes (`crate::features`), whose `rpc` leaves `user`'s
/// instances serve; without them, as the startup check composes it, a call
/// is refused.
pub(crate) fn compose(
    registry: &Registry,
    user: Option<&Rc<Shared>>,
    product: Vec<GroupBuilder>,
    versions: &BTreeMap<String, String>,
    include: impl Fn(usize) -> bool,
    on: impl Fn(usize, &Feature) -> bool,
) -> Result<CommandSet, RegistryError> {
    let mut set = CommandSet::new();
    let mut jush = !product.is_empty();
    if jush {
        let root = product.into_iter().fold(
            GroupBuilder::new(JUSH_ROOT, JUSH_SUMMARY),
            GroupBuilder::group,
        );
        set.register(root)
            .expect("the product's groups are a valid `jush` root");
    }
    for (index, registered) in registry.chosen(versions) {
        let manifest = registered.factory.manifest();
        if !include(index) {
            if user.is_some() && jush {
                for commands in &registered.commands {
                    if commands.placement == Placement::Jush {
                        let _ = set.disable_subcommand(
                            &[JUSH_ROOT],
                            commands.tree.name(),
                            "disabled in Settings > Plugins",
                        );
                    }
                }
            }
            continue;
        }
        let features = &manifest.features;
        let feature_reason = format!("disabled in Settings > {}", manifest.name);
        for commands in &registered.commands {
            let Some(mut tree) = narrow(
                &commands.tree,
                features,
                |feature| on(index, feature),
                user.map(|_| feature_reason.as_str()),
            ) else {
                if user.is_some() && jush && commands.placement == Placement::Jush {
                    let _ = set.disable_subcommand(
                        &[JUSH_ROOT],
                        commands.tree.name(),
                        feature_reason.as_str(),
                    );
                }
                continue;
            };
            // User toolsets omit toggleable plugin groups from the static
            // system prompt index; they reach the model through appended
            // `capabilities` context blocks instead. Startup checks keep the
            // declared index entries so registration still validates them.
            if user.is_some()
                && let Node::Group(group) = &mut tree
            {
                group.index_entry = Some(String::new());
            }
            let strip = match commands.placement {
                Placement::Jush => 1,
                Placement::Root => 0,
            };
            let handler = Rc::new(Forward {
                user: user.cloned(),
                plugin: index,
                strip,
            });
            let served = Declared::served(tree, handler);
            let registered_tree = match commands.placement {
                Placement::Root => set.register(served),
                Placement::Jush if jush => set.graft(&[JUSH_ROOT], served),
                Placement::Jush => {
                    jush = true;
                    set.register(GroupBuilder::new(JUSH_ROOT, JUSH_SUMMARY).child(served))
                }
            };
            registered_tree.map_err(|error| RegistryError::Commands {
                plugin: registered.id().clone(),
                error,
            })?;
        }
    }
    Ok(set)
}

/// One active plugin command group for the appended `capabilities` context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginCapability {
    pub id: String,
    pub label: String,
    pub text: String,
}

/// The active plugin command entries narrowed by `include` and `on`, and to
/// `list` as a conversation's toolset is, sorted by command path so the
/// rendered `<capabilities>` block is deterministic.
pub(crate) fn capabilities(
    registry: &Registry,
    versions: &BTreeMap<String, String>,
    include: impl Fn(usize) -> bool,
    on: impl Fn(usize, &Feature) -> bool,
    list: Option<&CommandList>,
) -> Vec<PluginCapability> {
    let mut entries = Vec::new();
    for (index, registered) in registry.chosen(versions) {
        if !include(index) {
            continue;
        }
        let features = &registered.factory.manifest().features;
        for commands in &registered.commands {
            let Some(tree) = narrow(&commands.tree, features, |feature| on(index, feature), None)
            else {
                continue;
            };
            let tree = match list {
                Some(list) => match list.narrowed(&tree, commands.placement == Placement::Jush) {
                    Some(tree) => tree,
                    None => continue,
                },
                None => tree,
            };
            let Node::Group(group) = tree else {
                continue;
            };
            let Some(entry) = group.index_entry.as_deref().filter(|entry| !entry.is_empty()) else {
                continue;
            };
            let label = match commands.placement {
                Placement::Jush => format!("{JUSH_ROOT} {}", group.name),
                Placement::Root => group.name.clone(),
            };
            let text = format!("- {label}: {entry}");
            entries.push(PluginCapability {
                id: format!("plugin:{label}"),
                label,
                text,
            });
        }
    }
    entries.sort_by(|left, right| left.label.cmp(&right.label));
    entries
}

/// Forwards an `rpc` call to its plugin, its path from the plugin's own
/// tree, and the plugin's port operations to the call's port and the
/// user's plugin host.
struct Forward {
    user: Option<Rc<Shared>>,
    plugin: usize,
    /// How many names of the path come before the plugin's tree.
    strip: usize,
}

impl RpcHandler for Forward {
    fn call(
        &self,
        mut invocation: RpcInvocation,
        port: RpcPort,
    ) -> LocalBoxFuture<'_, Result<u8, RpcError>> {
        Box::pin(async move {
            let Some(user) = &self.user else {
                return Err(RpcError::Failed(
                    "no plugin instance serves the startup check".into(),
                ));
            };
            invocation.path.drain(..self.strip);
            let conversation =
                ConversationId::try_from(invocation.context.conversation.as_str()).ok();
            let cancel = port.cancellation();
            let request = Request::Command {
                user: user.user.clone(),
                invocation: Box::new(invocation),
            };
            let reply = user
                .request(self.plugin, request, conversation, Some(port), cancel)
                .await?;
            match reply {
                Reply::Exit { code } => Ok(code),
                reply => Err(RpcError::Failed(format!(
                    "the plugin answered a command with {reply:?}"
                ))),
            }
        })
    }
}
