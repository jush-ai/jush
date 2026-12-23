//! The programs that drive a core, as the core's routes see their caller
//! and as the core sees its starter.

use std::rc::Rc;
use std::sync::Arc;

use jush_agent_session::AskedTurnEnd;
use jush_core::Core;
use jush_core::starter::Starter;
use jush_core_device_access::keeper::DeviceKeeper;
use jush_core_store::StorageError;
use jush_core_sync::Part;
use jush_provider_registry::entry::ProviderEntry;
use jush_runner_client::DeviceLog;
use jush_web_api_protocol::connection::LaneTarget;
use jush_web_api_protocol::ids::{ConversationId, DeviceId, UserId};
use jush_web_api_protocol::state::SyncEvent;
use jush_web_api_protocol::storage::StorageRules;
use futures_util::future::{BoxFuture, LocalBoxFuture};
use url::Url;

use super::addresses::Addresses;
use super::cores::{OpenCores, Serving, not_open};
use super::keeper::ProgramKeeper;
use crate::caller::{Caller, CallerPage, Gone};
use crate::error::ApiError;
use crate::page::PageScope;
use crate::device_lanes::DeviceLanes;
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

    fn plugin_lanes(&self) -> Option<Arc<PluginLanes>> {
        Some(self.core.plugin_lanes.clone())
    }

    fn device_lanes(&self) -> Option<Arc<DeviceLanes>> {
        Some(self.core.device_lanes.clone())
    }

    fn names_devices(&self) -> bool {
        true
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

    fn plugin_lanes(&self) -> Option<Arc<PluginLanes>> {
        None
    }

    fn scope(&self) -> Option<&PageScope> {
        Some(&self.scope)
    }
}

/// The program's page: it follows the core's parts alone, and what it shows
/// decides nothing.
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

/// What the programs give one of their cores: they start and stop its
/// devices when they declared that they do, and keep no record in the process
/// of what the core holds.
pub(crate) struct ProgramStarter {
    pub(crate) user: UserId,
    /// Where the programs serve the calls from outside.
    pub(super) addresses: Arc<Addresses>,
    pub(super) keeper: Rc<ProgramKeeper>,
}

impl Starter for ProgramStarter {
    fn keeper(&self) -> Option<Rc<dyn DeviceKeeper>> {
        Some(self.keeper.clone())
    }

    fn storage_rules(&self) -> LocalBoxFuture<'_, Result<StorageRules, StorageError>> {
        Box::pin(std::future::ready(Ok(self.keeper.storage_rules())))
    }

    fn device_connected<'a>(&'a self, device: &'a DeviceId) -> LocalBoxFuture<'a, ()> {
        self.keeper.connected(device);
        Box::pin(std::future::ready(()))
    }

    fn device_left(&self, device: &DeviceId) {
        self.keeper.left(device);
    }

    fn sign_in_return(&self, plugin: &str) -> Option<Url> {
        self.addresses.sign_in_return(&self.user, plugin)
    }

    fn device_log(&self, _: &DeviceId) -> Option<Rc<dyn DeviceLog>> {
        None
    }

    fn device_removed<'a>(&'a self, _: &'a DeviceId) -> LocalBoxFuture<'a, Result<Vec<String>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn conversation_deleted<'a>(&'a self, _: &'a ConversationId) -> LocalBoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    /// A program's clients are the program's own: each end is news to it.
    fn unshown(&self, _: &ConversationId, ends: Vec<AskedTurnEnd>) -> Option<AskedTurnEnd> {
        ends.into_iter().last()
    }

    fn provider_deleted<'a>(&'a self, _: &'a ProviderEntry) -> LocalBoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    /// A program's plugins speak to the program over their own lanes.
    fn plugin_message<'a>(&'a self, plugin: &'a str, _: serde_json::Value) -> LocalBoxFuture<'a, Result<serde_json::Value, String>> {
        Box::pin(async move { Err(format!("the program takes no message from the plugin \"{plugin}\" here")) })
    }

    fn closing(&self) -> LocalBoxFuture<'_, ()> {
        Box::pin(async {})
    }
}
