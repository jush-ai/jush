//! The conversations whose work a graceful shutdown began to interrupt: a
//! root's running turn, or only its subagents' while the root rested.
//!
//! The shutdown marks each such conversation before it aborts the work, so a
//! shutdown cut short still leaves a mark for every one it began to interrupt.
//! The next start finds them here, without reading any conversation's database,
//! and resumes each once.
//!
//! A crash writes no mark. A mark goes with its conversation.

use jush_web_api_protocol::ids::{ConversationId, UserId};

use super::StorageError;
use super::columns::decode;
use super::control::ControlService;
use super::delegation::Assignments;

/// A conversation a shutdown marked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterruptedTurn {
    pub conversation: ConversationId,
    /// Its root's turn ran; false when only its subagents worked.
    pub root: bool,
}

impl Assignments<'_> {
    /// A mark belongs to the same conversation as the work it keeps alive.
    pub async fn marked(&self, user: UserId) -> Result<Vec<ConversationId>, StorageError> {
        Ok(self.0.interrupted_turns(user).await?.into_iter().map(|mark| mark.conversation).collect())
    }
}

impl ControlService {
    /// Marks the conversation as one whose work the shutdown is about to
    /// interrupt: its root's running turn when `root`, else only its
    /// subagents'. A conversation that is gone is not marked, and one still
    /// marked by an earlier shutdown keeps its root's.
    pub async fn mark_interrupted_turn(&self, conversation: ConversationId, root: bool) -> Result<(), StorageError> {
        self.call(move |connection, _| {
            connection.execute(
                "INSERT INTO interrupted_turns (conversation_id, root)
                   SELECT id, ?2 FROM conversations WHERE id = ?1
                   ON CONFLICT (conversation_id) DO UPDATE SET root = MAX(root, excluded.root)",
                rusqlite::params![conversation.as_str(), root],
            )?;
            Ok(())
        })
        .await
    }

    /// The owners of the conversations a shutdown marked.
    pub async fn interrupted_turn_owners(&self) -> Result<Vec<UserId>, StorageError> {
        self.call(|connection, _| {
            let mut statement = connection.prepare(
                "SELECT DISTINCT conversations.user_id FROM interrupted_turns
                   JOIN conversations ON conversations.id = interrupted_turns.conversation_id
                   ORDER BY conversations.user_id",
            )?;
            let mut rows = statement.query([])?;
            let mut owners = Vec::new();
            while let Some(row) = rows.next()? {
                owners.push(decode(
                    "conversations",
                    "user_id",
                    UserId::try_from(row.get::<_, String>(0)?),
                )?);
            }
            Ok(owners)
        })
        .await
    }

    /// `owner`'s marked conversations, the last changed first.
    pub async fn interrupted_turns(&self, owner: UserId) -> Result<Vec<InterruptedTurn>, StorageError> {
        self.call(move |connection, _| {
            let mut statement = connection.prepare(
                "SELECT interrupted_turns.conversation_id, interrupted_turns.root FROM interrupted_turns
                   JOIN conversations ON conversations.id = interrupted_turns.conversation_id
                   WHERE conversations.user_id = ?1
                   ORDER BY conversations.updated_at DESC, interrupted_turns.conversation_id",
            )?;
            let mut rows = statement.query([owner.as_str()])?;
            let mut marked = Vec::new();
            while let Some(row) = rows.next()? {
                marked.push(InterruptedTurn {
                    conversation: decode(
                        "interrupted_turns",
                        "conversation_id",
                        ConversationId::try_from(row.get::<_, String>(0)?),
                    )?,
                    root: row.get(1)?,
                });
            }
            Ok(marked)
        })
        .await
    }

    /// Whether `conversation` still has a shutdown mark whose root's turn was
    /// interrupted (`root = 1`).
    pub async fn has_interrupted_root_turn(
        &self,
        conversation: ConversationId,
    ) -> Result<bool, StorageError> {
        self.call(move |connection, _| {
            let exists: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM interrupted_turns WHERE conversation_id = ?1 AND root = 1)",
                [conversation.as_str()],
                |row| row.get(0),
            )?;
            Ok(exists)
        })
        .await
    }

    /// Removes the conversation's mark, as its start takes it up; false
    /// when it is no longer there.
    pub async fn take_interrupted_turn(&self, conversation: ConversationId) -> Result<bool, StorageError> {
        self.call(move |connection, _| {
            let removed = connection.execute(
                "DELETE FROM interrupted_turns WHERE conversation_id = ?1",
                [conversation.as_str()],
            )?;
            Ok(removed == 1)
        })
        .await
    }
}
