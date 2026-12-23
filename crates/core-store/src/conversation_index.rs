//! The conversation index of the core's store.
//!
//! For each conversation it holds:
//!
//! - the target and the execution-context revision;
//! - the model selection, which is the conversation's model settings
//!   (`crates/shared-types/src/catalog.rs`), and what else a program sets
//!   for its agents;
//! - whether its device resources are released.
//!
//! The agent tree itself is in the conversation's own database. What a list
//! of conversations shows beside this, such as titles, an order or an
//! archive, is its keeper's, the server or the program that embeds the core.
//!
//! A conversation's id is the one the web app chose, kept in the case it arrived
//! in and compared without case, so an id another conversation holds in any
//! spelling is taken.

use std::collections::{BTreeMap, BTreeSet};

use jush_shared_types::{ModelSelection, Timestamp};
use jush_web_api_protocol::conversations::{ConversationTarget, ModelChoice};
use jush_web_api_protocol::ids::{BrowserProfileName, ConversationId, DeviceId};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use serde::{Deserialize, Serialize};

use super::StorageError;
use super::columns::{decode, instant, json, to_json};
use super::store::CoreStore;
use super::selection::{DeviceUnknown, execution_target, select};

/// A conversation as the index holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationRecord {
    pub id: ConversationId,
    /// Where it runs (`crates/core-store/src/selection.rs`).
    pub target: ConversationTarget,
    /// Advanced by every change of the conversation's execution context,
    /// such as a target switch or a device attached.
    pub context_version: u64,
    /// The conversation's model selection; none until its first model is
    /// chosen.
    pub model: Option<ModelSelection>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    /// Whether its devices hold nothing of it: released, and not used
    /// since.
    pub released: bool,
    /// The revision of the conversation's work, 0 before its first
    /// change.
    pub work_revision: u64,
    /// The revision of the conversation's attached devices, raised by each
    /// change of them; 0 before the first.
    pub devices_revision: u64,
    /// When each call of the conversation's plugins that waits for the user
    /// said so, oldest first.
    pub waits: Vec<Timestamp>,
    /// The browser profile it names, whose Chrome its browser shares with
    /// every conversation that names it on the device; none for a profile
    /// of its own.
    pub browser_profile: Option<BrowserProfileName>,
    /// How many times its browser profile changed.
    pub browser_profile_revision: u64,
    /// The system prompt its agents read in place of Jush's; none for
    /// Jush's.
    pub system_prompt: Option<String>,
    /// The commands its agents have, by path without `jush`; none for every
    /// command.
    pub commands: Option<Vec<String>>,
    /// The versions it names of the program's plugins, by their ids; a
    /// plugin it names none of runs on its current version.
    pub plugin_versions: BTreeMap<String, String>,
    /// The tokens of the context window its agents use; none for the limit
    /// the user set on their model
    /// (`crates/shared-types/src/context_limit.rs`).
    pub context_limit: Option<u32>,
}

/// A change a user asks of a conversation, which `Core::transition`
/// applies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConversationChange {
    Record(RecordChange),
    /// A change of the conversation's model settings, which the
    /// conversation's settings order applies against the catalog.
    Settings(SettingsChange),
    /// A switch of the primary target (`crates/core-device-access/src/transition.rs`), which the target compare-and-set commits.
    Target(ConversationTarget),
}

impl From<RecordChange> for ConversationChange {
    fn from(change: RecordChange) -> Self {
        Self::Record(change)
    }
}

/// A change of a conversation's model settings: the parts a patch names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsChange {
    /// A switch to this model, with the effort and the tier below, and the
    /// model's first effort and the vendor's default tier for a part they
    /// leave out.
    pub model: Option<ModelChoice>,
    /// The thinking effort: one the model lists, or thinking off.
    pub thinking_effort: Option<String>,
    /// The service tier, or null for the vendor's default.
    pub service_tier_id: Option<Option<String>>,
}

/// Where a conversation's work runs, resolved: its device, and the directory
/// its work starts in there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, garde::Validate)]
#[serde(rename_all = "camelCase")]
#[garde(allow_unvalidated)]
pub struct ExecutionTarget {
    pub device: DeviceId,
    /// `~` for the home of a device that never reported it.
    pub path: String,
}

/// The latest target switch, which every node's next context block
/// describes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, garde::Validate)]
#[garde(allow_unvalidated)]
pub struct TargetSwitch {
    pub from: ExecutionTarget,
    pub to: ExecutionTarget,
}

/// A change of a conversation's record, which one index transaction
/// applies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordChange {
    /// Its devices hold nothing of it from now on, or hold it again. A
    /// release ends its waits for the user.
    Released(bool),
    /// The conversation's new model selection.
    Model(ModelSelection),
    /// The browser profile it names now; none for a profile of its own.
    BrowserProfile(Option<BrowserProfileName>),
    /// The system prompt its agents read now; none for Jush's.
    SystemPrompt(Option<String>),
    /// The commands its agents have now; none for every command.
    Commands(Option<Vec<String>>),
    /// The versions it names now of the program's plugins, by their ids.
    PluginVersions(BTreeMap<String, String>),
    /// The tokens of the context window its agents use now; none for the
    /// limit set on their model.
    ContextLimit(Option<u32>),
    /// A device of the user's attached; one attached already stays as it is.
    Attach(AttachedDeviceRecord),
    /// A detach of an attached device; a device that is not attached
    /// detaches as nothing.
    Detach(DeviceId),
}

/// What a release of a device's work found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkRelease {
    /// The work tabs and reports of the device are gone; `changed` says
    /// whether there were any, which the conversation's summary carries.
    Released { changed: bool },
    /// The conversation reaches the device again: nothing changed.
    Reached,
    /// No conversation has the id.
    Missing,
}

/// What a change found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeOutcome {
    Applied,
    /// A detach of a device that is not attached: nothing changed.
    Unchanged,
    /// No conversation has the id.
    Missing,
}

/// What a new conversation starts with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationStart {
    pub target: ConversationTarget,
    pub model: Option<ModelSelection>,
    pub browser_profile: Option<BrowserProfileName>,
    pub system_prompt: Option<String>,
    pub commands: Option<Vec<String>>,
    pub plugin_versions: BTreeMap<String, String>,
    pub context_limit: Option<u32>,
}

impl ConversationStart {
    /// One that runs at `target`, with nothing chosen beside it.
    pub fn at(target: ConversationTarget) -> Self {
        Self {
            target,
            model: None,
            browser_profile: None,
            system_prompt: None,
            commands: None,
            plugin_versions: BTreeMap::new(),
            context_limit: None,
        }
    }
}

/// What asking for a conversation of an id found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Creation {
    /// The index had no conversation of the id; it has this new one now.
    Created(ConversationRecord),
    /// The owner's conversation of the id, which a retry finds.
    Existing(ConversationRecord),
    /// Another user's conversation holds the id, or a Fork reserved it.
    Unavailable,
    /// The core has no device of the one it was to start on, and it was not
    /// created.
    DeviceUnknown,
}

const CONVERSATION_COLUMNS: &str = "id, target_device_id, target_path, context_version, model,
     created_at, updated_at, released, devices_revision, browser_profile, browser_profile_revision,
     system_prompt, commands, plugin_versions, context_limit,
     COALESCE((SELECT revision FROM conversation_work WHERE conversation_id = conversations.id), 0) AS work_revision,
     (SELECT json_group_array(said_at ORDER BY said_at) FROM waits_for_user
      WHERE conversation_id = conversations.id) AS waits";

impl CoreStore {
    /// The conversation of `id`, which is created as `start` says when no
    /// conversation has the id. A retry finds the one it created, in the
    /// spelling it was created with, and applies nothing of `start`.
    pub async fn create_conversation(
        &self,
        id: ConversationId,
        start: ConversationStart,
    ) -> Result<Creation, StorageError> {
        self.call(move |connection, now| {
            let transaction = connection.transaction()?;
            let created = create_in(&transaction, &id, &start, now)?;
            transaction.commit()?;
            Ok(created)
        })
        .await
    }

    /// The id of every conversation.
    pub async fn conversation_ids(&self) -> Result<BTreeSet<ConversationId>, StorageError> {
        self.call(|connection, _| {
            connection
                .prepare_cached("SELECT id FROM conversations")?
                .query_map([], |row| row.get::<_, String>(0))?
                .map(|id| decode("conversations", "id", ConversationId::try_from(id?)))
                .collect()
        })
        .await
    }

    /// The versions the conversation `id` names of the program's plugins;
    /// none for a conversation that is not there.
    pub async fn conversation_plugin_versions(&self, id: ConversationId) -> Result<BTreeMap<String, String>, StorageError> {
        self.call(move |connection, _| {
            let column: Option<Option<String>> = connection
                .prepare_cached("SELECT plugin_versions FROM conversations WHERE id = ?1")?
                .query_row([id.as_str()], |row| row.get(0))
                .optional()?;
            column
                .flatten()
                .map(|text| decode("conversations", "plugin_versions", serde_json::from_str::<BTreeMap<String, String>>(&text)))
                .transpose()
                .map(Option::unwrap_or_default)
        })
        .await
    }

    /// The conversation of `id`, in whichever case it is spelled.
    pub async fn conversation(
        &self,
        id: ConversationId,
    ) -> Result<Option<ConversationRecord>, StorageError> {
        self.call(move |connection, _| conversation_by_id(connection, &id))
            .await
    }

    /// The conversation's latest target switch with the execution-context
    /// revision it made, which a node that has not read a block of that
    /// revision or a later one reads described; none before its first.
    pub async fn last_switch(
        &self,
        id: ConversationId,
    ) -> Result<Option<(TargetSwitch, u64)>, StorageError> {
        self.call(move |connection, _| {
            let row: Option<(Option<String>, Option<i64>)> = connection
                .query_row(
                    "SELECT last_switch, last_switch_revision FROM conversations WHERE id = ?1",
                    [id.as_str()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let (text, revision) = match row {
                None | Some((None, None)) => return Ok(None),
                Some((Some(text), Some(revision))) => (text, revision),
                Some(_) => {
                    return Err(StorageError::Corrupt {
                        table: "conversations",
                        column: "last_switch_revision",
                        reason: "a switch and its revision are stored together".into(),
                    });
                }
            };
            let switch = json("conversations", "last_switch", &text)?;
            let revision = decode("conversations", "last_switch_revision", u64::try_from(revision))?;
            Ok(Some((switch, revision)))
        })
        .await
    }

    /// The conversations, the one last active first.
    pub async fn conversations(&self) -> Result<Vec<ConversationRecord>, StorageError> {
        self.call(move |connection, _| {
            let mut statement = connection.prepare_cached(&format!(
                "SELECT {CONVERSATION_COLUMNS} FROM conversations ORDER BY updated_at DESC, id"
            ))?;
            let mut rows = statement.query([])?;
            let mut conversations = Vec::new();
            while let Some(row) = rows.next()? {
                conversations.push(conversation_row(row)?);
            }
            Ok(conversations)
        })
        .await
    }

    /// The conversations a device is to hold residents for: those not
    /// released that run on `device`, or that `device` is attached to.
    pub async fn conversations_on(
        &self,
        device: DeviceId,
    ) -> Result<Vec<ConversationId>, StorageError> {
        self.call(move |connection, _| {
            Ok(uses_of(connection, &device)?.into_iter().map(|used| used.id).collect())
        })
        .await
    }

    /// The conversations [`CoreStore::conversations_on`] answers for `device`,
    /// each with whether it runs there.
    pub async fn device_uses(&self, device: DeviceId) -> Result<Vec<DeviceUse>, StorageError> {
        self.call(move |connection, _| uses_of(connection, &device)).await
    }

    /// The devices whose work tabs or plugin reports the conversation keeps:
    /// the devices it holds anything of.
    pub async fn held_devices(&self, conversation: ConversationId) -> Result<Vec<DeviceId>, StorageError> {
        self.call(move |connection, _| {
            let (_, document) = crate::work::stored(connection, &conversation)?;
            let mut held: Vec<DeviceId> = Vec::new();
            for device in document.tabs.into_iter().filter_map(|tab| tab.device) {
                if !held.contains(&device) {
                    held.push(device);
                }
            }
            let mut statement =
                connection.prepare("SELECT DISTINCT device_id FROM plugin_reports WHERE conversation_id = ?1")?;
            let mut rows = statement.query([conversation.as_str()])?;
            while let Some(row) = rows.next()? {
                let device = decode("plugin_reports", "device_id", DeviceId::try_from(row.get::<_, String>(0)?))?;
                if !held.contains(&device) {
                    held.push(device);
                }
            }
            Ok(held)
        })
        .await
    }

    /// Drops what the conversation holds of `device`, a device it no longer
    /// reaches: its work tabs, without retiring them
    /// (`WorkDocument::release_device`), and the plugins' reports from it,
    /// so a later attach starts from what the device reports then. A device
    /// the records say it reaches again, its primary device or an attached
    /// one, keeps them: an attach or a move may come between the caller's
    /// check and this.
    pub async fn release_device_work(
        &self,
        conversation: ConversationId,
        device: DeviceId,
    ) -> Result<WorkRelease, StorageError> {
        self.call(move |connection, now| {
            let transaction = connection.transaction()?;
            let exists: Option<i64> = transaction
                .query_row("SELECT 1 FROM conversations WHERE id = ?1", [conversation.as_str()], |row| row.get(0))
                .optional()?;
            if exists.is_none() {
                return Ok(WorkRelease::Missing);
            }
            if reaches_device(&transaction, &conversation, &device)? {
                return Ok(WorkRelease::Reached);
            }
            let (revision, mut document) = crate::work::stored(&transaction, &conversation)?;
            let tabs = document.release_device(&device);
            if tabs {
                crate::work::store(&transaction, &conversation, revision + 1, &document, now.as_millisecond())?;
            }
            let reports = transaction.execute(
                "DELETE FROM plugin_reports WHERE conversation_id = ?1 AND device_id = ?2",
                [conversation.as_str(), device.as_str()],
            )?;
            transaction.commit()?;
            Ok(WorkRelease::Released { changed: tabs || reports > 0 })
        })
        .await
    }

    /// Releases those of the conversations `ids` that are not, before the
    /// core opens: their devices, none connected yet, hear of it from the
    /// record. Answers how many were not.
    pub async fn settle_released(&self, ids: Vec<ConversationId>) -> Result<usize, StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            let mut settled = 0;
            {
                let mut release =
                    transaction.prepare_cached("UPDATE conversations SET released = 1 WHERE id = ?1 AND NOT released")?;
                for id in &ids {
                    settled += release.execute([id.as_str()])?;
                }
            }
            transaction.commit()?;
            Ok(settled)
        })
        .await
    }

    /// Applies `change` in one transaction.
    pub async fn change_conversation(
        &self,
        id: ConversationId,
        change: RecordChange,
    ) -> Result<ChangeOutcome, StorageError> {
        self.call(move |connection, now| {
            let transaction = connection.transaction()?;
            let exists: Option<i64> = transaction
                .query_row("SELECT 1 FROM conversations WHERE id = ?1", [id.as_str()], |row| row.get(0))
                .optional()?;
            if exists.is_none() {
                return Ok(ChangeOutcome::Missing);
            }
            match &change {
                RecordChange::Released(released) => {
                    if *released {
                        transaction.execute("DELETE FROM waits_for_user WHERE conversation_id = ?1", [id.as_str()])?;
                    }
                    let changed = transaction.execute(
                        "UPDATE conversations SET released = ?2 WHERE id = ?1 AND released <> ?2",
                        params![id.as_str(), released],
                    )?;
                    if changed == 0 {
                        transaction.commit()?;
                        return Ok(ChangeOutcome::Unchanged);
                    }
                    changed
                }
                RecordChange::Model(model) => transaction.execute(
                    "UPDATE conversations SET model = ?2 WHERE id = ?1",
                    params![id.as_str(), to_json(model)],
                )?,
                RecordChange::BrowserProfile(profile) => transaction.execute(
                    "UPDATE conversations SET browser_profile = ?2, browser_profile_revision = browser_profile_revision + 1
                     WHERE id = ?1 AND browser_profile IS NOT ?2",
                    params![id.as_str(), profile.as_ref().map(BrowserProfileName::as_str)],
                )?,
                RecordChange::SystemPrompt(prompt) => transaction.execute(
                    "UPDATE conversations SET system_prompt = ?2 WHERE id = ?1 AND system_prompt IS NOT ?2",
                    params![id.as_str(), prompt],
                )?,
                RecordChange::Commands(commands) => transaction.execute(
                    "UPDATE conversations SET commands = ?2 WHERE id = ?1 AND commands IS NOT ?2",
                    params![id.as_str(), commands.as_ref().map(to_json)],
                )?,
                RecordChange::PluginVersions(versions) => transaction.execute(
                    "UPDATE conversations SET plugin_versions = ?2 WHERE id = ?1 AND plugin_versions IS NOT ?2",
                    params![id.as_str(), versions_column(versions)],
                )?,
                RecordChange::ContextLimit(limit) => transaction.execute(
                    "UPDATE conversations SET context_limit = ?2 WHERE id = ?1 AND context_limit IS NOT ?2",
                    params![id.as_str(), limit],
                )?,
                RecordChange::Attach(attached) => {
                    if insert_attached_device(&transaction, &id, attached, now)? {
                        advance_context(&transaction, &id)?;
                    }
                    1
                }
                RecordChange::Detach(device) => {
                    let removed = transaction.execute(
                        "DELETE FROM conversation_devices WHERE conversation_id = ?1 AND device_id = ?2",
                        params![id.as_str(), device.as_str()],
                    )?;
                    if removed == 0 {
                        return Ok(ChangeOutcome::Unchanged);
                    }
                    advance_context(&transaction, &id)?;
                    raise_devices_revision(&transaction, &id)?;
                    removed
                }
            };
            transaction.commit()?;
            Ok(ChangeOutcome::Applied)
        })
        .await
    }

    /// `to` as a conversation would keep it (`crates/core-store/src/selection.rs`).
    pub async fn selected(
        &self,
        to: ConversationTarget,
    ) -> Result<Result<ConversationTarget, DeviceUnknown>, StorageError> {
        self.call(move |connection, _| select(connection, &to)).await
    }

    /// What `target` resolves to: its device and the directory work starts in
    /// there. Resolving never starts a machine.
    pub async fn execution_target(&self, target: ConversationTarget) -> Result<ExecutionTarget, StorageError> {
        self.call(move |connection, _| execution_target(connection, &target)).await
    }

    /// Records activity in the conversation now.
    pub async fn touch_conversation(&self, id: ConversationId) -> Result<(), StorageError> {
        self.call(move |connection, now| {
            connection.execute(
                "UPDATE conversations SET updated_at = ?2 WHERE id = ?1",
                params![id.as_str(), now.as_millisecond()],
            )?;
            Ok(())
        })
        .await
    }
}

/// A conversation that uses a device, as [`CoreStore::device_uses`] lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceUse {
    pub id: ConversationId,
    /// Whether it runs there; else the device is attached to it.
    pub runs: bool,
}

/// The conversations that are not released and run on `device`, or that
/// `device` is attached to.
fn uses_of(connection: &Connection, device: &DeviceId) -> Result<Vec<DeviceUse>, StorageError> {
    let mut statement = connection.prepare_cached(
        "SELECT id, target_device_id = ?1 AS runs FROM conversations
         WHERE NOT released AND (target_device_id = ?1
           OR id IN (SELECT conversation_id FROM conversation_devices WHERE device_id = ?1))
         ORDER BY id",
    )?;
    let mut rows = statement.query([device.as_str()])?;
    let mut uses = Vec::new();
    while let Some(row) = rows.next()? {
        uses.push(DeviceUse {
            id: decode("conversations", "id", ConversationId::try_from(row.get::<_, String>("id")?))?,
            runs: row.get("runs")?,
        });
    }
    Ok(uses)
}

/// Creates the conversation `id` with `start` in `transaction`, the
/// caller's, which commits it: or answers the one of that id that exists, or
/// why it creates none, an id another keeps or a device the core has not.
pub(crate) fn create_in(
    transaction: &Transaction<'_>,
    id: &ConversationId,
    start: &ConversationStart,
    now: Timestamp,
) -> Result<Creation, StorageError> {
    if reserved(transaction, id)? {
        return Ok(Creation::Unavailable);
    }
    if let Some(record) = conversation_by_id(transaction, id)? {
        return Ok(Creation::Existing(record));
    }
    let target = match select(transaction, &start.target)? {
        Ok(target) => target,
        Err(DeviceUnknown) => return Ok(Creation::DeviceUnknown),
    };
    let inserted = insert_conversation(
        transaction,
        &NewConversation {
            id,
            target: &target,
            model: start.model.as_ref(),
            browser_profile: start.browser_profile.as_ref(),
            system_prompt: start.system_prompt.as_deref(),
            commands: start.commands.as_deref(),
            plugin_versions: &start.plugin_versions,
            context_limit: start.context_limit,
            context_version: 0,
            at: now,
        },
    )?;
    let record = conversation_by_id(transaction, id)?.ok_or_else(|| StorageError::Corrupt {
        table: "conversations",
        column: "id",
        reason: "a conversation just created or found is missing".into(),
    })?;
    Ok(if inserted == 1 {
        Creation::Created(record)
    } else {
        Creation::Existing(record)
    })
}

/// Whether a Fork's destination, a creation with a history under way, or a
/// conversation whose deletion is not finished keeps `id`, which no other
/// creation then takes.
pub(crate) fn reserved(connection: &Connection, id: &ConversationId) -> Result<bool, StorageError> {
    Ok(connection
        .query_row(
            "SELECT 1 FROM conversation_fork_operations WHERE id = ?1
             UNION ALL SELECT 1 FROM conversation_history_creations WHERE id = ?1
             UNION ALL SELECT 1 FROM conversation_deletions WHERE id = ?1",
            [id.as_str()],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// A conversation as it enters the index.
pub struct NewConversation<'a> {
    pub id: &'a ConversationId,
    pub target: &'a ConversationTarget,
    pub model: Option<&'a ModelSelection>,
    pub browser_profile: Option<&'a BrowserProfileName>,
    pub system_prompt: Option<&'a str>,
    pub commands: Option<&'a [String]>,
    pub plugin_versions: &'a BTreeMap<String, String>,
    pub context_limit: Option<u32>,
    /// The execution-context revision it starts at: 0, or a Fork's source's
    /// at the Fork, which the context blocks its copied transcript name.
    pub context_version: u64,
    /// When it was created, and last active.
    pub at: Timestamp,
}

/// Inserts `new`, unless a conversation has its id in any spelling; answers
/// the rows it inserted.
pub fn insert_conversation(
    connection: &Connection,
    new: &NewConversation<'_>,
) -> Result<usize, StorageError> {
    let inserted = connection.execute(
        "INSERT INTO conversations (id, target_device_id, target_path, context_version, model,
           created_at, updated_at, browser_profile, system_prompt, commands, plugin_versions, context_limit)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT (id) DO NOTHING",
        params![
            new.id.as_str(),
            new.target.device.as_str(),
            new.target.path,
            revision_column(new.context_version),
            new.model.map(to_json),
            new.at.as_millisecond(),
            new.browser_profile.map(BrowserProfileName::as_str),
            new.system_prompt,
            new.commands.map(|commands| to_json(&commands)),
            versions_column(new.plugin_versions),
            new.context_limit,
        ],
    )?;
    Ok(inserted)
}

/// The `plugin_versions` column of `versions`: null for none.
fn versions_column(versions: &BTreeMap<String, String>) -> Option<String> {
    (!versions.is_empty()).then(|| to_json(versions))
}

/// A revision as the INTEGER column holds it. The output revision advances
/// by one per save, so no revision the backend acknowledges comes near
/// `i64::MAX`; a larger one is held as the largest the column keeps, which
/// acknowledges everything as the larger number would.
fn revision_column(revision: u64) -> i64 {
    i64::try_from(revision).unwrap_or(i64::MAX)
}

pub fn conversation_by_id(
    connection: &Connection,
    id: &ConversationId,
) -> Result<Option<ConversationRecord>, StorageError> {
    let mut statement = connection.prepare(&format!(
        "SELECT {CONVERSATION_COLUMNS} FROM conversations WHERE id = ?1"
    ))?;
    let mut rows = statement.query([id.as_str()])?;
    rows.next()?.map(conversation_row).transpose()
}

/// A `conversations` row, read from its columns in `CONVERSATION_COLUMNS`.
fn conversation_row(row: &Row<'_>) -> Result<ConversationRecord, StorageError> {
    const TABLE: &str = "conversations";
    let model: Option<String> = row.get("model")?;
    let model = model.map(|text| json(TABLE, "model", &text)).transpose()?;
    Ok(ConversationRecord {
        id: decode(
            TABLE,
            "id",
            ConversationId::try_from(row.get::<_, String>("id")?),
        )?,
        target: ConversationTarget {
            device: decode(TABLE, "target_device_id", DeviceId::try_from(row.get::<_, String>("target_device_id")?))?,
            path: row.get("target_path")?,
        },
        context_version: decode(
            TABLE,
            "context_version",
            u64::try_from(row.get::<_, i64>("context_version")?),
        )?,
        model,
        created_at: instant(row, TABLE, "created_at")?,
        updated_at: instant(row, TABLE, "updated_at")?,
        released: row.get("released")?,
        work_revision: decode(
            "conversation_work",
            "revision",
            u64::try_from(row.get::<_, i64>("work_revision")?),
        )?,
        devices_revision: decode(
            TABLE,
            "devices_revision",
            u64::try_from(row.get::<_, i64>("devices_revision")?),
        )?,
        waits: decode("waits_for_user", "said_at", serde_json::from_str::<Vec<i64>>(&row.get::<_, String>("waits")?))?
            .into_iter()
            .map(|said| decode("waits_for_user", "said_at", Timestamp::from_millisecond(said)))
            .collect::<Result<_, _>>()?,
        browser_profile: row
            .get::<_, Option<String>>("browser_profile")?
            .map(|name| decode(TABLE, "browser_profile", BrowserProfileName::try_from(name)))
            .transpose()?,
        browser_profile_revision: decode(
            TABLE,
            "browser_profile_revision",
            u64::try_from(row.get::<_, i64>("browser_profile_revision")?),
        )?,
        system_prompt: row.get("system_prompt")?,
        commands: row
            .get::<_, Option<String>>("commands")?
            .map(|text| decode(TABLE, "commands", serde_json::from_str::<Vec<String>>(&text)))
            .transpose()?,
        plugin_versions: row
            .get::<_, Option<String>>("plugin_versions")?
            .map(|text| decode(TABLE, "plugin_versions", serde_json::from_str::<BTreeMap<String, String>>(&text)))
            .transpose()?
            .unwrap_or_default(),
        context_limit: row
            .get::<_, Option<i64>>("context_limit")?
            .map(|tokens| decode(TABLE, "context_limit", u32::try_from(tokens)))
            .transpose()?,
    })
}

/// A device attached to a conversation: a device the conversation reaches besides its primary one.
/// A Fork keeps its source's in its operation's metadata. It has no name of
/// its own: it goes by its device's, which [`AttachedDevice`] carries as read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttachedDeviceRecord {
    #[garde(skip)]
    pub device: DeviceId,
    /// The directory its commands start in, fixed when it was attached: the
    /// conversation's directory there for a departed primary target; none
    /// for a device `jush device attach` attached, whose commands start in its
    /// home.
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(skip)]
    pub cwd: Option<String>,
}

/// An attached device as the conversation reaches it: its device, the name it
/// goes by, which is its device's current name, with `-2`, `-3` and so on
/// after the name when the primary device or a device attached before it goes by
/// that name already, and the directory its commands start in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachedDevice {
    pub device: DeviceId,
    pub name: String,
    pub cwd: Option<String>,
}

impl AttachedDevice {
    /// What storage keeps of it, which a Fork copies.
    pub fn record(&self) -> AttachedDeviceRecord {
        AttachedDeviceRecord {
            device: self.device.clone(),
            cwd: self.cwd.clone(),
        }
    }
}

impl CoreStore {
    /// The conversation's attached devices, first attached first.
    pub async fn attached_devices(
        &self,
        id: ConversationId,
    ) -> Result<Vec<AttachedDevice>, StorageError> {
        let listed = self
            .call(move |connection, _| attached_rows(connection, &id))
            .await?;
        Ok(listed.into_iter().map(|(device, _)| device).collect())
    }

    /// The conversation's attached devices with when each was attached, first
    /// attached first, as the web app lists them.
    pub async fn attached_device_listing(
        &self,
        id: ConversationId,
    ) -> Result<Vec<(AttachedDevice, Timestamp)>, StorageError> {
        self.call(move |connection, _| attached_rows(connection, &id))
            .await
    }
}

/// The two ends of a target switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchEnds {
    /// The device the switch leaves, attached afterwards where it was left.
    pub departed: (DeviceId, String),
    /// The device the switch reaches, detached if it was attached: a device is
    /// primary or attached, never both.
    pub arriving: DeviceId,
}

/// What a target switch's write did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchWrite {
    /// The switch is made: where it went from and to, and the
    /// execution-context revision it made.
    Switched { switch: TargetSwitch, revision: u64 },
    /// The destination selects what the conversation has: nothing changed.
    Unchanged,
    /// The target is no longer the one the switch started from.
    Conflict,
    /// The core has no device of the destination.
    DeviceUnknown,
}

impl CoreStore {
    /// The target switch's write, against `expected`, the target the switch
    /// started from, and `from`, what it resolved to.
    ///
    /// It selects `to`'s directory (`crates/core-store/src/selection.rs`),
    /// all in one transaction, so of two switches from one target exactly
    /// one wins.
    ///
    /// The winner records the switch for every node's next context block and
    /// advances the execution-context revision, which it answers.
    pub async fn switch_conversation_target(
        &self,
        id: ConversationId,
        expected: ConversationTarget,
        from: ExecutionTarget,
        to: ConversationTarget,
        ends: SwitchEnds,
    ) -> Result<SwitchWrite, StorageError> {
        self.call(move |connection, now| {
            let transaction = connection.transaction()?;
            let target = match select(&transaction, &to)? {
                Ok(target) => target,
                Err(DeviceUnknown) => return Ok(SwitchWrite::DeviceUnknown),
            };
            if target == expected {
                return Ok(SwitchWrite::Unchanged);
            }
            let switch = TargetSwitch {
                from,
                to: execution_target(&transaction, &target)?,
            };
            // `IS` compares NULL as equal to NULL, which `=` does not.
            let revision: Option<i64> = transaction.query_row(
                "UPDATE conversations SET target_device_id = ?2, target_path = ?3,
                   last_switch = ?4, last_switch_revision = context_version + 1,
                   context_version = context_version + 1, updated_at = ?5
                 WHERE id = ?1 AND target_device_id = ?6 AND target_path IS ?7
                 RETURNING context_version",
                params![
                    id.as_str(),
                    target.device.as_str(),
                    target.path,
                    to_json(&switch),
                    now.as_millisecond(),
                    expected.device.as_str(),
                    expected.path
                ],
                |row| row.get(0),
            ).optional()?;
            let Some(revision) = revision else {
                return Ok(SwitchWrite::Conflict);
            };
            let revision = decode("conversations", "context_version", u64::try_from(revision))?;
            let SwitchEnds { departed: (departed, cwd), arriving } = ends;
            let removed = transaction.execute(
                "DELETE FROM conversation_devices WHERE conversation_id = ?1 AND device_id = ?2",
                params![id.as_str(), arriving.as_str()],
            )?;
            if removed > 0 {
                raise_devices_revision(&transaction, &id)?;
            }
            if departed != arriving {
                let attached = AttachedDeviceRecord {
                    device: departed,
                    cwd: Some(cwd),
                };
                insert_attached_device(&transaction, &id, &attached, now)?;
            }
            // The attached devices' names avoid the primary device's, so a new
            // primary can change them.
            let attached: bool = transaction.query_row(
                "SELECT EXISTS (SELECT 1 FROM conversation_devices WHERE conversation_id = ?1)",
                [id.as_str()],
                |row| row.get(0),
            )?;
            if attached {
                raise_devices_revision(&transaction, &id)?;
            }
            transaction.commit()?;
            Ok(SwitchWrite::Switched { switch, revision })
        })
        .await
    }
}

/// The conversation's attached devices, first attached first, each by its device's
/// current name.
///
/// - A device whose name the primary device or one attached before it goes by already
///   takes the first free `name-2`, `name-3` and so on, so no name stands for two
///   devices and a name stays the same device while the target, the devices and their
///   devices' names do.
/// - devices attached at one time, as a Fork's are, keep the order they were
///   attached in, which their row ids hold.
/// - The primary device goes by its own name.
fn attached_rows(
    connection: &Connection,
    id: &ConversationId,
) -> Result<Vec<(AttachedDevice, Timestamp)>, StorageError> {
    const TABLE: &str = "conversation_devices";
    let primary: Option<String> = connection
        .prepare_cached(
            "SELECT device.name FROM conversations conversation
               JOIN devices device ON device.id = conversation.target_device_id
             WHERE conversation.id = ?1",
        )?
        .query_row([id.as_str()], |row| row.get(0))
        .optional()?;
    let mut statement = connection.prepare_cached(
        "SELECT attached.device_id, device.name, attached.cwd, attached.attached_at
         FROM conversation_devices attached JOIN devices device ON device.id = attached.device_id
         WHERE attached.conversation_id = ?1
         ORDER BY attached.attached_at, attached.rowid",
    )?;
    let mut rows = statement.query([id.as_str()])?;
    let mut taken: std::collections::HashSet<String> = primary.into_iter().collect();
    let mut attached = Vec::new();
    while let Some(row) = rows.next()? {
        let device: String = row.get("name")?;
        let mut name = device.clone();
        let mut suffix = 2;
        while taken.contains(&name) {
            name = format!("{device}-{suffix}");
            suffix += 1;
        }
        taken.insert(name.clone());
        let each = AttachedDevice {
            device: decode(
                TABLE,
                "device_id",
                DeviceId::try_from(row.get::<_, String>("device_id")?),
            )?,
            name,
            cwd: row.get("cwd")?,
        };
        attached.push((each, instant(row, TABLE, "attached_at")?));
    }
    Ok(attached)
}

/// Attaches `attached` to the conversation. A device attached already keeps
/// its row, and one revoked is not attached; the answer is then false. For a
/// transaction that attaches devices with its other writes, such as a target
/// switch's, whose departed device may be the one revoked, or a Fork's.
pub fn insert_attached_device(
    connection: &Connection,
    conversation: &ConversationId,
    attached: &AttachedDeviceRecord,
    now: Timestamp,
) -> Result<bool, StorageError> {
    let inserted = connection.execute(
        "INSERT INTO conversation_devices (conversation_id, device_id, cwd, attached_at)
         SELECT ?1, ?2, ?3, ?4 WHERE EXISTS (SELECT 1 FROM devices WHERE id = ?2)
         ON CONFLICT (conversation_id, device_id) DO NOTHING",
        params![
            conversation.as_str(),
            attached.device.as_str(),
            attached.cwd,
            now.as_millisecond()
        ],
    )? == 1;
    if inserted {
        raise_devices_revision(connection, conversation)?;
    }
    Ok(inserted)
}

/// Whether the conversation reaches `device`: its primary device, or a device
/// attached to it.
fn reaches_device(
    connection: &Connection,
    conversation: &ConversationId,
    device: &DeviceId,
) -> Result<bool, StorageError> {
    Ok(connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM conversation_devices WHERE conversation_id = ?1 AND device_id = ?2)
             OR EXISTS (SELECT 1 FROM conversations WHERE id = ?1 AND target_device_id = ?2)",
        params![conversation.as_str(), device.as_str()],
        |row| row.get(0),
    )?)
}

/// Raises the revision of the conversation's attached devices, which its
/// summary carries, so a page that shows them reads them again.
pub fn raise_devices_revision(
    connection: &Connection,
    conversation: &ConversationId,
) -> Result<(), StorageError> {
    connection.execute(
        "UPDATE conversations SET devices_revision = devices_revision + 1 WHERE id = ?1",
        [conversation.as_str()],
    )?;
    Ok(())
}

/// Advances the conversation's execution-context revision, which every node
/// observes before its next inference.
pub(crate) fn advance_context(
    connection: &Connection,
    conversation: &ConversationId,
) -> Result<(), StorageError> {
    connection.execute(
        "UPDATE conversations SET context_version = context_version + 1 WHERE id = ?1",
        [conversation.as_str()],
    )?;
    Ok(())
}
