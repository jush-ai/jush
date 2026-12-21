//! What the calls of a conversation's plugins wait for the user for, such as
//! a credential request's card, by the plugin and the call.
//!
//! A wait ends when its plugin says it no longer waits, when its call ends,
//! when its conversation is archived, and when the core opens again, since
//! the calls that waited ended with the run before. The sidebar marks a
//! conversation with a wait the user has not read.

use jush_web_api_protocol::ids::ConversationId;
use rusqlite::params;

use super::StorageError;
use super::columns::decode;
use super::store::CoreStore;

/// A wait for the user, as an ACP client is told of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitForUser {
    pub plugin: String,
    pub call: String,
    /// What the call waits for, in the plugin's words.
    pub title: String,
}

impl CoreStore {
    /// Records that the call `call` of the plugin `plugin` waits for the
    /// user of the conversation for `title`, unread, in place of what it
    /// said before. Answers whether it was recorded: a conversation that is
    /// gone or archived takes none.
    pub async fn wait_for_user(
        &self,
        plugin: String,
        call: String,
        conversation: ConversationId,
        title: String,
    ) -> Result<bool, StorageError> {
        self.call(move |connection, now| {
            let written = connection.execute(
                "INSERT INTO waits_for_user (plugin, call, conversation_id, title, created_at, read)
                 SELECT ?1, ?2, id, ?4, ?5, 0 FROM conversations WHERE id = ?3 AND archived_at IS NULL
                 ON CONFLICT (plugin, call) DO UPDATE SET title = excluded.title, read = 0",
                params![plugin, call, conversation.as_str(), title, now.as_millisecond()],
            )?;
            Ok(written > 0)
        })
        .await
    }

    /// Ends the wait of the call `call` of the plugin `plugin`, and answers
    /// its conversation; none when it had none.
    pub async fn end_wait_for_user(&self, plugin: String, call: String) -> Result<Option<ConversationId>, StorageError> {
        self.call(move |connection, _| {
            let mut statement = connection
                .prepare_cached("DELETE FROM waits_for_user WHERE plugin = ?1 AND call = ?2 RETURNING conversation_id")?;
            let mut rows = statement.query(params![plugin, call])?;
            let Some(row) = rows.next()? else {
                return Ok(None);
            };
            let id: String = row.get(0)?;
            Ok(Some(decode("waits_for_user", "conversation_id", ConversationId::try_from(id.as_str()))?))
        })
        .await
    }

    /// The waits for the user of the conversation, oldest first.
    pub async fn waits_for_user(&self, conversation: ConversationId) -> Result<Vec<WaitForUser>, StorageError> {
        self.call(move |connection, _| {
            connection
                .prepare_cached(
                    "SELECT plugin, call, title FROM waits_for_user
                     WHERE conversation_id = ?1 ORDER BY created_at, plugin, call",
                )?
                .query_map([conversation.as_str()], |row| {
                    Ok(WaitForUser {
                        plugin: row.get(0)?,
                        call: row.get(1)?,
                        title: row.get(2)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()
                .map_err(StorageError::from)
        })
        .await
    }

    /// Ends every wait for the user, as the core opens: the calls that
    /// waited ended with the run before.
    pub async fn end_waits_for_user(&self) -> Result<(), StorageError> {
        self.call(move |connection, _| {
            connection.execute("DELETE FROM waits_for_user", [])?;
            Ok(())
        })
        .await
    }
}
