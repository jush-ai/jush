//! What the server gives each of its users' cores.

use std::rc::{Rc, Weak};
use std::sync::Arc;

use jush_backend_cloud::CloudSide;
use jush_backend_cloud::user_core::UserCloud;
use jush_core::extensions::Extensions;
use jush_core::pool::Opener;
use jush_core_store::store::CoreStore;
use jush_core_device_access::cloud::CloudDevice;
use jush_core_devices::claims::ClaimOptions;
use jush_core_store::StorageError;
use jush_core_store::devices::DeviceRecord;
use jush_backend_runners::install::install_commands;
use jush_provider_registry::entry::ProviderEntry;
use jush_runner_client::DeviceLog;
use jush_shared_types::SentBy;
use jush_web_api_protocol::devices::{DeviceDto, InstallCommands};
use jush_web_api_protocol::ids::{ConversationId, DeviceId, UserId};
use jush_web_api_protocol::push::PushMessage;
use jush_web_api_protocol::conversations::ConversationShares;
use jush_web_api_protocol::shares::ConversationShare;
use futures_util::future::{BoxFuture, LocalBoxFuture};

use crate::page_notifications::PageNotifications;
use crate::services::Services;
use jush_core::Core;
use crate::lent_media::LentJobs;
use jush_core::starter::{Notified, Reach, Starter};

/// What the server gives its pool: each user's store, opened at the user's
/// first call, and the server's starter and side for each user's core.
pub struct ServerOpener(pub Arc<Services>);

impl Opener for ServerOpener {
    fn store<'a>(&'a self, user: &'a UserId) -> BoxFuture<'a, Result<Option<CoreStore>, StorageError>> {
        Box::pin(async move { self.0.stores.of(user).await.map(Some) })
    }

    fn starter(&self, user: &UserId, core: Weak<Core>) -> Rc<dyn Starter> {
        Rc::new(ServerStarter::new(user.clone(), self.0.clone(), core))
    }

    fn extensions(&self, _: &UserId) -> Extensions {
        Extensions::default()
            .with(ServerSide::new(self.0.clone()))
            .with(CloudSide::new(self.0.control.clone(), self.0.cloud.clone()))
    }
}

/// What the server gives one user's core.
pub struct ServerStarter {
    user: UserId,
    services: Arc<Services>,
    /// Weak: the core owns its starter.
    core: Weak<Core>,
}

impl ServerStarter {
    pub fn new(user: UserId, services: Arc<Services>, core: Weak<Core>) -> Self {
        Self { user, services, core }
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
        match message {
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
}

/// What the server keeps in each of its users' cores for its own work on
/// them.
pub struct ServerSide {
    pub(crate) services: Arc<Services>,
    /// The user's open pages, which decide where a notification goes.
    pub(crate) pages: PageNotifications,
    /// The media jobs of the user's entries lent to other servers.
    pub(crate) lent_jobs: LentJobs,
}

impl ServerSide {
    pub fn new(services: Arc<Services>) -> Self {
        Self {
            services,
            pages: PageNotifications::default(),
            lent_jobs: LentJobs::default(),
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
    fn cloud(&self) -> Option<Rc<dyn CloudDevice>> {
        Some(Rc::new(UserCloud(self.core.upgrade()?)))
    }

    fn cloud_network_limited(&self, device: &DeviceRecord) -> bool {
        jush_backend_cloud::isolation::network_policy_applies(&self.services.cloud, device.id.as_str())
    }

    fn pair<'a>(&'a self, code: &'a str, options: ClaimOptions) -> LocalBoxFuture<'a, Result<DeviceDto, String>> {
        Box::pin(async move {
            let core = self.core.upgrade().ok_or("the core is closing")?;
            self.services.claims.pair(core.store(), &self.user, code, options).await
        })
    }

    fn install_commands(&self) -> Option<InstallCommands> {
        let backend = self.services.public_url.get()?;
        Some(install_commands(backend.url()))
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

    fn device_removed<'a>(&'a self, device: &'a DeviceId) -> LocalBoxFuture<'a, Result<(), StorageError>> {
        Box::pin(self.services.control.forget_device_owner(device.clone()))
    }

    fn conversation_deleted<'a>(&'a self, id: &'a ConversationId) -> LocalBoxFuture<'a, Result<(), StorageError>> {
        Box::pin(self.services.control.remove_shares_of(self.user.clone(), id.clone()))
    }

    fn provider_deleted<'a>(&'a self, entry: &'a ProviderEntry) -> LocalBoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            let lent = self.services.lent_keys(entry).await?;
            self.services.control.delete_share_keys_of(entry.owner.clone(), entry.id.clone()).await?;
            self.services.end_lending(&lent);
            Ok(())
        })
    }

    /// Sends `message`; an agent's that worked for a message of the
    /// server's schedules plugin ends that run as notified
    /// (`jush_plugin_schedules::FromServer::Notified`).
    fn notify(&self, message: PushMessage, woken_by: Option<SentBy>) -> LocalBoxFuture<'_, Result<Notified, StorageError>> {
        Box::pin(async move {
            let Some(core) = self.core.upgrade() else {
                return Ok(Notified::Nowhere);
            };
            let side = ServerSide::of(&core);
            let in_use = side.pages.in_use();
            let recipients = side.recipients(&self.user, &message, &in_use).await?;
            let notified = match (recipients.now.len(), recipients.shown) {
                (0, 0) => Notified::Nowhere,
                (0, _) => Notified::Shown,
                (n, _) => Notified::Sending(n),
            };
            ServerSide::deliver(&core, message, recipients);
            if let Some(woken_by) = woken_by
                && woken_by.plugin == jush_plugin_schedules::PLUGIN
            {
                let told = jush_plugin_schedules::FromServer::Notified { facts: woken_by.facts };
                let told = serde_json::to_value(told).expect("a message encodes as JSON");
                if let Err(error) = core.plugins().starter_message(jush_plugin_schedules::PLUGIN, told).await {
                    tracing::warn!(event = "schedule_run.notified_not_told", user = %self.user, %error, "a run whose agent notified the user was not marked");
                }
            }
            Ok(notified)
        })
    }

    /// The server answers its own plugins alone: the credentials plugin's
    /// requests reach the user as notifications, and the schedules plugin
    /// names the owners of its URLs and asks their addresses.
    fn plugin_message<'a>(&'a self, plugin: &'a str, message: serde_json::Value) -> LocalBoxFuture<'a, Result<serde_json::Value, String>> {
        Box::pin(async move {
            if plugin == jush_plugin_schedules::PLUGIN {
                return self.schedules_message(message).await;
            }
            if plugin != jush_plugin_credentials::PLUGIN {
                return Err(format!("the server takes no message from the plugin \"{plugin}\""));
            }
            let asked: jush_plugin_credentials::Asked =
                serde_json::from_value(message).map_err(|error| format!("the message is no credential request: {error}"))?;
            let core = self.core.upgrade().ok_or("the core is closing")?;
            // A conversation gone meanwhile is told of nowhere.
            let Some(record) = core
                .store()
                .conversation(asked.conversation.clone())
                .await
                .map_err(|error| error.to_string())?
            else {
                return Ok(serde_json::Value::Null);
            };
            let message = PushMessage::CredentialRequest {
                conversation_id: asked.conversation,
                title: record.title,
                request: asked.request,
                name: asked.name,
            };
            self.notify(message, None).await.map_err(|error| error.to_string())?;
            Ok(serde_json::Value::Null)
        })
    }

    fn conversation_shares<'a>(&'a self, id: &'a ConversationId) -> LocalBoxFuture<'a, Result<ConversationShares, StorageError>> {
        Box::pin(async move {
            let shares = self
                .services
                .control
                .shares_of(self.user.clone(), id.clone())
                .await?
                .into_iter()
                .map(|share| ConversationShare::new(share.token, share.target))
                .collect();
            Ok(ConversationShares { shares })
        })
    }

    fn closing(&self) -> LocalBoxFuture<'_, ()> {
        // The server keeps no work of its own on a core that outlives the
        // core's close.
        Box::pin(std::future::ready(()))
    }

    fn reach(&self) -> LocalBoxFuture<'_, Result<Reach, StorageError>> {
        Box::pin(async move {
            let subscriptions = self.services.push.subscriptions(self.user.clone()).await?;
            Ok(Reach {
                browsers: subscriptions.len(),
                agent_notifies: subscriptions
                    .iter()
                    .filter(|subscription| subscription.events.agent_notifies)
                    .count(),
            })
        })
    }

    fn agent_reaches(&self) -> LocalBoxFuture<'_, Result<bool, StorageError>> {
        Box::pin(self.services.control.agent_reaches(self.user.clone()))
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
