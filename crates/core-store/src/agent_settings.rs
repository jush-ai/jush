//! A program's prompt, command list and plugin versions have one owner.
//! The native extension supplies the scope, never a second set of values.
//! Resolve the owner on the index connection that reads or changes them.

use std::collections::BTreeMap;

use jush_web_api_protocol::ids::ConversationId;
use rusqlite::{Connection, OptionalExtension};

use crate::StorageError;
use crate::columns::decode;
use crate::store::CoreStore;

#[derive(Default)]
pub struct AgentSettings {
    /// None for Jush's own prompt.
    pub system_prompt: Option<String>,
    /// Paths without `jush`; none for every command.
    pub commands: Option<Vec<String>>,
    /// A plugin not named here runs on its current version.
    pub plugin_versions: BTreeMap<String, String>,
}

pub trait SettingsScope: Send + Sync {
    /// None if the conversation owns its settings.
    fn inherited_from(&self, db: &Connection, id: &ConversationId) -> Result<Option<ConversationId>, StorageError>;

    /// Only readers with settings in memory can need a refresh.
    fn inheritors(
        &self, db: &Connection, owner: &ConversationId, readers: &[ConversationId],
    ) -> Result<Vec<ConversationId>, StorageError>;
}

impl CoreStore {
    /// A native extension can be installed after the core has opened.
    pub fn install_settings_scope(&self, scope: impl SettingsScope + 'static) {
        self.settings_scope.get_or_init(|| Box::new(scope));
    }

    pub async fn settings_inheritors(
        &self, owner: ConversationId, readers: Vec<ConversationId>,
    ) -> Result<Vec<ConversationId>, StorageError> {
        if readers.is_empty() || self.settings_scope.get().is_none() { return Ok(Vec::new()) }
        let scope = self.settings_scope.clone();
        self.read(move |db, _| scope.get().expect("installed scope").inheritors(db, &owner, &readers)).await
    }

    async fn read_settings<T: Send + 'static>(
        &self, id: ConversationId,
        read: impl FnOnce(&Connection, ConversationId) -> Result<T, StorageError> + Send + 'static,
    ) -> Result<T, StorageError> {
        let scope = self.settings_scope.clone();
        self.read(move |db, _| {
            let owner = match scope.get() {
                Some(scope) => scope.inherited_from(db, &id)?,
                None => None,
            };
            read(db, owner.unwrap_or(id))
        }).await
    }

    pub async fn agent_settings(&self, id: ConversationId) -> Result<AgentSettings, StorageError> {
        self.read_settings(id, |db, owner| owned_settings(db, &owner)).await
    }

    /// A hook needs the routing decision, not the text of the prompt.
    pub async fn conversation_plugin_versions(
        &self, id: ConversationId,
    ) -> Result<(ConversationId, BTreeMap<String, String>), StorageError> {
        self.read_settings(id, |db, owner| {
            let text = db.prepare_cached("SELECT plugin_versions FROM conversations WHERE id = ?1")?
                .query_row([owner.as_str()], |row| row.get::<_, Option<String>>(0)).optional()?.flatten();
            Ok((owner, versions(text)?))
        }).await
    }
}

/// The named owner's settings, also the initial values of an independent copy.
pub fn owned_settings(db: &Connection, owner: &ConversationId) -> Result<AgentSettings, StorageError> {
    let mut statement = db.prepare_cached("SELECT system_prompt, commands, plugin_versions FROM conversations WHERE id = ?1")?;
    let mut rows = statement.query([owner.as_str()])?;
    let row = rows.next()?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    Ok(AgentSettings {
        system_prompt: row.get(0)?,
        commands: row.get::<_, Option<String>>(1)?
            .map(|s| decode("conversations", "commands", serde_json::from_str(&s))).transpose()?,
        plugin_versions: versions(row.get(2)?)?,
    })
}

fn versions(text: Option<String>) -> Result<BTreeMap<String, String>, StorageError> {
    Ok(text.map(|s| decode("conversations", "plugin_versions", serde_json::from_str(&s))).transpose()?.unwrap_or_default())
}
