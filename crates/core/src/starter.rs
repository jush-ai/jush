//! What whoever runs a core gives it: a server for each of its users' cores,
//! a program for each core it opens.
//!
//! The core decides; the starter delivers what only it can: the start and the
//! stop of a device it runs, what its own plugins ask of it, and the records
//! of its own that name what the core holds, such as which core a runner's
//! token reaches.
//!
//! A starter may keep a list of the core's conversations, with directories of
//! its own that it groups them by, as Jush's server keeps projects. What the
//! core learns of a directory from its device, it tells the starter; a
//! starter without such a list, as a program's, hears nothing of it.

use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use jush_agent_session::AskedEnd;
use jush_core_device_access::keeper::DeviceKeeper;
use jush_core_store::StorageError;
use jush_provider_registry::entry::ProviderEntry;
use jush_runner_client::DeviceLog;
use jush_runner_protocol::wire::LinkedWorktree;
use jush_shared_types::BlobRef;
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use jush_web_api_protocol::storage::{DeviceStorageReport, StorageRules};
use futures_util::future::LocalBoxFuture;
use url::Url;

/// A host may show the costs of other ledgers alongside this one's. Use
/// those same ledgers to find the start of the displayed time range.
#[derive(Default)]
pub struct HostMetadata {
    pub extensions: jush_web_api_protocol::conversations::ConversationExtensions,
    pub ledgers: Vec<ConversationId>,
}

/// What the core asks of whoever runs it.
pub trait Starter {
    /// A native owner, bound to this core's thread. A process with no
    /// owner runs each conversation on its own.
    fn control(&self) -> Rc<dyn crate::control::Control> { Rc::new(()) }

    /// Check the recipient while its file gate is held. A host that can
    /// archive it with another conversation holds that gate too.
    fn hold_for_delivery<'a>(
        &'a self, _id: &'a ConversationId,
    ) -> LocalBoxFuture<'a, Result<Option<jush_shared_gates::GateLease>, String>> {
        Box::pin(async { Ok(None) })
    }

    /// Metadata a host supplies beyond this conversation's own records.
    fn metadata<'a>(
        &'a self, _id: &'a ConversationId,
    ) -> LocalBoxFuture<'a, Result<HostMetadata, StorageError>> {
        Box::pin(async { Ok(Default::default()) })
    }

    /// The core started: whoever runs it gives it what it keeps for it, such
    /// as the port forwards that run.
    fn opened(&self) -> LocalBoxFuture<'_, ()> {
        Box::pin(std::future::ready(()))
    }

    /// Whoever starts and stops devices of the core; none when nobody does,
    /// and a device without a runner is away.
    fn keeper(&self) -> Option<Rc<dyn DeviceKeeper>> {
        None
    }

    /// An account of a subscription's CLI left `device`, a device this core
    /// holds: the account was removed, or signed in again on another device.
    fn account_left<'a>(&'a self, _device: &'a DeviceId) -> LocalBoxFuture<'a, ()> {
        Box::pin(std::future::ready(()))
    }

    /// The rules for what Jush keeps on the core's devices, which each
    /// device's runner applies; the defaults for a starter that keeps none.
    fn storage_rules(&self) -> LocalBoxFuture<'_, Result<StorageRules, StorageError>> {
        Box::pin(std::future::ready(Ok(StorageRules::default())))
    }

    /// `device`'s runner measured what Jush keeps on it.
    fn storage_reported(&self, _device: &DeviceId, _report: DeviceStorageReport) {}

    /// `device`'s runner connected and its report is recorded; the core tells
    /// the runner so once this answered.
    fn device_connected<'a>(&'a self, _device: &'a DeviceId) -> LocalBoxFuture<'a, ()> {
        Box::pin(std::future::ready(()))
    }

    /// `device`'s runner's connection ended, and no other took its place yet.
    fn device_left(&self, _device: &DeviceId) {}

    /// Where the vendor of the plugin `plugin` sends the browser back to
    /// once the user signed in, the OAuth redirect URI; none while no
    /// address serves the sign-ins.
    fn sign_in_return(&self, plugin: &str) -> Option<Url>;

    /// Where the runner lines of `device` are kept; none to keep none.
    fn device_log(&self, device: &DeviceId) -> Option<Rc<dyn DeviceLog>>;

    /// The device `device` is being removed: its token reaches nothing now,
    /// and what the starter keeps of it goes. Answers the names of the
    /// directories of its own that went, which the device's runner says as it
    /// removes itself. The core's records of the device go after this
    /// answered.
    fn device_removed<'a>(&'a self, device: &'a DeviceId) -> LocalBoxFuture<'a, Result<Vec<String>, StorageError>>;

    /// `device` names the directory `from`, as it was typed, `to`, before the
    /// core's conversations there take the name.
    fn directory_named<'a>(
        &'a self,
        _device: &'a DeviceId,
        _from: &'a str,
        _to: &'a str,
    ) -> LocalBoxFuture<'a, Result<(), StorageError>> {
        Box::pin(std::future::ready(Ok(())))
    }

    /// The directories whose linked Git worktrees the starter follows, by
    /// their device, whose runner reports them ([`Self::worktrees_reported`]).
    fn followed_directories(&self) -> LocalBoxFuture<'_, Result<HashMap<DeviceId, BTreeSet<String>>, StorageError>> {
        Box::pin(std::future::ready(Ok(HashMap::new())))
    }

    /// `device`'s runner reported the linked worktrees of `directory`. The
    /// reports of a device come one after another, in its order.
    fn worktrees_reported<'a>(
        &'a self,
        _device: &'a DeviceId,
        _directory: String,
        _worktrees: Vec<LinkedWorktree>,
    ) -> LocalBoxFuture<'a, Result<(), StorageError>> {
        Box::pin(std::future::ready(Ok(())))
    }

    /// The scopes of plugins' directories that `device` receives beside every
    /// conversation's: those of the starter's groups of the conversations
    /// that reach it.
    fn device_scopes<'a>(&'a self, _device: &'a DeviceId) -> LocalBoxFuture<'a, Result<Vec<String>, StorageError>> {
        Box::pin(std::future::ready(Ok(Vec::new())))
    }

    /// The blobs the starter's own records name, which the core keeps for it.
    fn named_blobs(&self) -> LocalBoxFuture<'_, Result<Vec<BlobRef>, StorageError>> {
        Box::pin(std::future::ready(Ok(Vec::new())))
    }

    /// The conversation `id` was deleted: what the starter keeps of it goes.
    fn conversation_deleted<'a>(&'a self, id: &'a ConversationId) -> LocalBoxFuture<'a, Result<(), StorageError>>;

    /// The latest of `ends`, the ends of turns the user asked for that came to
    /// rest in `conversation`, that the user has yet to see; none when a client
    /// the starter serves showed them all, as an editor does.
    fn unshown(&self, conversation: &ConversationId, ends: Vec<AskedEnd>) -> Option<AskedEnd>;

    /// The provider entry `entry` was deleted.
    fn provider_deleted<'a>(&'a self, entry: &'a ProviderEntry) -> LocalBoxFuture<'a, Result<(), StorageError>>;

    /// What the starter makes of the message `message` of its plugin
    /// `plugin` (`PortMessage::Starter`); a refusal says why in words the
    /// plugin reads, as for a plugin it has none of.
    fn plugin_message<'a>(&'a self, plugin: &'a str, message: serde_json::Value) -> LocalBoxFuture<'a, Result<serde_json::Value, String>>;

    /// Ends the starter's own work on the core, first as the core closes,
    /// so nothing it serves reads what the core's close changes.
    fn closing(&self) -> LocalBoxFuture<'_, ()>;
}
