//! What the server gives each of its users' cores.

use std::collections::{BTreeSet, HashMap};
use std::rc::{Rc, Weak};
use std::sync::Arc;

use jush_agent_session::AskedEnd;
use jush_backend_product_store::projects::ProjectsChanged;
use jush_backend_cloud::CloudSide;
use jush_backend_cloud::user_core::{CloudOfCore, UserCloud};
use jush_core::control::Control;
use jush_core::extensions::Extensions;
use jush_core::pool::Opener;
use jush_core_store::store::CoreStore;
use jush_core_device_access::keeper::DeviceKeeper;
use jush_core_store::StorageError;
use jush_plugin_subagents::Runtime;
use jush_provider_registry::entry::ProviderEntry;
use jush_runner_client::DeviceLog;
use jush_runner_protocol::wire::LinkedWorktree;
use jush_shared_gates::SerialGate;
use jush_shared_types::{BlobRef, SentBy};
use jush_web_api_protocol::ids::{ConversationId, DeviceId, UserId};
use jush_web_api_protocol::push::PushMessage;
use jush_web_api_protocol::storage::{DeviceStorageReport, StorageRules};
use futures_util::future::{BoxFuture, LocalBoxFuture};

use crate::acp::ShownTurns;
use crate::devices::{self, DeviceSide};
use crate::list::{ConversationList, projects_changed};
use crate::page_notifications::PageNotifications;
use crate::port_forwards;
use crate::services::Services;
use jush_core::Core;
use crate::lent_media::LentJobs;
use jush_core::starter::Starter;
use jush_plugin_notifications::{Delivery, Notified, Reach};

/// What the server gives its pool: each user's store, opened with the user's
/// list at the user's first call, and the server's starter and side for each
/// user's core.
pub struct ServerOpener(pub Arc<Services>);

impl Opener for ServerOpener {
    fn store<'a>(&'a self, user: &'a UserId) -> BoxFuture<'a, Result<Option<CoreStore>, StorageError>> {
        Box::pin(async move {
            self.0.product_stores.of(user).await?;
            self.0.stores.of(user).await.map(Some)
        })
    }

    fn starter(&self, user: &UserId, core: Weak<Core>) -> Rc<dyn Starter> {
        Rc::new(ServerStarter::new(user.clone(), self.0.clone(), core))
    }

    fn extensions(&self, user: &UserId) -> Extensions {
        let list = self.0.product_stores.list(user);
        Extensions::default()
            .with(ServerSide::new(self.0.clone(), ConversationList::new(list.clone())))
            .with(CloudSide::new(self.0.control.clone(), list, self.0.cloud.clone()))
    }

    /// The owner of a machine of accounts: the master for the Subscriptions
    /// machine, which runs every user's accounts.
    fn device_holder<'a>(&'a self, device: &'a DeviceId) -> BoxFuture<'a, Result<Option<UserId>, StorageError>> {
        let holder = self.0.cloud.account_machine(device).map(|machine| machine.owner);
        Box::pin(std::future::ready(Ok(holder)))
    }
}

/// What the server gives one user's core.
pub struct ServerStarter {
    user: UserId,
    services: Arc<Services>,
    control: Rc<Runtime>,
    /// Weak: the core owns its starter.
    core: Weak<Core>,
}

impl ServerStarter {
    pub fn new(user: UserId, services: Arc<Services>, core: Weak<Core>) -> Self {
        let control = Rc::new(Runtime::new(core.clone(), services.product_stores.members(&user))
            .on_change(crate::list::pools::member_changed));
        Self { user, services, core, control }
    }

    /// The server's route `path` as it is reached from outside; none while
    /// the server's public URL is not known.
    fn below_public_url(&self, path: &str) -> Option<url::Url> {
        let public = self.services.public_url.get()?;
        format!("{}/{path}", public.url().as_str().trim_end_matches('/')).parse().ok()
    }

    /// What the server makes of a message of its schedules plugin: the
    /// owner of a URL schedule recorded before the schedule is written, so
    /// its first call finds its core, and forgotten with the schedule, with
    /// the count of its calls; a URL's address, under the server's public
    /// URL.
    async fn schedules_message(&self, message: serde_json::Value) -> Result<serde_json::Value, String> {
        use jush_plugin_schedules::ToServer;
        let message: ToServer = serde_json::from_value(message).map_err(|error| format!("the message does not read: {error}"))?;
        let core = self.core.upgrade().ok_or("the core is closing")?;
        use crate::list::schedules;
        use jush_conversation_list_protocol::encode;
        match message {
            ToServer::Commit { changes, secret } => Ok(encode(&schedules::commit(&core, changes, secret).await.map_err(|e| e.to_string())?)),
            ToServer::Target { conversation } => Ok(encode(&schedules::target(&core, conversation).await.map_err(|e| e.to_string())?)),
            ToServer::Receipt { conversation, id, unread, facts } => {
                Ok(encode(&schedules::receipt(&core, conversation, id, unread, facts).await.map_err(|e| e.to_string())?))
            }
            ToServer::Result { conversation, id } => Ok(encode(&schedules::result(&core, conversation, id).await?)),
            ToServer::Finish { source, end, to } => {
                Ok(encode(&schedules::finish(&core, source, end, to).await.map_err(|e| e.to_string())?))
            }
            ToServer::Owns { schedule } => {
                self.services
                    .control
                    .record_schedule_owner(schedule, self.user.clone())
                    .await
                    .map_err(|error| error.to_string())?;
                Ok(serde_json::Value::Null)
            }
            ToServer::Deleted { schedule } => {
                self.services.control.forget_schedule_owner(schedule.clone()).await.map_err(|error| error.to_string())?;
                self.services.hook_limits.forget(&schedule);
                Ok(serde_json::Value::Null)
            }
            ToServer::Address { schedule } => Ok(self
                .below_public_url(&format!("hooks/{schedule}"))
                .map_or(serde_json::Value::Null, |url| serde_json::Value::String(url.to_string()))),
        }
    }

    /// What the server makes of a message of its notifications plugin.
    async fn notifications_message(&self, message: serde_json::Value) -> Result<serde_json::Value, String> {
        use jush_plugin_notifications::ToServer;
        let message: ToServer = serde_json::from_value(message).map_err(|error| format!("the message does not read: {error}"))?;
        let answer = match message {
            ToServer::Notify { message, woken_by } => {
                let notified = self.notify(message).await.map_err(|error| error.to_string())?;
                if let Some(woken_by) = woken_by {
                    self.tell_notified(woken_by).await;
                }
                serde_json::to_value(notified)
            }
            ToServer::Reach {} => serde_json::to_value(self.reach().await.map_err(|error| error.to_string())?),
        };
        Ok(answer.expect("an answer encodes as JSON"))
    }

    /// The credentials plugin's request, which reaches the user as a
    /// notification; one of a conversation gone meanwhile reaches nobody.
    async fn credentials_message(&self, message: serde_json::Value) -> Result<serde_json::Value, String> {
        let asked: jush_plugin_credentials::Asked =
            serde_json::from_value(message).map_err(|error| format!("the message is no credential request: {error}"))?;
        let core = self.core.upgrade().ok_or("the core is closing")?;
        let row = ConversationList::of(&core).store().conversation(asked.conversation.clone()).await;
        if let Some(row) = row.map_err(|error| error.to_string())? {
            let message = PushMessage::CredentialRequest {
                conversation_id: asked.conversation,
                title: row.title,
                request: asked.request,
                name: asked.name,
            };
            self.notify(message).await.map_err(|error| error.to_string())?;
        }
        Ok(serde_json::Value::Null)
    }

    /// Sends `message` to the user's browsers, after the notifications before
    /// it.
    async fn notify(&self, message: PushMessage) -> Result<Notified, StorageError> {
        let Some(core) = self.core.upgrade() else {
            return Ok(Notified { marked: false, delivery: Delivery::Nowhere {} });
        };
        let side = ServerSide::of(&core);
        let in_use = side.pages.in_use();
        let recipients = side.recipients(&self.user, &message, &in_use).await?;
        let marked = match &message {
            PushMessage::Agent { conversation_id, .. } => {
                if let Some(shown) = ConversationList::of(&core).store().mark_notified(conversation_id.clone()).await? {
                    core.mark(jush_core_sync::Part::Conversation(shown));
                    true
                } else { false }
            }
            _ => false,
        };
        let delivery = match (recipients.now.len(), recipients.shown) {
            (0, 0) => Delivery::Nowhere {},
            (0, _) => Delivery::Shown {},
            (to, _) => Delivery::Sending { to },
        };
        ServerSide::deliver(&core, message, recipients);
        Ok(Notified { marked, delivery })
    }

    /// Tells the schedules plugin that an agent notified the user while it
    /// worked for its message `woken_by`, whose run ends as notified
    /// (`jush_plugin_schedules::FromServer::Notified`); another plugin's
    /// message needs nothing told.
    async fn tell_notified(&self, woken_by: SentBy) {
        let Some(core) = self.core.upgrade() else {
            return;
        };
        if woken_by.plugin != jush_plugin_schedules::PLUGIN {
            return;
        }
        let told = jush_plugin_schedules::FromServer::Notified { facts: woken_by.facts };
        let told = serde_json::to_value(told).expect("a message encodes as JSON");
        if let Err(error) = core.plugins().starter_message(jush_plugin_schedules::PLUGIN, told).await {
            tracing::warn!(event = "schedule_run.notified_not_told", user = %self.user, %error, "a run whose agent notified the user was not marked");
        }
    }

    /// Tells the pages and the runners what `changed` of the projects.
    fn told(&self, changed: ProjectsChanged) {
        if let Some(core) = self.core.upgrade() {
            projects_changed(&core, changed);
        }
    }

    /// How a notification reaches the user now.
    async fn reach(&self) -> Result<Reach, StorageError> {
        let subscriptions = self.services.push.subscriptions(self.user.clone()).await?;
        Ok(Reach {
            browsers: subscriptions.len(),
            agent_notifies: subscriptions
                .iter()
                .filter(|subscription| subscription.events.agent_notifies)
                .count(),
        })
    }
}

/// What the server keeps in each of its users' cores for its own work on
/// them.
pub struct ServerSide {
    pub(crate) services: Arc<Services>,
    /// The user's list of conversations.
    pub(crate) list: ConversationList,
    /// What the server keeps of the user's devices while the core lives.
    pub(crate) devices: DeviceSide,
    /// The user's open pages, which decide where a notification goes.
    pub(crate) pages: PageNotifications,
    /// The media jobs of the user's entries lent to other servers.
    pub(crate) lent_jobs: LentJobs,
    /// The turns ACP clients show.
    pub(crate) shown_turns: ShownTurns,
    /// Held by the command that changes the provider entries
    /// (`plugin_providers.rs`).
    pub(crate) provider_changes: SerialGate,
    /// Held while the core is given the port forwards that run
    /// (`port_forwards.rs`).
    pub(crate) forwards_given: SerialGate,
}

impl ServerSide {
    pub fn new(services: Arc<Services>, list: ConversationList) -> Self {
        Self {
            services,
            list,
            devices: DeviceSide::default(),
            pages: PageNotifications::default(),
            lent_jobs: LentJobs::default(),
            shown_turns: ShownTurns::default(),
            provider_changes: SerialGate::new(),
            forwards_given: SerialGate::new(),
        }
    }

    /// The server's side of `core`, which the server started.
    pub fn of(core: &Core) -> &Self {
        core.extension()
            .expect("the server starts each of its cores with its side")
    }
}

/// The server's services, as its work on a core reaches them.
pub trait ServerCore {
    fn server_services(&self) -> &Arc<Services>;
}

impl ServerCore for Core {
    fn server_services(&self) -> &Arc<Services> {
        &ServerSide::of(self).services
    }
}

impl Starter for ServerStarter {
    fn control(&self) -> Rc<dyn Control> { self.control.clone() }

    fn hold_for_delivery<'a>(
        &'a self, id: &'a ConversationId,
    ) -> LocalBoxFuture<'a, Result<Option<jush_shared_gates::GateLease>, String>> {
        Box::pin(async move {
            let core = self.core.upgrade().ok_or("the backend is shutting down")?;
            ConversationList::of(&core).hold_for_delivery(&core, id).await
        })
    }

    fn metadata<'a>(
        &'a self, id: &'a ConversationId,
    ) -> LocalBoxFuture<'a, Result<jush_core::starter::HostMetadata, StorageError>> {
        Box::pin(async move {
            let core = self.core.upgrade().ok_or(StorageError::Closed)?;
            crate::list::pools::metadata(&core, id).await
        })
    }

    fn opened(&self) -> LocalBoxFuture<'_, ()> {
        Box::pin(async move {
            let Some(core) = self.core.upgrade() else { return };
            crate::list::pools::follow(&core);
            if let Err(error) = port_forwards::give(&core).await {
                // They run from the next change on.
                tracing::error!(event = "port_forwards.read_failed", user = %self.user, error = &error as &dyn std::error::Error, "the core was not given the user's port forwards");
            }
        })
    }

    fn keeper(&self) -> Option<Rc<dyn DeviceKeeper>> {
        Some(Rc::new(UserCloud(self.core.upgrade()?)))
    }

    /// A machine of the account's own goes once no account is on it.
    fn account_left<'a>(&'a self, _: &'a DeviceId) -> LocalBoxFuture<'a, ()> {
        Box::pin(async move {
            if let Some(core) = self.core.upgrade() {
                core.cloud_core().sweep_account_machines().await;
            }
        })
    }

    fn storage_rules(&self) -> LocalBoxFuture<'_, Result<StorageRules, StorageError>> {
        Box::pin(async move {
            let preferences = self.services.product_stores.of(&self.user).await?.preferences().await?;
            Ok(preferences.storage.unwrap_or_default())
        })
    }

    fn storage_reported(&self, device: &DeviceId, report: DeviceStorageReport) {
        let Some(core) = self.core.upgrade() else {
            return;
        };
        let (store, device) = (ConversationList::of(&core).store().clone(), device.clone());
        core.tasks().spawn_local(async move {
            if let Err(error) = store.store_storage_report(device.clone(), report).await {
                tracing::warn!(event = "device_storage.store_failed", device_id = %device, error = &error as &dyn std::error::Error, "a device's storage report was not kept");
            }
        });
    }

    fn device_connected<'a>(&'a self, device: &'a DeviceId) -> LocalBoxFuture<'a, ()> {
        Box::pin(async move {
            if let Some(core) = self.core.upgrade() {
                devices::connected(&core, device).await;
            }
        })
    }

    fn device_left(&self, device: &DeviceId) {
        if let Some(core) = self.core.upgrade() {
            devices::left(&core, device);
        }
    }

    fn sign_in_return(&self, plugin: &str) -> Option<url::Url> {
        self.below_public_url(&format!("api/plugins/{plugin}/oauth/callback"))
    }

    fn device_log(&self, device: &DeviceId) -> Option<Rc<dyn DeviceLog>> {
        Some(Rc::new(DeviceLines {
            log: self.services.log.clone(),
            device: device.to_string(),
            user: self.user.clone(),
        }))
    }

    /// The names it answers are the projects' on the device, which go with
    /// it.
    fn device_removed<'a>(&'a self, device: &'a DeviceId) -> LocalBoxFuture<'a, Result<Vec<String>, StorageError>> {
        Box::pin(async move {
            match self.core.upgrade() {
                Some(core) => devices::removed(&core, device).await,
                None => Err(StorageError::Closed),
            }
        })
    }

    fn directory_named<'a>(
        &'a self,
        device: &'a DeviceId,
        from: &'a str,
        to: &'a str,
    ) -> LocalBoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            let list = self.services.product_stores.of(&self.user).await?;
            let changed = list.rename_directory(device.clone(), from.to_owned(), to.to_owned()).await?;
            self.told(changed);
            Ok(())
        })
    }

    /// The projects' directories.
    fn followed_directories(&self) -> LocalBoxFuture<'_, Result<HashMap<DeviceId, BTreeSet<String>>, StorageError>> {
        Box::pin(async move {
            Ok(self.services.product_stores.of(&self.user).await?.project_directories().await?.into_iter().collect())
        })
    }

    fn worktrees_reported<'a>(
        &'a self,
        device: &'a DeviceId,
        directory: String,
        worktrees: Vec<LinkedWorktree>,
    ) -> LocalBoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            let list = self.services.product_stores.of(&self.user).await?;
            let worktrees = worktrees.into_iter().map(|worktree| (worktree.name, worktree.path)).collect();
            let changed = list.store_worktrees(device.clone(), directory, worktrees).await?;
            self.told(changed);
            Ok(())
        })
    }

    /// The workspaces of the conversations that reach the device.
    fn device_scopes<'a>(&'a self, device: &'a DeviceId) -> LocalBoxFuture<'a, Result<Vec<String>, StorageError>> {
        Box::pin(async move {
            let conversations = self.services.stores.of(&self.user).await?.conversations_on(device.clone()).await?;
            let workspaces = self.services.product_stores.of(&self.user).await?.workspaces_of(conversations).await?;
            Ok(workspaces.into_iter().map(|workspace| workspace.to_string()).collect())
        })
    }

    fn named_blobs(&self) -> LocalBoxFuture<'_, Result<Vec<BlobRef>, StorageError>> {
        Box::pin(async move { self.services.product_stores.of(&self.user).await?.named_blobs().await })
    }

    fn conversation_deleted<'a>(&'a self, id: &'a ConversationId) -> LocalBoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            if let Some(core) = self.core.upgrade() {
                ConversationList::of(&core).stop(id);
            }
            self.services.control.remove_shares_of(self.user.clone(), id.clone()).await?;
            self.services.product_stores.of(&self.user).await?.remove_conversation(id.clone()).await
        })
    }

    /// A turn that an ACP client shows is the client's, as a page in front of
    /// the user shows it.
    fn unshown(&self, conversation: &ConversationId, ends: Vec<AskedEnd>) -> Option<AskedEnd> {
        match self.core.upgrade() {
            Some(core) => ShownTurns::of(&core).unshown(conversation, ends),
            None => ends.into_iter().last(),
        }
    }

    fn provider_deleted<'a>(&'a self, entry: &'a ProviderEntry) -> LocalBoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            let lent = self.services.lent_keys(entry).await?;
            self.services.control.delete_share_keys_of(entry.owner.clone(), entry.id.clone()).await?;
            self.services.end_lending(&lent);
            Ok(())
        })
    }

    /// The server answers its own plugins alone: the notifications plugin's
    /// messages and the credentials plugin's requests reach the user's
    /// browsers, the schedules plugin names the owners of its URLs and asks
    /// their addresses, the conversations plugin reads and changes the
    /// conversation list, the providers plugin the provider entries, and the
    /// devices plugin the user's devices and port forwards. Any of them may ask
    /// how the list shows a conversation.
    fn plugin_message<'a>(&'a self, plugin: &'a str, message: serde_json::Value) -> LocalBoxFuture<'a, Result<serde_json::Value, String>> {
        use jush_conversation_list_protocol::ListAsk;
        use serde::Deserialize as _;

        Box::pin(async move {
            if let Ok(ask) = ListAsk::deserialize(&message) {
                let core = self.core.upgrade().ok_or("the core is closing")?;
                return crate::list::plugin::asked(&core, ask).await;
            }
            match plugin {
                jush_plugin_notifications::PLUGIN => self.notifications_message(message).await,
                jush_plugin_credentials::PLUGIN => self.credentials_message(message).await,
                jush_plugin_schedules::PLUGIN => self.schedules_message(message).await,
                jush_plugin_workflows::PLUGIN => {
                    let core = self.core.upgrade().ok_or("the core is closing")?;
                    let request = serde_json::from_value(message).map_err(|error| format!("the message does not read: {error}"))?;
                    crate::list::pools::answer(&core, request).await
                }
                jush_plugin_conversations::PLUGIN => {
                    let core = self.core.upgrade().ok_or("the core is closing")?;
                    let message =
                        serde_json::from_value(message).map_err(|error| format!("the message does not read: {error}"))?;
                    crate::list::plugin::answer(&core, message).await
                }
                jush_plugin_providers::PLUGIN => {
                    let core = self.core.upgrade().ok_or("the core is closing")?;
                    let message =
                        serde_json::from_value(message).map_err(|error| format!("the message does not read: {error}"))?;
                    crate::plugin_providers::answer(&core, message).await
                }
                jush_plugin_devices::PLUGIN => {
                    let core = self.core.upgrade().ok_or("the core is closing")?;
                    let message =
                        serde_json::from_value(message).map_err(|error| format!("the message does not read: {error}"))?;
                    crate::plugin_devices::answer(&core, message).await
                }
                plugin => Err(format!("the server takes no message from the plugin \"{plugin}\"")),
            }
        })
    }

    fn closing(&self) -> LocalBoxFuture<'_, ()> {
        // The requests for titles and suggested replies stop, and no device
        // expires; the server keeps no other work of its own on the core.
        if let Some(core) = self.core.upgrade() {
            let side = ServerSide::of(&core);
            side.list.close();
            side.devices.close();
        }
        Box::pin(std::future::ready(()))
    }
}

/// One device's runner lines, stored in the server's log under the device's
/// ID.
struct DeviceLines {
    log: jush_backend_database::server_log::ServerLog,
    device: String,
    /// The device's owner, whose lines they are.
    user: UserId,
}

impl DeviceLog for DeviceLines {
    fn since(&self) -> LocalBoxFuture<'static, Option<u64>> {
        let log = self.log.clone();
        let device = self.device.clone();
        Box::pin(async move { log.device_since(&device).await })
    }

    fn store(&self, lines: Vec<jush_runner_protocol::wire::DeviceLogLine>, missed: u64) {
        self.log.store_device(&self.device, self.user.as_str(), lines, missed);
    }
}
