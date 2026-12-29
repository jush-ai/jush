//! Private settings follow the original root at every depth, never the
//! caller of a temporary assignment. Shares can change without a new round.

use std::sync::Arc;

use jush_core_store::StorageError;
use jush_core_store::agent_settings::SettingsScope;
use jush_core_store::columns::{decode, to_json};
use jush_web_api_protocol::ids::ConversationId;
use rusqlite::{Connection, OptionalExtension};

use super::Sharing;

pub(super) struct PrivateSettings(pub Arc<dyn Sharing>);

impl SettingsScope for PrivateSettings {
    fn inherited_from(&self, db: &Connection, id: &ConversationId) -> Result<Option<ConversationId>, StorageError> {
        let root = db.prepare_cached(
            "SELECT root_conversation_id FROM subagent_conversations WHERE conversation_id = ?1",
        )?.query_row([id.as_str()], |row| row.get::<_, Option<String>>(0)).optional()?.flatten();
        let Some(root) = root else { return Ok(None) };
        if self.0.shared(db, id)? { return Ok(None) }
        Ok(Some(decode("subagent_conversations", "root_conversation_id", ConversationId::try_from(root))?))
    }

    fn inheritors(
        &self, db: &Connection, owner: &ConversationId, readers: &[ConversationId],
    ) -> Result<Vec<ConversationId>, StorageError> {
        // Keep the readers on the outside of the join. Starting at the
        // root's index would visit every member the team has ever had.
        let mut query = db.prepare_cached(
            "SELECT conversation_id FROM json_each(?2) AS reader
               CROSS JOIN subagent_conversations ON conversation_id = reader.value
              WHERE root_conversation_id = ?1",
        )?;
        let mut rows = query.query([owner.as_str(), &to_json(&readers)])?;
        let mut private = Vec::new();
        while let Some(row) = rows.next()? {
            let id = decode("subagent_conversations", "conversation_id", ConversationId::try_from(row.get::<_, String>(0)?))?;
            if !self.0.shared(db, &id)? { private.push(id) }
        }
        Ok(private)
    }
}
