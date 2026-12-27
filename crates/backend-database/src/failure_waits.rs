//! The conversations whose root's last turn waits for its failure to pass, at
//! the time its vendor named.
//!
//! The backend writes a row as such a turn rests, and takes it as the time
//! comes. The rows outlast a restart, so the next start keeps each time without
//! reading any conversation's database. A row goes with its conversation.

use jush_shared_types::{BlockId, Timestamp};
use jush_web_api_protocol::ids::{ConversationId, CredentialId, UserId};

use super::StorageError;
use super::columns::decode;
use super::control::ControlService;

const TABLE: &str = "failure_waits";

/// What a failed turn waits for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailureWait {
    /// The record of the failure.
    pub error: BlockId,
    /// When the vendor takes requests again.
    pub retry_at: Timestamp,
    /// The account the vendor refused; none for an entry without accounts.
    pub account: Option<CredentialId>,
}

impl ControlService {
    /// Writes what the conversation's last turn waits for, in place of what it
    /// waited for before. A conversation that is gone gets no row.
    pub async fn keep_failure_wait(&self, conversation: ConversationId, wait: FailureWait) -> Result<(), StorageError> {
        self.call(move |connection, _| {
            connection.execute(
                "INSERT INTO failure_waits (conversation_id, error_id, retry_at, account_id)
                   SELECT id, ?2, ?3, ?4 FROM conversations WHERE id = ?1
                   ON CONFLICT (conversation_id)
                   DO UPDATE SET error_id = excluded.error_id, retry_at = excluded.retry_at,
                     account_id = excluded.account_id",
                rusqlite::params![
                    conversation.as_str(),
                    wait.error.as_str(),
                    wait.retry_at.as_millisecond(),
                    wait.account.as_ref().map(CredentialId::as_str),
                ],
            )?;
            Ok(())
        })
        .await
    }

    /// Removes the conversation's wait `wait`; false when it is gone, or was
    /// replaced by another failure's or another time's.
    pub async fn take_failure_wait(&self, conversation: ConversationId, wait: FailureWait) -> Result<bool, StorageError> {
        self.call(move |connection, _| {
            let removed = connection.execute(
                "DELETE FROM failure_waits WHERE conversation_id = ?1 AND error_id = ?2 AND retry_at = ?3",
                rusqlite::params![conversation.as_str(), wait.error.as_str(), wait.retry_at.as_millisecond()],
            )?;
            Ok(removed == 1)
        })
        .await
    }

    /// The owners of the conversations that wait.
    pub async fn failure_wait_owners(&self) -> Result<Vec<UserId>, StorageError> {
        self.call(|connection, _| {
            let mut statement = connection.prepare(
                "SELECT DISTINCT conversations.user_id FROM failure_waits
                   JOIN conversations ON conversations.id = failure_waits.conversation_id
                   ORDER BY conversations.user_id",
            )?;
            let mut rows = statement.query([])?;
            let mut owners = Vec::new();
            while let Some(row) = rows.next()? {
                owners.push(decode("conversations", "user_id", UserId::try_from(row.get::<_, String>(0)?))?);
            }
            Ok(owners)
        })
        .await
    }

    /// `owner`'s conversations that wait, the first to go on first.
    pub async fn failure_waits(&self, owner: UserId) -> Result<Vec<(ConversationId, FailureWait)>, StorageError> {
        self.call(move |connection, _| {
            let mut statement = connection.prepare(
                "SELECT failure_waits.conversation_id, error_id, retry_at, account_id FROM failure_waits
                   JOIN conversations ON conversations.id = failure_waits.conversation_id
                   WHERE conversations.user_id = ?1
                   ORDER BY retry_at",
            )?;
            let mut rows = statement.query([owner.as_str()])?;
            let mut waits = Vec::new();
            while let Some(row) = rows.next()? {
                let conversation = decode(TABLE, "conversation_id", ConversationId::try_from(row.get::<_, String>(0)?))?;
                let account: Option<String> = row.get(3)?;
                let wait = FailureWait {
                    error: decode(TABLE, "error_id", BlockId::try_from(row.get::<_, String>(1)?))?,
                    retry_at: decode(TABLE, "retry_at", Timestamp::from_millisecond(row.get(2)?))?,
                    account: account
                        .map(|account| decode(TABLE, "account_id", CredentialId::try_from(account)))
                        .transpose()?,
                };
                waits.push((conversation, wait));
            }
            Ok(waits)
        })
        .await
    }
}
