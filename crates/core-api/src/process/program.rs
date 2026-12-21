//! The programs that drive a core, as the core's routes see their caller
//! and as the core sees its starter.

use std::rc::{Rc, Weak};
use std::sync::Arc;

use jush_core::Core;
use jush_core::starter::{Notified, Reach, Starter};
use jush_core_device_access::cloud::CloudDevice;
use jush_core_devices::claims::PendingClaims;
use jush_core_store::StorageError;
use jush_core_store::devices::DeviceRecord;
use jush_core_sync::Part;
use jush_provider_registry::entry::ProviderEntry;
use jush_runner_client::DeviceLog;
use jush_shared_types::ScheduleId;
use jush_web_api_protocol::connection::LaneTarget;
use jush_web_api_protocol::conversations::ConversationShares;
use jush_web_api_protocol::devices::{DeviceDto, InstallCommands};
use jush_web_api_protocol::ids::{ConversationId, DeviceId, UserId};
use jush_web_api_protocol::push::PushMessage;
use jush_web_api_protocol::state::SyncEvent;
use futures_util::future::{BoxFuture, LocalBoxFuture};
use url::Url;

use super::addresses::Addresses;
use super::cores::{OpenCores, Serving, not_open};
use crate::caller::{Caller, CallerPage, Gone};
use crate::error::ApiError;
use crate::page::PageScope;
use crate::starter_lane::StarterLane;
use crate::plugin_lanes::PluginLanes;
use crate::state::StateError;

/// The program, calling the serving core `principal`.
#[derive(Clone)]
pub(crate) struct ProgramCaller {
    principal: UserId,
    /// The core's id as text: the File view's grants of the program's
    /// calls are kept under it.
    key: String,
    core: Serving,
    cores: Arc<OpenCores>,
}

impl ProgramCaller {
    pub(crate) fn new(principal: UserId, core: Serving, cores: Arc<OpenCores>) -> Self {
        Self {
            key: principal.to_string(),
            principal,
            core,
            cores,
        }
    }

    /// The program as it is now, refused once its core closed.
    fn now(&self) -> Result<Self, ApiError> {
        let core = self.cores.serving(&self.principal).ok_or_else(not_open)?;
        Ok(Self::new(self.principal.clone(), core, self.cores.clone()))
    }
}

impl Caller for ProgramCaller {
    fn principal(&self) -> &UserId {
        &self.principal
    }

    fn key(&self) -> &str {
        &self.key
    }

    fn present(&self) -> BoxFuture<'_, Result<bool, ApiError>> {
        Box::pin(async move { Ok(self.cores.serving(&self.principal).is_some()) })
    }

    /// The program proves nothing: it holds the core.
    fn proved_lately(&self) -> Result<(), ApiError> {
        Ok(())
    }

    fn opens(&self, _: &LaneTarget) -> BoxFuture<'_, Result<Arc<dyn Caller>, ApiError>> {
        Box::pin(async move {
            let now: Arc<dyn Caller> = Arc::new(self.now()?);
            Ok(now)
        })
    }

    fn gone(&self) -> BoxFuture<'static, Gone> {
        let closing = self.core.closing.clone();
        Box::pin(async move {
            closing.cancelled().await;
            Gone::Ended
        })
    }

    fn core_closed(&self) -> BoxFuture<'static, ()> {
        let closed = self.core.closed.clone();
        Box::pin(async move { closed.cancelled().await })
    }

    fn page(&self, _: &Core) -> Box<dyn CallerPage> {
        Box::new(ProgramPage)
    }

    fn starter_lane(&self) -> Option<Arc<StarterLane>> {
        Some(self.core.starter_lane.clone())
    }

    fn plugin_lanes(&self) -> Option<Arc<PluginLanes>> {
        Some(self.core.plugin_lanes.clone())
    }
}

/// A program's page of one conversation, which the program's server answers
/// with the SDK: the program's caller, bound to the conversation with the
/// operations the program gave it (`crate::page`).
pub(crate) struct PageCaller {
    program: ProgramCaller,
    /// The program's key and the conversation: the File view's grants of the
    /// page are its own.
    key: String,
    scope: PageScope,
}

impl PageCaller {
    pub(crate) fn new(program: ProgramCaller, scope: PageScope) -> Self {
        Self {
            key: format!("{}/pages/{}", program.key, scope.conversation()),
            program,
            scope,
        }
    }
}

impl Caller for PageCaller {
    fn principal(&self) -> &UserId {
        self.program.principal()
    }

    fn key(&self) -> &str {
        &self.key
    }

    fn present(&self) -> BoxFuture<'_, Result<bool, ApiError>> {
        self.program.present()
    }

    /// A page reveals none of the core's secrets.
    fn proved_lately(&self) -> Result<(), ApiError> {
        Err(ApiError::forbidden("A program's page reveals no secret of its core"))
    }

    fn opens(&self, _: &LaneTarget) -> BoxFuture<'_, Result<Arc<dyn Caller>, ApiError>> {
        Box::pin(async move {
            let now: Arc<dyn Caller> = Arc::new(Self::new(self.program.now()?, self.scope.clone()));
            Ok(now)
        })
    }

    fn gone(&self) -> BoxFuture<'static, Gone> {
        self.program.gone()
    }

    fn core_closed(&self) -> BoxFuture<'static, ()> {
        self.program.core_closed()
    }

    fn page(&self, core: &Core) -> Box<dyn CallerPage> {
        self.program.page(core)
    }

    fn starter_lane(&self) -> Option<Arc<StarterLane>> {
        None
    }

    fn plugin_lanes(&self) -> Option<Arc<PluginLanes>> {
        None
    }

    fn scope(&self) -> Option<&PageScope> {
        Some(&self.scope)
    }
}

/// The program's page: it follows the core's parts alone, and what it shows
/// decides nothing, since the core's notifications go on its starter lane.
struct ProgramPage;

impl CallerPage for ProgramPage {
    fn only(&self) -> Option<Part> {
        None
    }

    fn read<'a>(&'a self, _: &'a Core, _: &'a Part) -> LocalBoxFuture<'a, Result<Option<SyncEvent>, StateError>> {
        Box::pin(async { Ok(None) })
    }

    fn sent(&mut self, _: &SyncEvent) -> Vec<Part> {
        Vec::new()
    }

    fn show(&self, _: Option<ConversationId>, _: bool) {}

    fn used(&self) {}
}

/// What the programs give one of their cores: its notifications go on the
/// core's newest starter lane, and an agent pairs the runner waiting under
/// a code, in a process runners dial; a program's core runs no Cloud and
/// keeps no record of its own of what the core holds.
pub(crate) struct ProgramStarter {
    pub(crate) user: UserId,
    pub(crate) core: Weak<Core>,
    pub(crate) starter_lane: Arc<StarterLane>,
    /// Where the programs serve the calls from outside.
    pub(super) addresses: Arc<Addresses>,
    /// None for a process over stdio, which no runner dials.
    pub(crate) claims: Option<Arc<PendingClaims>>,
}

impl Starter for ProgramStarter {
    fn cloud(&self) -> Option<Rc<dyn CloudDevice>> {
        None
    }

    fn cloud_network_limited(&self, _: &DeviceRecord) -> bool {
        false
    }

    fn pair<'a>(&'a self, code: &'a str) -> LocalBoxFuture<'a, Result<DeviceDto, String>> {
        Box::pin(async move {
            let Some(claims) = &self.claims else {
                return Err("This core pairs no runner: its devices reach it over channels the program gives.".to_owned());
            };
            let core = self.core.upgrade().ok_or("the core is closing")?;
            claims.pair(core.store(), &self.user, code).await
        })
    }

    fn install_commands(&self) -> Option<InstallCommands> {
        None
    }

    fn schedule_url(&self, id: &ScheduleId) -> Option<Url> {
        self.addresses.schedule_url(id)
    }

    fn sign_in_return(&self, plugin: &str) -> Option<Url> {
        self.addresses.sign_in_return(&self.user, plugin)
    }

    fn device_log(&self, _: &DeviceId) -> Option<Rc<dyn DeviceLog>> {
        None
    }

    fn device_removed<'a>(&'a self, _: &'a DeviceId) -> LocalBoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    /// The process finds the schedule among its cores when its program
    /// hands on a call of its URL.
    fn schedule_called_at_url<'a>(&'a self, _: &'a ScheduleId) -> LocalBoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn schedule_deleted<'a>(&'a self, _: &'a ScheduleId) -> LocalBoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn conversation_deleted<'a>(&'a self, _: &'a ConversationId) -> LocalBoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn provider_deleted<'a>(&'a self, _: &'a ProviderEntry) -> LocalBoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn notify(&self, message: PushMessage) -> LocalBoxFuture<'_, Result<Notified, StorageError>> {
        Box::pin(async move { Ok(self.starter_lane.notify(message).await) })
    }

    /// A program's plugins speak to the program over their own lanes.
    fn plugin_message<'a>(&'a self, plugin: &'a str, _: serde_json::Value) -> LocalBoxFuture<'a, Result<serde_json::Value, String>> {
        Box::pin(async move { Err(format!("the program takes no message from the plugin \"{plugin}\" here")) })
    }

    /// The programs are one receiver while a starter lane is open.
    fn reach(&self) -> LocalBoxFuture<'_, Result<Reach, StorageError>> {
        let open = usize::from(self.starter_lane.is_open());
        Box::pin(async move {
            Ok(Reach {
                browsers: open,
                agent_notifies: open,
            })
        })
    }

    fn agent_reaches(&self) -> LocalBoxFuture<'_, Result<bool, StorageError>> {
        let open = self.starter_lane.is_open();
        Box::pin(async move { Ok(open) })
    }

    fn conversation_shares<'a>(&'a self, _: &'a ConversationId) -> LocalBoxFuture<'a, Result<ConversationShares, StorageError>> {
        Box::pin(async { Ok(ConversationShares { shares: Vec::new() }) })
    }

    fn closing(&self) -> LocalBoxFuture<'_, ()> {
        self.starter_lane.end();
        Box::pin(async {})
    }
}
