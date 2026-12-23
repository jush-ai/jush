//! The core's side of the conversations' device access
//! (`crates/core-device-access/src/access.rs`).
//!
//! It holds what device access needs of the core (`DeviceCore`), whose operations
//! the edge and the core's own work reach through `device_core`.

use std::rc::Rc;
use std::sync::Arc;

use jush_agent_store::Placement;
use jush_core_blobs::blobs::UserBlobs;
use jush_core_device_access::account_machines::AccountMachines;
use jush_core_device_access::device_commands::{DeviceFacts, PairOptions};
use jush_core_device_access::keeper::{Asks, DeviceHold, DeviceKeeper, StartError};
use jush_core_store::store::CoreStore;
use jush_core_store::conversation_index::ConversationChange;
use jush_core_store::StorageError;
use jush_core_store::conversations::ConversationDb;
use jush_core_device_access::{conversation_of, root_of};
use jush_core_device_access::transition::{ChangeRefusal, Switched};
use jush_core_sync::Part;
use jush_shared_types::NodeId;
use jush_core_device_access::DeviceCore;
use jush_core_device_access::access::Conversations;
use jush_core_device_access::plugin_files::{DirectorySets, PluginInstalls};
use jush_runner_client::{Pipes, RemoteDevice};
use jush_core_devices::devices::Devices;
use jush_core_devices::packages::Packages;
use jush_web_api_protocol::devices::{DeviceDto, InstallCommands};
use jush_core_devices::router::CommandRouter;
use jush_shared_types::Clock;
use jush_web_api_protocol::conversations::ConversationTarget;
use jush_web_api_protocol::ids::{ConversationId, DeviceId, UserId};
use futures_util::future::LocalBoxFuture;
use tokio_util::task::TaskTracker;

use super::Core;

impl DeviceCore for Core {
    fn user(&self) -> &UserId {
        &self.user
    }

    fn store(&self) -> &CoreStore {
        &self.store
    }

    fn clock(&self) -> &Arc<dyn Clock> {
        &self.services.clock
    }

    fn devices(&self) -> &Devices {
        &self.devices
    }

    fn pipes(&self) -> &Pipes {
        &self.pipes
    }

    fn commands(&self) -> &CommandRouter {
        &self.commands
    }

    fn conversations(&self) -> &Conversations {
        &self.conversations
    }

    fn blobs(&self) -> UserBlobs {
        self.services.blobs.for_user(&self.user)
    }

    fn conversation_db(&self, conversation: &ConversationId) -> ConversationDb {
        self.store().databases().db(conversation)
    }

    fn packages(&self) -> &dyn Packages {
        self.services.packages.as_ref()
    }

    fn pair<'a>(&'a self, code: &'a str, options: PairOptions) -> LocalBoxFuture<'a, Result<DeviceDto, String>> {
        self.starter().pair(code, options)
    }

    fn revoke_device(&self, device: DeviceId) -> LocalBoxFuture<'_, Result<Vec<String>, String>> {
        let core = Core::this(self);
        Box::pin(async move { core.remove_device(device).await.map_err(|error| error.to_string()) })
    }

    fn install_commands(&self) -> Option<InstallCommands> {
        self.starter().install_commands()
    }

    fn tasks(&self) -> &TaskTracker {
        &self.tasks
    }

    fn closed(&self) -> tokio_util::sync::WaitForCancellationFuture<'_> {
        Core::closed(self)
    }

    fn keeper(&self) -> Option<Rc<dyn DeviceKeeper>> {
        self.starter().keeper()
    }

    fn account_machines(&self) -> Option<Rc<dyn AccountMachines>> {
        self.starter().account_machines()
    }

    fn device_facts(&self) -> LocalBoxFuture<'_, Result<DeviceFacts, StorageError>> {
        self.starter().device_facts()
    }

    fn cloud_device(&self) -> LocalBoxFuture<'_, Result<DeviceId, String>> {
        self.starter().cloud_device()
    }

    fn this(&self) -> Rc<dyn DeviceCore> {
        Core::this(self)
    }

    fn agent_placements(&self, conversation: &ConversationId) -> Vec<Placement> {
        let Some(tree) = self.agent.tree(&root_of(conversation)) else {
            return Vec::new();
        };
        tree.nodes()
            .into_iter()
            .filter_map(|node| node.record().placement)
            .collect()
    }

    fn agent_changes(&self, conversation: &ConversationId) -> Option<tokio::sync::watch::Receiver<u64>> {
        self.agent.tree(&root_of(conversation)).map(|tree| tree.changes())
    }

    fn agent_works_on(&self, conversation: &ConversationId, node: &NodeId, device: &DeviceId) -> bool {
        self.agent
            .node(&root_of(conversation), node)
            .and_then(|node| node.record().placement)
            .and_then(|placement| placement.device)
            .is_some_and(|works_on| works_on == device.as_str())
    }

    fn track_idle(&self, conversation: &ConversationId) {
        Core::track_idle(self, conversation);
    }

    fn directory_sets(&self) -> LocalBoxFuture<'_, Result<DirectorySets, String>> {
        Box::pin(async move {
            self.plugins
                .directories()
                .await
                .map_err(|error| format!("the plugins' device directories cannot be read: {error}"))
        })
    }

    fn plugin_installs(&self) -> &PluginInstalls {
        &self.plugin_installs
    }

    fn device_scopes<'a>(&'a self, device: &'a DeviceId) -> LocalBoxFuture<'a, Result<Vec<String>, StorageError>> {
        self.starter().device_scopes(device)
    }

    fn transition<'a>(
        &'a self,
        conversation: &'a ConversationId,
        change: ConversationChange,
    ) -> LocalBoxFuture<'a, Result<(), ChangeRefusal>> {
        Box::pin(Core::transition(self, conversation, change))
    }

    fn summary_changed(&self, conversation: &ConversationId) {
        self.mark(Part::Conversation(conversation.clone()));
    }

    fn directory_renamed<'a>(
        &'a self,
        device: &'a DeviceId,
        from: &'a str,
        to: &'a str,
    ) -> LocalBoxFuture<'a, Result<(), StorageError>> {
        self.starter().directory_named(device, from, to)
    }

    fn directory_named(&self, conversations: Vec<ConversationId>) {
        if conversations.is_empty() {
            return;
        }
        let core = Core::this(self);
        self.tasks().spawn_local(async move {
            for conversation in &conversations {
                core.mark(Part::Conversation(conversation.clone()));
                // What it kept of its directory's files and instructions
                // where the directory was spelled otherwise is let go, and
                // its next request names the directory as it is now.
                core.project_files().release(conversation);
                core.agent().placement_changed(&root_of(conversation)).await;
            }
        });
    }

    fn move_conversation<'a>(
        &'a self,
        conversation: &'a ConversationId,
        to: ConversationTarget,
        cancel: &'a tokio_util::sync::CancellationToken,
    ) -> LocalBoxFuture<'a, Result<Option<Switched>, ChangeRefusal>> {
        Box::pin(Core::move_to(self, conversation, to, cancel))
    }

    fn agent_may_move(&self, conversation: &ConversationId, node: &NodeId) -> Result<(), String> {
        self.agent.may_move_agent(&root_of(conversation), node)
    }

    fn move_agent<'a>(
        &'a self,
        conversation: &'a ConversationId,
        node: &'a NodeId,
        placement: Placement,
    ) -> LocalBoxFuture<'a, Result<(), String>> {
        Box::pin(async move { self.agent.move_agent(&root_of(conversation), node, placement).await })
    }

    fn port_forwards(&self) -> LocalBoxFuture<'_, Result<Vec<jush_web_api_protocol::port_forwards::PortForwardDto>, String>> {
        Box::pin(async move { self.port_forward_list().await.map_err(|error| error.to_string()) })
    }

    fn add_port_forward(
        &self,
        patch: jush_web_api_protocol::port_forwards::PortForwardPatch,
    ) -> LocalBoxFuture<'_, Result<jush_web_api_protocol::port_forwards::PortForwardDto, String>> {
        Box::pin(async move { self.create_port_forward(patch).await.map_err(|error| error.to_string()) })
    }

    fn remove_port_forward(&self, id: jush_web_api_protocol::ids::PortForwardId) -> LocalBoxFuture<'_, Result<(), String>> {
        Box::pin(async move { Core::remove_port_forward(self, id).await.map_err(|error| error.to_string()) })
    }
}

impl Core {
    /// The core as its conversations' device access sees it, whose
    /// operations it is.
    pub fn device_core(&self) -> &(dyn DeviceCore + 'static) {
        self
    }
}

/// A device reached for work that is no conversation's, held while this lives.
pub struct ReachedDevice {
    /// Starts in the device's home.
    pub remote: RemoteDevice,
    pub home: Option<String>,
    _held: Option<DeviceHold>,
}

impl Core {
    /// `device` for work that is no conversation's, such as a program's
    /// script: past the wait for a runner that dropped, whoever runs the core
    /// starts it when it does that. None while no runner serves it.
    pub async fn reach_device(&self, device: &DeviceId) -> Result<Option<ReachedDevice>, StartError> {
        let keeper = self.starter().keeper().filter(|keeper| keeper.keeps(device));
        let Some(keeper) = keeper else {
            let remote = self.devices.device_access(device).await;
            return Ok(remote.map(|remote| ReachedDevice {
                remote,
                home: self.devices.home(device),
                _held: None,
            }));
        };
        if let Some(rest) = self.devices.returning(device) {
            self.devices.returned(device, rest).await;
        }
        let Some(held) = keeper.hold(device, Asks::Owner).await? else {
            return Ok(None);
        };
        let home = self.devices.home(device);
        let remote = self
            .devices
            .machine_device(device, home.clone().unwrap_or_default(), held.per_operation.clone());
        Ok(Some(ReachedDevice {
            remote,
            home,
            _held: Some(held),
        }))
    }

    /// The conversations with a live subagent that works on `device`
    /// (`crates/agent-server/src/node/mod.rs`): a runner's welcome names them
    /// among those the device holds, though their records may name another,
    /// and whoever stops the device counts them among those that use it.
    pub fn conversations_with_agents_on(&self, device: &DeviceId) -> Vec<ConversationId> {
        self.agent
            .live_roots()
            .into_iter()
            .filter(|root| {
                self.agent.tree(root).is_some_and(|tree| {
                    tree.nodes().iter().any(|node| {
                        node.record()
                            .placement
                            .is_some_and(|placement| placement.device.as_deref() == Some(device.as_str()))
                    })
                })
            })
            .map(|root| conversation_of(&root))
            .collect()
    }
}
