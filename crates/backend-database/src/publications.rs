//! Publications: files an agent published at an address that stays.
//!
//! A publication is found by the key in its address, or by its owner and its
//! name. It has a version for each time it was published, each the whole of its
//! files, and the one with the highest number is in use. A version never
//! changes, and names its files' blobs, which a collection keeps for it.

use jush_shared_types::{BlobRef, Timestamp};
use jush_web_api_protocol::ids::{ConversationId, PublicationId, PublicationKey, UserId};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use serde::{Deserialize, Serialize};

use super::StorageError;
use super::columns::{decode, instant};
use super::control::ControlService;

/// A file of a version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PublishedFile {
    /// Its path in the publication, with `/` between its parts.
    pub path: String,
    pub blob: BlobRef,
    pub size: u64,
    pub media_type: String,
}

/// A publication's version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicationVersion {
    pub number: u32,
    pub published_at: Timestamp,
    /// The conversation whose agent published it; none for the user.
    pub conversation: Option<ConversationId>,
    /// The version whose files it brought back.
    pub restores: Option<u32>,
    pub files: Vec<PublishedFile>,
}

/// A publication with its version in use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicationRecord {
    pub id: PublicationId,
    pub key: PublicationKey,
    pub owner: UserId,
    pub name: String,
    pub current: PublicationVersion,
}

/// A version to publish, which takes its number as it is stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewVersion {
    pub published_at: Timestamp,
    pub conversation: Option<ConversationId>,
    pub files: Vec<PublishedFile>,
}

impl NewVersion {
    fn numbered(self, number: u32) -> PublicationVersion {
        let Self { published_at, conversation, files } = self;
        PublicationVersion { number, published_at, conversation, restores: None, files }
    }
}

/// What publishing did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Published {
    /// There is a new version, the one in use now. `before` is the one it
    /// replaced, none for a new publication.
    New {
        publication: PublicationRecord,
        before: Option<PublicationVersion>,
    },
    /// The files put are those of the version in use, so there is no new one.
    Unchanged(PublicationRecord),
}

const COLUMNS: &str = "p.id, p.key, p.user_id, p.name,
    v.number, v.published_at, v.conversation_id, v.restores, v.files";

/// A publication `p` beside its version `v` in use.
const IN_USE: &str = "publications p JOIN publication_versions v ON v.publication_id = p.id
    AND v.number = (SELECT max(number) FROM publication_versions WHERE publication_id = p.id)";

fn version_row(row: &Row<'_>) -> Result<PublicationVersion, StorageError> {
    const TABLE: &str = "publication_versions";
    let conversation: Option<String> = row.get("conversation_id")?;
    Ok(PublicationVersion {
        number: row.get("number")?,
        published_at: instant(row, TABLE, "published_at")?,
        conversation: conversation
            .map(|id| decode(TABLE, "conversation_id", ConversationId::try_from(id)))
            .transpose()?,
        restores: row.get("restores")?,
        files: decode(TABLE, "files", serde_json::from_str(&row.get::<_, String>("files")?))?,
    })
}

fn publication_row(row: &Row<'_>) -> Result<PublicationRecord, StorageError> {
    const TABLE: &str = "publications";
    Ok(PublicationRecord {
        id: decode(TABLE, "id", PublicationId::try_from(row.get::<_, String>("id")?))?,
        key: decode(TABLE, "key", PublicationKey::try_from(row.get::<_, String>("key")?))?,
        owner: decode(TABLE, "user_id", UserId::try_from(row.get::<_, String>("user_id")?))?,
        name: row.get("name")?,
        current: version_row(row)?,
    })
}

fn named(connection: &Connection, owner: &UserId, name: &str) -> Result<Option<PublicationRecord>, StorageError> {
    connection
        .query_row(
            &format!("SELECT {COLUMNS} FROM {IN_USE} WHERE p.user_id = ?1 AND p.name = ?2"),
            params![owner.as_str(), name],
            |row| Ok(publication_row(row)),
        )
        .optional()?
        .transpose()
}

fn add_version(transaction: &Transaction<'_>, id: &PublicationId, version: &PublicationVersion) -> Result<(), StorageError> {
    let files = serde_json::to_string(&version.files).expect("a version's files serialize");
    transaction.execute(
        "INSERT INTO publication_versions (publication_id, number, published_at, conversation_id, restores, files)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            id.as_str(),
            version.number,
            version.published_at.as_millisecond(),
            version.conversation.as_ref().map(ConversationId::as_str),
            version.restores,
            files,
        ],
    )?;
    Ok(())
}

impl ControlService {
    /// The publication whose address holds `key`.
    pub async fn publication(&self, key: PublicationKey) -> Result<Option<PublicationRecord>, StorageError> {
        self.call(move |connection, _| {
            connection
                .query_row(
                    &format!("SELECT {COLUMNS} FROM {IN_USE} WHERE p.key = ?1"),
                    [key.as_str()],
                    |row| Ok(publication_row(row)),
                )
                .optional()?
                .transpose()
        })
        .await
    }

    /// `owner`'s publications, by name.
    pub async fn publications(&self, owner: UserId) -> Result<Vec<PublicationRecord>, StorageError> {
        self.call(move |connection, _| {
            let mut statement =
                connection.prepare(&format!("SELECT {COLUMNS} FROM {IN_USE} WHERE p.user_id = ?1 ORDER BY p.name"))?;
            let mut rows = statement.query([owner.as_str()])?;
            let mut publications = Vec::new();
            while let Some(row) = rows.next()? {
                publications.push(publication_row(row)?);
            }
            Ok(publications)
        })
        .await
    }

    /// `owner`'s publication `name`.
    pub async fn publication_named(&self, owner: UserId, name: String) -> Result<Option<PublicationRecord>, StorageError> {
        self.call(move |connection, _| named(connection, &owner, &name)).await
    }

    /// The versions of `owner`'s publication `id`, newest first; none when
    /// the owner has no such publication.
    pub async fn publication_versions(
        &self,
        owner: UserId,
        id: PublicationId,
    ) -> Result<Vec<PublicationVersion>, StorageError> {
        self.call(move |connection, _| {
            let mut statement = connection.prepare(
                "SELECT v.number, v.published_at, v.conversation_id, v.restores, v.files
                 FROM publication_versions v JOIN publications p ON p.id = v.publication_id
                 WHERE p.id = ?1 AND p.user_id = ?2 ORDER BY v.number DESC",
            )?;
            let mut rows = statement.query([id.as_str(), owner.as_str()])?;
            let mut versions = Vec::new();
            while let Some(row) = rows.next()? {
                versions.push(version_row(row)?);
            }
            Ok(versions)
        })
        .await
    }

    /// Publishes `version` as `owner`'s `name`: its next version, or the first
    /// of a new publication with the id and the key `fresh`.
    pub async fn publish(
        &self,
        owner: UserId,
        name: String,
        fresh: (PublicationId, PublicationKey),
        version: NewVersion,
    ) -> Result<Published, StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            let found = named(&transaction, &owner, &name)?;
            let published = match found {
                Some(publication) if publication.current.files == version.files => Published::Unchanged(publication),
                Some(mut publication) => {
                    let version = version.numbered(publication.current.number + 1);
                    add_version(&transaction, &publication.id, &version)?;
                    let before = std::mem::replace(&mut publication.current, version);
                    Published::New { publication, before: Some(before) }
                }
                None => {
                    let (id, key) = fresh;
                    transaction.execute(
                        "INSERT INTO publications (id, key, user_id, name) VALUES (?1, ?2, ?3, ?4)",
                        params![id.as_str(), key.as_str(), owner.as_str(), name],
                    )?;
                    let version = version.numbered(1);
                    add_version(&transaction, &id, &version)?;
                    let publication = PublicationRecord { id, key, owner, name, current: version };
                    Published::New { publication, before: None }
                }
            };
            transaction.commit()?;
            Ok(published)
        })
        .await
    }

    /// Publishes the files of version `number` of `owner`'s publication `id`
    /// again, as its next version, even when they are those in use: the
    /// history shows each restore. None when the owner has no such version.
    pub async fn restore_version(
        &self,
        owner: UserId,
        id: PublicationId,
        number: u32,
        published_at: Timestamp,
        conversation: Option<ConversationId>,
    ) -> Result<Option<Published>, StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            let found = transaction
                .query_row(
                    &format!("SELECT {COLUMNS} FROM {IN_USE} WHERE p.id = ?1 AND p.user_id = ?2"),
                    params![id.as_str(), owner.as_str()],
                    |row| Ok(publication_row(row)),
                )
                .optional()?
                .transpose()?;
            let old = transaction
                .query_row(
                    "SELECT number, published_at, conversation_id, restores, files FROM publication_versions
                     WHERE publication_id = ?1 AND number = ?2",
                    params![id.as_str(), number],
                    |row| Ok(version_row(row)),
                )
                .optional()?
                .transpose()?;
            let (Some(mut publication), Some(old)) = (found, old) else {
                return Ok(None);
            };
            let version = PublicationVersion {
                number: publication.current.number + 1,
                published_at,
                conversation,
                restores: Some(number),
                files: old.files,
            };
            add_version(&transaction, &id, &version)?;
            transaction.commit()?;
            let before = std::mem::replace(&mut publication.current, version);
            Ok(Some(Published::New { publication, before: Some(before) }))
        })
        .await
    }

    /// Gives `owner`'s publication `id` the new key `key`; false when the
    /// owner has no such publication. From this commit on, its old address
    /// finds nothing.
    pub async fn reset_publication_key(
        &self,
        owner: UserId,
        id: PublicationId,
        key: PublicationKey,
    ) -> Result<bool, StorageError> {
        self.call(move |connection, _| {
            let changed = connection.execute(
                "UPDATE publications SET key = ?3 WHERE id = ?1 AND user_id = ?2",
                params![id.as_str(), owner.as_str(), key.as_str()],
            )?;
            Ok(changed == 1)
        })
        .await
    }

    /// Removes `owner`'s publication `id` with its versions; false when the
    /// owner has no such publication.
    pub async fn remove_publication(&self, owner: UserId, id: PublicationId) -> Result<bool, StorageError> {
        self.call(move |connection, _| {
            let removed = connection.execute(
                "DELETE FROM publications WHERE id = ?1 AND user_id = ?2",
                params![id.as_str(), owner.as_str()],
            )?;
            Ok(removed == 1)
        })
        .await
    }

    /// Removes the versions of `owner`'s publications that another replaced
    /// before `cutoff`, and answers how many went. The version in use has
    /// none after it, and so stays however old it is.
    pub async fn remove_replaced_versions(&self, owner: UserId, cutoff: Timestamp) -> Result<usize, StorageError> {
        self.call(move |connection, _| {
            let removed = connection.execute(
                "DELETE FROM publication_versions AS old
                 WHERE publication_id IN (SELECT id FROM publications WHERE user_id = ?1)
                   AND EXISTS (SELECT 1 FROM publication_versions AS next
                     WHERE next.publication_id = old.publication_id
                       AND next.number = old.number + 1 AND next.published_at < ?2)",
                params![owner.as_str(), cutoff.as_millisecond()],
            )?;
            Ok(removed)
        })
        .await
    }
}

/// Every blob a version of `owner`'s publications names.
pub(crate) fn publication_blobs(connection: &Connection, owner: &UserId) -> Result<Vec<BlobRef>, StorageError> {
    let mut versions = connection.prepare_cached(
        "SELECT v.files FROM publication_versions v JOIN publications p ON p.id = v.publication_id
         WHERE p.user_id = ?1",
    )?;
    let mut rows = versions.query([owner.as_str()])?;
    let mut blobs = Vec::new();
    while let Some(row) = rows.next()? {
        let files: Vec<PublishedFile> =
            decode("publication_versions", "files", serde_json::from_str(&row.get::<_, String>(0)?))?;
        blobs.extend(files.into_iter().map(|file| file.blob));
    }
    Ok(blobs)
}
