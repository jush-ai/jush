//! What whoever runs a core gives it: a server for each of its users' cores,
//! a program for each core it opens.
//!
//! The core decides; the starter delivers what only it can: a Cloud it wakes,
//! the pairing of a runner, what its own plugins ask of it, and the records of
//! its own that name what the core holds, such as which core a runner's token
//! reaches.
//!
//! A starter may keep a list of the core's conversations, with directories of
//! its own that it groups them by, as Jush's server keeps projects. What the
//! core learns of a directory from its device, it tells the starter; a
//! starter without such a list, as a program's, hears nothing of it.

use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use jush_agent_session::AskedTurnEnd;
use jush_core_device_access::cloud::CloudDevice;
use jush_core_devices::claims::ClaimOptions;
use jush_core_store::StorageError;
use jush_core_store::devices::DeviceRecord;
use jush_provider_registry::entry::ProviderEntry;
use jush_runner_client::DeviceLog;
use jush_runner_protocol::wire::LinkedWorktree;
use jush_shared_types::BlobRef;
use jush_web_api_protocol::devices::{DeviceDto, InstallCommands};
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use futures_util::future::LocalBoxFuture;
use url::Url;

/// What the core asks of whoever runs it.
pub trait Starter {
    /// The Cloud, a device the starter wakes and stops; none for a starter
    /// that runs no Cloud.
    fn cloud(&self) -> Option<Rc<dyn CloudDevice>>;

    /// Whether the Cloud `device` reaches only the network the server's
    /// policy allows.
    fn cloud_network_limited(&self, device: &DeviceRecord) -> bool;

    /// Pairs the runner waiting under the pairing code `code`, on a new
    /// device or in the place of the one `options` names; a refusal says why
    /// in the words the agent reads.
    fn pair<'a>(&'a self, code: &'a str, options: ClaimOptions) -> LocalBoxFuture<'a, Result<DeviceDto, String>>;

    /// The commands that install a runner that connects to the core; none
    /// while nothing serves the installers.
    fn install_commands(&self) -> Option<InstallCommands>;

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

    /// A new runner took the place of `device`'s: what the last one reported
    /// of the starter's directories there says nothing now.
    fn device_replaced<'a>(&'a self, _device: &'a DeviceId) -> LocalBoxFuture<'a, Result<(), StorageError>> {
        Box::pin(std::future::ready(Ok(())))
    }

    /// The directories on `device` the starter keeps, as it spells them,
    /// which its runner resolves before the device's first home is recorded.
    fn directories_on<'a>(&'a self, _device: &'a DeviceId) -> LocalBoxFuture<'a, Result<Vec<String>, StorageError>> {
        Box::pin(std::future::ready(Ok(Vec::new())))
    }

    /// `device`'s first home is `home`, and its runner resolved each of the
    /// directories left on it as `resolved` says, before the core records
    /// either.
    fn first_home<'a>(
        &'a self,
        _device: &'a DeviceId,
        _home: &'a str,
        _resolved: &'a HashMap<String, String>,
    ) -> LocalBoxFuture<'a, Result<(), StorageError>> {
        Box::pin(std::future::ready(Ok(())))
    }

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
    fn unshown(&self, conversation: &ConversationId, ends: Vec<AskedTurnEnd>) -> Option<AskedTurnEnd>;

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
