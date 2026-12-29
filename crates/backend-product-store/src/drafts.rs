//! Conversation drafts: each conversation's draft with its revision, which
//! every save raises.
//!
//! Every change reads the row and writes it in one transaction, so two saves
//! never build on the same revision.

use jush_shared_types::{BlobRef, Comment, CommentStage, MediaSource};
use jush_web_api_protocol::drafts::{
    ConversationDraft, Draft, DraftComment, DraftFile, DraftMessage, DraftWritten, Revisions,
};
use jush_web_api_protocol::ids::{AttachmentId, ConversationId};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use jush_core_store::StorageError;
use crate::conversations::archived;
use jush_core_store::columns::{decode, json, to_json};
use crate::store::ProductStore;

const TABLE: &str = "conversation_drafts";

/// A file a save names, as the page names it: an upload of the caller's, or
/// a file on a paired device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StagedFile {
    Upload { id: AttachmentId, file_name: String },
    Remote { device_id: String, path: String },
}

/// The stage of a message a save names, its files as the page names them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Staged;

impl CommentStage for Staged {
    type Content = DraftMessage<StagedFile>;
}

/// Why a draft was left as it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DraftRefusal {
    /// The list has no such conversation.
    NotFound,
    /// The conversation is archived.
    Archived,
    /// The caller has no upload of this id.
    UploadNotFound(AttachmentId),
}

/// A draft's text, files and waiting comments, as its row stores the draft,
/// and as a message saved for later stores its text and files: a saved
/// message holds no comments, which stay waiting in the draft, so its stored
/// version omits them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Version {
    #[garde(skip)]
    pub(crate) text: String,
    #[garde(skip)]
    pub(crate) files: Vec<DraftFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[garde(skip)]
    pub(crate) comments: Vec<DraftComment>,
}

impl Version {
    pub(crate) fn empty() -> Self {
        Self {
            text: String::new(),
            files: Vec::new(),
            comments: Vec::new(),
        }
    }
}

/// A draft's row.
pub(crate) struct Stored {
    pub(crate) revision: u64,
    pub(crate) version: Version,
    /// The revision of the conversation's messages saved for later, which
    /// the row keeps beside the draft's.
    pub(crate) saved_revision: u64,
}

impl Stored {
    /// The row with `version` as the draft, written now, and the list's
    /// revision as it was: the next revision of `current`, or the first.
    pub(crate) fn written(current: Option<Self>, version: Version) -> Self {
        match current {
            None => Self {
                revision: 1,
                version,
                saved_revision: 0,
            },
            Some(current) => Self {
                revision: current.revision + 1,
                saved_revision: current.saved_revision,
                version,
            },
        }
    }

    /// The draft's revision and the list's, as a write's answer names them.
    pub(crate) fn revisions(&self) -> Revisions {
        Revisions {
            draft: self.revision,
            saved: self.saved_revision,
        }
    }

    /// The draft as a write's answer carries it, with the revisions.
    pub(crate) fn written_answer(self) -> DraftWritten {
        DraftWritten {
            revisions: self.revisions(),
            draft: self.present(),
        }
    }

    pub(crate) fn present(self) -> ConversationDraft {
        ConversationDraft {
            revision: self.revision,
            text: self.version.text,
            files: self.version.files,
            comments: self.version.comments,
        }
    }
}

impl ProductStore {
    /// The conversation's draft: the empty one at revision 0 before its first
    /// save.
    pub async fn draft(
        &self,
        conversation: ConversationId,
    ) -> Result<ConversationDraft, StorageError> {
        self.call(move |connection, _| {
            Ok(stored(connection, &conversation)?
                .map_or_else(ConversationDraft::empty, Stored::present))
        })
        .await
    }

    /// Saves `text`, `files` and `comments` as the conversation's draft.
    ///
    /// The save always takes effect, whichever page saved the draft before.
    /// Each upload is presented with what its record holds.
    pub async fn save_draft(
        &self,
        conversation: ConversationId,
        text: String,
        files: Vec<StagedFile>,
        comments: Vec<Comment<Staged>>,
    ) -> Result<Result<DraftWritten, DraftRefusal>, StorageError> {
        let version = match self.staged_version(text, files).await? {
            Ok(version) => version,
            Err(missing) => return Ok(Err(DraftRefusal::UploadNotFound(missing))),
        };
        let mut presented = Vec::with_capacity(comments.len());
        for comment in comments {
            let DraftMessage { text, files } = comment.content.clone();
            let files = match self.present(files).await? {
                Ok(files) => files,
                Err(missing) => return Ok(Err(DraftRefusal::UploadNotFound(missing))),
            };
            presented.push(comment.with_content::<Draft>(DraftMessage { text, files }));
        }
        let version = Version { comments: presented, ..version };
        self.placed(Some(&conversation.clone()), move |connection, now| {
            let transaction = connection.transaction()?;
            match archived(&transaction, &conversation)? {
                None => return Ok(Err(DraftRefusal::NotFound)),
                Some(true) => return Ok(Err(DraftRefusal::Archived)),
                Some(false) => {}
            }
            let next = Stored::written(stored(&transaction, &conversation)?, version);
            write(&transaction, &conversation, &next, now.as_millisecond())?;
            transaction.commit()?;
            Ok(Ok(next.written_answer()))
        })
        .await
    }

    /// The text and the files a save names, each upload presented with what
    /// its record holds; the id of an upload there is none of.
    pub(crate) async fn staged_version(
        &self,
        text: String,
        files: Vec<StagedFile>,
    ) -> Result<Result<Version, AttachmentId>, StorageError> {
        Ok(self.present(files).await?.map(|files| Version { text, files, comments: Vec::new() }))
    }

    /// The files a save names as a draft shows them, the composer's or a
    /// waiting comment's, each upload with what the core's record of it
    /// holds; the id of an upload there is none of.
    async fn present(&self, files: Vec<StagedFile>) -> Result<Result<Vec<DraftFile>, AttachmentId>, StorageError> {
        let mut presented = Vec::with_capacity(files.len());
        for file in files {
            presented.push(match file {
                StagedFile::Upload { id, file_name } => {
                    let Some(upload) = self.core().attachment(id.clone()).await? else {
                        return Ok(Err(id));
                    };
                    DraftFile::Upload {
                        r#ref: id,
                        file_name,
                        media_type: upload.media_type,
                        sha256: upload.sha256,
                        snippet: upload.snippet,
                    }
                }
                StagedFile::Remote { device_id, path } => DraftFile::RemoteFile { device_id, path },
            });
        }
        Ok(Ok(presented))
    }

    /// The blobs the drafts and the messages saved for later name, those of
    /// deleted projects' lists included: each upload's bytes.
    pub async fn named_blobs(&self) -> Result<Vec<BlobRef>, StorageError> {
        self.call(|connection, _| {
            let mut statement =
                connection.prepare("SELECT document FROM conversation_drafts UNION ALL SELECT document FROM saved_messages")?;
            let mut rows = statement.query([])?;
            let mut blobs = Vec::new();
            while let Some(row) = rows.next()? {
                blobs.extend(version_blobs(&json::<Version>(TABLE, "document", &row.get::<_, String>(0)?)?));
            }
            Ok(blobs)
        })
        .await
    }
}

/// The bytes `version` names: each file's it holds, or one of its waiting
/// comments', and each picture one of them quotes.
fn version_blobs(version: &Version) -> Vec<BlobRef> {
    let upload = |file: &DraftFile| match file {
        DraftFile::Upload { sha256, .. } => Some(sha256.clone()),
        DraftFile::RemoteFile { .. } => None,
    };
    let comments = version.comments.iter().flat_map(|comment| {
        let picture = match &comment.picture {
            Some(MediaSource::Ref { r#ref, .. }) => Some(r#ref.clone()),
            _ => None,
        };
        picture.into_iter().chain(comment.content.files.iter().filter_map(upload))
    });
    version.files.iter().filter_map(upload).chain(comments).collect()
}

/// The conversation's draft row, when it has one.
pub(crate) fn stored(
    connection: &Connection,
    conversation: &ConversationId,
) -> Result<Option<Stored>, StorageError> {
    connection
        .query_row(
            "SELECT revision, document, saved_revision
             FROM conversation_drafts WHERE conversation_id = ?1",
            [conversation.as_str()],
            |row| Ok(stored_row(row)),
        )
        .optional()?
        .transpose()
}

fn stored_row(row: &Row<'_>) -> Result<Stored, StorageError> {
    let revision = decode(
        TABLE,
        "revision",
        u64::try_from(row.get::<_, i64>("revision")?),
    )?;
    let version = json(TABLE, "document", &row.get::<_, String>("document")?)?;
    let saved_revision = decode(
        TABLE,
        "saved_revision",
        u64::try_from(row.get::<_, i64>("saved_revision")?),
    )?;
    Ok(Stored {
        revision,
        version,
        saved_revision,
    })
}

pub(crate) fn write(
    connection: &Connection,
    conversation: &ConversationId,
    draft: &Stored,
    now: i64,
) -> Result<(), StorageError> {
    // A revision grows by one with each change, so it stays far below the
    // column's range.
    let column =
        |revision: u64| i64::try_from(revision).expect("a draft's revision fits its column");
    connection.execute(
        "INSERT INTO conversation_drafts (conversation_id, revision, document, saved_revision, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (conversation_id) DO UPDATE SET revision = excluded.revision, document = excluded.document,
           saved_revision = excluded.saved_revision, updated_at = excluded.updated_at",
        params![
            conversation.as_str(),
            column(draft.revision),
            to_json(&draft.version),
            column(draft.saved_revision),
            now
        ],
    )?;
    Ok(())
}
