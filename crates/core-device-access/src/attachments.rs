//! The conversation's attachments and its devices: a file of a device copied
//! into the conversation, and an attachment written on a device. A plugin asks
//! for both through its port (`crates/plugin-interface/src/port.rs`), as `jush
//! attachment` does.
//!
//! A file is copied ([`attach_file`]) as an attachment `a1`, `a2`, …:
//!
//! 1. The runner of the device hashes the file, through the conversation's
//!    device access, streaming on the device with no file-size cap.
//! 2. A blob the conversation owner's namespace holds already is not read
//!    again from the device. Its first 64 KiB come from the object store, for
//!    its media type, and the whole of an image or a video, for its size.
//! 3. Otherwise the runner streams the file's bytes to the backend through a
//!    pipe (`crates/runner-device/src/files.rs`), and the backend stores the blob
//!    in that namespace.
//! 4. The backend reads the media type from the bytes as it does for the user's
//!    uploads. An attachment of the conversation with the same bytes answers
//!    with its number, as a medium a tool showed does, so one file is one
//!    attachment. Otherwise it stores the record under the next number of the
//!    conversation's `attachment` sequence, with the file it came from: the
//!    device and the file's full path as that device writes it, which a card of
//!    a file that is no image or video opens in the Files window in the copy's
//!    place while the page can read it.
//!
//! The same copy is made for a picture of the device that a reply shows, when
//! the reply ends ([`copy_picture`]): the device is
//! then looked at, never woken, only while it is the device the agent ran on,
//! and the file must be an image.
//!
//! A message from one agent to another takes the attachments its tags name
//! along ([`carry`]): the recipient's conversation gets a record of the same
//! blob under a number of its own, which the message then names.
//!
//! An attachment, the user's or an agent's, is written into a directory of a
//! device ([`save_attachment`]). The runner downloads it from this backend as
//! every file Jush downloads, resumed after a break
//! (`crates/shared-artifacts/src/download.rs`), and takes the first free name,
//! the same bytes under the name being that file.
//!
//! An attachment is a copy of the file's bytes as they were when it was made,
//! and nothing changes or removes it afterwards, so a message shows it
//! whatever becomes of the file, the device or the conversation. Its number and
//! its record are stored in one transaction, and a Fork's destination keeps its
//! source's attachments, since its history names them.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use bytes::Bytes;
use futures_util::TryStreamExt as _;
use futures_util::stream::BoxStream;
use jush_agent_store::attachments::{MODEL_MEDIA_MAX_BYTES, upload_media_type};
use jush_agent_store::pixels::{has_pixel_size, pixel_size};
use jush_core_blobs::blobs::{BlobUpload, FetchError, UserBlobs};
use jush_core_store::conversation_attachments::{
    self, AttachmentNumber, AttachmentRow, AttachmentSource, StoredAttachment,
};
use jush_core_store::conversations::ConversationDb;
use jush_core_store::{StorageError, sequences};
use jush_runner_client::OfferStream;
use jush_runner_protocol::wire::FileHash;
use jush_shared_gates::Purpose as GatePurpose;
use jush_device_interface::{
    ByteRange, Device as _, DeviceError, DeviceErrorKind, WhenExists, WriteOptions,
};
use jush_shared_types::{
    BlobRef, NodeId, PictureFailure, PixelSize, Sequence, preview_media_type,
};
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::{DeviceCore, root_of};
use crate::access::{ConversationDevice, DeviceAccessError};

/// What the media type falls back to when neither the bytes nor the file's
/// name tell it.
const UNKNOWN_MEDIA_TYPE: &str = "application/octet-stream";

/// Writes the conversation's attachment `id` into `directory` on `device`, one
/// the conversation reaches, and answers its path: `directory` as it was given,
/// joined with the name it took. A relative `directory` is read against `cwd`;
/// without one, it must be absolute. Answers why when it cannot.
pub async fn save_attachment(
    core: &dyn DeviceCore,
    conversation: &ConversationId,
    device: &DeviceId,
    cwd: Option<&str>,
    directory: &str,
    id: &str,
) -> Result<String, String> {
    let resolved = |outcome: &'static str| {
        tracing::info!(
            event = "attachment.resolved",
            %conversation,
            attachment = id,
            outcome,
            by = "plugin",
            "an attachment was looked up"
        );
    };
    let unknown = || {
        resolved("unknown");
        format!("the conversation has no attachment {id}")
    };
    let number: AttachmentNumber = id.parse().map_err(|_| unknown())?;
    let row = core
        .conversation_db(conversation)
        .read(move |connection| conversation_attachments::read(connection, number))
        .await
        .map_err(|error| error.to_string())?
        .flatten()
        .ok_or_else(unknown)?;
    resolved("found");
    let blobs = core.blobs();
    let size = blobs
        .head_size(&row.blob)
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("the bytes of {id} are no longer stored"))?;
    let stream = blob_offer_stream(blobs, row.blob.clone());
    let options = WriteOptions {
        exists: WhenExists::Rename,
    };
    // The admission waits only as long as the call: a stopped call drops it.
    core
        .with_device(conversation, Some(device), &CancellationToken::new(), async |admitted| {
            let paths = admitted.device.identity().paths;
            let base = cwd
                .or_else(|| paths.is_absolute(directory).then_some(directory))
                .ok_or_else(|| not_absolute(directory))?;
            let path = paths.join(&paths.resolve(base, directory), &row.name);
            let name = admitted.device
                .download_stream(&path, size, stream, row.blob.as_str().to_owned(), options)
                .await
                .map_err(|error| error.message)?;
            // Joined with `/`, which every shell of a device reads, whatever
            // separator its system writes.
            Ok(match directory {
                "." => name,
                _ => format!("{}/{name}", directory.trim_end_matches(|c| paths.separates(c))),
            })
        })
        .await
        .map_err(|error| error.to_string())?
}

/// Why a path of a request that has no directory is refused.
fn not_absolute(path: &str) -> String {
    format!("{path} is not an absolute path")
}

/// Copies the file at `path` on `device`, one the conversation reaches, into
/// the conversation, as the upload of the agent of `node`, a side question's
/// included; none when no agent asked. A relative `path` is read against
/// `cwd`; without one, it must be absolute. Answers why when it cannot.
pub async fn attach_file(
    core: &dyn DeviceCore,
    conversation: &ConversationId,
    device: &DeviceId,
    cwd: Option<&str>,
    node: Option<NodeId>,
    path: &str,
) -> Result<AttachmentRow, String> {
    store(core, conversation, device, cwd, node, path, Purpose::Attach)
        .await
        .map_err(|error| error.to_string())
}

/// Why a file of the device is copied into the conversation, which decides how
/// the device is reached and what the copy may be.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    /// A plugin asks for it, as `jush attachment upload` does: a stopped Cloud
    /// is woken, as by any command, and any file is a copy.
    Attach,
    /// A picture a reply shows: the device is looked at, never woken, and only
    /// while it is the device the agent ran on; the file must be an image.
    Picture,
}

/// Why a file of the device was not copied into the conversation. The words
/// are what [`attach_file`] answers; a picture of a reply keeps the cause alone
/// ([`CopyError::failure`]).
#[derive(Debug, thiserror::Error)]
enum CopyError {
    /// The device has no such file.
    #[error("{0}")]
    Missing(String),
    /// The path is relative, and the request has no directory it starts in.
    #[error("{}", not_absolute(.0))]
    NotAbsolute(String),
    /// The file holds zero bytes.
    #[error("the file is empty")]
    Empty,
    /// The file is over the limit reported by the device.
    #[error("the file is {size} bytes; too large to copy")]
    TooLarge { size: u64 },
    /// The file is no image, and a picture must be.
    #[error("the file is not an image ({0})")]
    NotAnImage(String),
    /// The device could not be reached for the copy.
    #[error("{0}")]
    DeviceUnavailable(String),
    /// The device could not read the file, or the copy could not be kept.
    #[error("{0}")]
    Unreadable(String),
}

impl CopyError {
    /// The cause a reply keeps with the picture.
    fn failure(&self) -> PictureFailure {
        match self {
            Self::Missing(_) => PictureFailure::Missing,
            Self::NotAbsolute(_) | Self::Empty => PictureFailure::Unreadable,
            Self::TooLarge { size } => PictureFailure::TooLarge { size: *size },
            Self::NotAnImage(media_type) => PictureFailure::NotAnImage {
                media_type: media_type.clone(),
            },
            Self::DeviceUnavailable(_) => PictureFailure::DeviceUnavailable,
            Self::Unreadable(_) => PictureFailure::Unreadable,
        }
    }
}

/// A failure the device answered: no such file, or no way to reach it, or
/// neither.
impl From<DeviceError> for CopyError {
    fn from(error: DeviceError) -> Self {
        match &error.kind {
            DeviceErrorKind::Failed { code } if matches!(code.as_deref(), Some("ENOENT" | "ENOTDIR")) => {
                Self::Missing(error.message)
            }
            DeviceErrorKind::Offline | DeviceErrorKind::Unavailable | DeviceErrorKind::Interrupted => {
                Self::DeviceUnavailable(error.message)
            }
            DeviceErrorKind::Failed { .. } | DeviceErrorKind::TooLarge | DeviceErrorKind::Protocol => {
                Self::Unreadable(error.message)
            }
        }
    }
}

/// Why the conversation admitted no operation on its device.
impl From<DeviceAccessError> for CopyError {
    fn from(error: DeviceAccessError) -> Self {
        match error {
            DeviceAccessError::Device(error) => error.into(),
            DeviceAccessError::Refused(_)
            | DeviceAccessError::Start(_)
            | DeviceAccessError::Cancelled
            | DeviceAccessError::Missing => Self::DeviceUnavailable(error.to_string()),
            DeviceAccessError::Storage(_) | DeviceAccessError::Objects(_) | DeviceAccessError::Store(_) => {
                Self::Unreadable(error.to_string())
            }
        }
    }
}

/// Runs `operation` on the conversation's device `device` as `purpose` reaches
/// it, or answers why it cannot. Each admission waits only as long as the
/// call: a stopped call drops it.
async fn on_device<T>(
    core: &dyn DeviceCore,
    conversation: &ConversationId,
    device: &DeviceId,
    purpose: Purpose,
    operation: impl AsyncFnOnce(&ConversationDevice) -> T,
) -> Result<T, CopyError> {
    let cancel = CancellationToken::new();
    match purpose {
        Purpose::Attach => Ok(core.with_device(conversation, Some(device), &cancel, operation).await?),
        Purpose::Picture => core
            .look_at_reachable_device(conversation, device, &cancel, operation)
            .await?
            .ok_or_else(|| {
                CopyError::DeviceUnavailable("the conversation no longer works on the device the reply was written on".to_owned())
            }),
    }
}

/// Copies the picture at `path`, beside `cwd`, from the conversation's device
/// on `device` into its attachments, as the reply of the agent of `node`
/// shows it, and answers its number. The device is looked at, never woken, and only while
/// it is `device`; a file that is no image, or is over the limit of an
/// attachment, is refused. Answers why when it cannot.
pub async fn copy_picture(
    core: &dyn DeviceCore,
    conversation: &ConversationId,
    device: &DeviceId,
    cwd: &str,
    node: NodeId,
    path: &str,
) -> Result<String, PictureFailure> {
    let row = store(core, conversation, device, Some(cwd), Some(node), path, Purpose::Picture)
        .await
        .map_err(|error| {
            tracing::warn!(event = "reply_picture.copy_failed", %conversation, %path, %error, "a picture of a reply was not copied");
            error.failure()
        })?;
    Ok(row.number.to_string())
}

/// Copies the file at `path`, beside `cwd`, from the conversation's device on
/// `device`, and stores it as the upload of the agent of `node`: its blob
/// first, then its record, unless an attachment of the conversation has its
/// bytes, which it answers then.
///
/// The device hashes the file first, and sends its bytes only when the namespace
/// does not hold them already. Answers why when it cannot.
async fn store(
    core: &dyn DeviceCore,
    conversation: &ConversationId,
    device: &DeviceId,
    cwd: Option<&str>,
    node: Option<NodeId>,
    path: &str,
    purpose: Purpose,
) -> Result<AttachmentRow, CopyError> {
    let (hash, name) = on_device(core, conversation, device, purpose, async |admitted| {
        let paths = admitted.device.identity().paths;
        if cwd.is_none() && !paths.is_absolute(path) {
            return Err(CopyError::NotAbsolute(path.to_owned()));
        }
        // The device reads an absolute path as it is, beside any directory.
        let hash = admitted.device.hash_file_in(cwd.unwrap_or(path), path, u64::MAX).await?;
        Ok((hash, paths.file_name(path).to_owned()))
    })
    .await??;
    // The full path of the file the device read, as it writes it, which a file
    // card opens in the Files window in the copy's place.
    let (file_size, sha256, full_path) = match hash {
        FileHash::Hashed { size: 0, .. } => return Err(CopyError::Empty),
        FileHash::Hashed { size, sha256, path } => (size, sha256, path),
        FileHash::TooLarge { size } => return Err(CopyError::TooLarge { size }),
    };
    let blobs = core.blobs();
    let held = blobs
        .claim_opening(&sha256)
        .await
        .map_err(|error| CopyError::Unreadable(error.to_string()))?;
    let deduplicated = held.is_some();
    // Stream the file directly from the runner pipe into the object store so
    // memory stays bounded regardless of file size; media-type sniffing reads
    // only the opening, and pixel dimensions are read only for media within
    // `MODEL_MEDIA_MAX_BYTES`.
    let (blob, opening, size) = match held {
        Some(opening) => (sha256, opening.bytes, opening.size),
        None => {
            // A copy of the same bytes under way is waited for, not made twice.
            let fetched = blobs
                .fetch_once_stream(&sha256, Some(file_size), async |upload| {
                    on_device(core, conversation, device, purpose, async |admitted| {
                        stream_pipe_into(&admitted.device, cwd.unwrap_or(path), path, upload).await
                    })
                    .await?
                })
                .await
                .map_err(|error| match error {
                    FetchError::Read(error) => error,
                    error => CopyError::Unreadable(error.to_string()),
                })?;
            (sha256, fetched.bytes, fetched.size)
        }
    };
    let sent = preview_media_type(path).unwrap_or(UNKNOWN_MEDIA_TYPE);
    let media_type = upload_media_type(sent, &opening);
    if purpose == Purpose::Picture && !media_type.starts_with("image/") {
        return Err(CopyError::NotAnImage(media_type));
    }
    let pixels = if has_pixel_size(&media_type) && size <= MODEL_MEDIA_MAX_BYTES {
        blobs
            .get(&blob)
            .await
            .map_err(|error| CopyError::Unreadable(error.to_string()))?
            .and_then(|bytes| pixel_size(bytes, &media_type))
    } else {
        None
    };
    let attachment = Unnumbered {
        name,
        media_type,
        size,
        pixels,
        blob,
        node,
        source: Some(AttachmentSource {
            device: device.clone(),
            path: full_path,
        }),
    };
    let node_id = attachment.node.clone();
    let stored = keep_record(core, conversation, attachment).await?;
    tracing::info!(
        event = "attachment.stored",
        %conversation,
        node = node_id.as_ref().map(tracing::field::display),
        attachment = %stored.number,
        bytes = stored.size,
        deduplicated,
        by = if purpose == Purpose::Picture { "reply_picture" } else { "plugin" },
        "an attachment was stored"
    );
    Ok(stored)
}

async fn keep_record(
    core: &dyn DeviceCore,
    conversation: &ConversationId,
    attachment: Unnumbered,
) -> Result<AttachmentRow, CopyError> {
    // A deletion reserves the file gate and then removes the conversation's
    // database, which a record written later would make again. So the record is
    // written under a lease of the gate, once the conversation is known to be
    // there, and the write holds the lease until it ends, whoever waits for it.
    let files = core.conversations().slot(conversation).file_gate().enter(GatePurpose::Demand).await;
    core.owned_conversation(conversation).await?;
    let announce = {
        let core = core.this();
        let conversation = conversation.clone();
        move || {
            core.summary_changed(&conversation);
            drop(files);
        }
    };
    commit(core.tasks(), core.conversation_db(conversation), attachment, Numbering::SameBytes, announce)
        .await
        .map_err(CopyError::Unreadable)
}

/// Gives `to` the attachments of `from` that the tags in `text`, a message
/// from `from`'s agent to `to`'s, name, and answers `text` with the numbers
/// they have in `to`. A tag without a file becomes an unavailable marker.
///
/// The same bytes keep one number, so the same message carried again reads the
/// same. The bytes are not read.
pub async fn carry(
    core: &dyn DeviceCore,
    from: &ConversationId,
    to: &ConversationId,
    text: &str,
) -> Result<String, String> {
    let message = conversation_attachments::tagged(text);
    let named = message.numbers();
    let mut numbers = BTreeMap::new();
    if named.is_empty() {
        return Ok(message.renumbered(&numbers));
    }
    let rows = core
        .conversation_db(from)
        .read(move |connection| conversation_attachments::read_all(connection, &named))
        .await
        .map_err(|error| error.to_string())?
        .unwrap_or_default();
    for row in rows {
        core.blobs().keep(&row.blob).await;
        let attachment = Unnumbered {
            name: row.name,
            media_type: row.media_type,
            size: row.size,
            pixels: row.pixels,
            blob: row.blob,
            node: Some(root_of(from)),
            source: row.source,
        };
        let stored = keep_record(core, to, attachment).await.map_err(|error| error.to_string())?;
        tracing::info!(
            event = "attachment.carried",
            conversation = %from,
            attachment = %row.number,
            to_conversation = %to,
            to_attachment = %stored.number,
            "a message took an attachment along"
        );
        numbers.insert(row.number, stored.number);
    }
    Ok(message.renumbered(&numbers))
}

/// An attachment's record before the conversation gives it its number.
pub(crate) struct Unnumbered {
    pub(crate) name: String,
    pub(crate) media_type: String,
    pub(crate) size: u64,
    pub(crate) pixels: Option<PixelSize>,
    pub(crate) blob: BlobRef,
    /// The node of the agent that uploads it; none for a file the user
    /// sends, and for one no agent asked for
    /// (`conversation_attachments::StoredAttachment`).
    pub(crate) node: Option<NodeId>,
    /// The file it is copied from; none for a file the user sends.
    pub(crate) source: Option<AttachmentSource>,
}

/// How [`commit`] numbers an attachment.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Numbering {
    /// The conversation's next number, as a file the user sends takes.
    Next,
    /// The number of the attachment that has its blob already, or the next
    /// one when none has: the agent's file keeps one number however often
    /// a tool shows it, the agent uploads it or a message brings it.
    SameBytes,
}

/// Stores `attachment` as the conversation's next one in `db`, its number and
/// its record in one transaction, so a summary that names the number names a
/// record the page can read (`conversation_attachments::last`). Then calls
/// `announce`, which sends the summary to the user's pages. With
/// [`Numbering::SameBytes`] an attachment that has its blob already is
/// answered instead, and nothing is written or announced.
///
/// The write and the announcement run in a task of `tasks`, which the core's
/// close waits for. A call stopped once the write is on its way, whose future
/// is dropped, cuts neither, since the database's thread commits a write it was
/// handed whoever still waits for it. So a stored attachment is always
/// announced.
pub(crate) fn commit(
    tasks: &TaskTracker,
    db: ConversationDb,
    attachment: Unnumbered,
    numbering: Numbering,
    announce: impl FnOnce() + 'static,
) -> impl Future<Output = Result<AttachmentRow, String>> {
    let committed = tasks.spawn_local(async move {
        let (row, written) = db
            .call(move |connection| {
                let transaction = connection.transaction()?;
                if numbering == Numbering::SameBytes
                    && let Some(row) = conversation_attachments::with_blob(&transaction, &attachment.blob)?
                {
                    return Ok((row, false));
                }
                let row = AttachmentRow {
                    number: AttachmentNumber(sequences::next(&transaction, Sequence::Attachment)?),
                    name: attachment.name,
                    media_type: attachment.media_type,
                    size: attachment.size,
                    pixels: attachment.pixels,
                    blob: attachment.blob,
                    source: attachment.source,
                };
                let stored = StoredAttachment {
                    row,
                    node: attachment.node,
                };
                conversation_attachments::insert(&transaction, std::slice::from_ref(&stored))?;
                transaction.commit()?;
                Ok((stored.row, true))
            })
            .await?;
        if written {
            announce();
        }
        Ok::<_, StorageError>(row)
    });
    async move {
        committed
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())
    }
}

/// Streams `path` beside `cwd` from `device`'s pipe directly into `upload`
/// without buffering the file in memory.
async fn stream_pipe_into(
    device: &jush_runner_client::RemoteDevice,
    cwd: &str,
    path: &str,
    upload: &mut BlobUpload,
) -> Result<(), CopyError> {
    let mut opened = device.read_pipe_in(cwd, path, ByteRange::default()).await?;
    while let Some(chunk) = opened.body.next().await {
        let bytes = chunk.map_err(|failure| DeviceError::interrupted(failure.to_string()))?;
        upload
            .write(bytes)
            .await
            .map_err(|error| CopyError::Unreadable(error.to_string()))?;
    }
    Ok(())
}

/// Creates an [`OfferStream`] that serves `blob` from `blobs` from any byte
/// offset without buffering the file in memory.
pub fn blob_offer_stream(blobs: UserBlobs, blob: BlobRef) -> Arc<dyn OfferStream> {
    Arc::new(BlobOfferStream { blobs, blob })
}

/// Streams a stored blob to a runner's `GET /api/offers/{id}` from any byte
/// offset so attachment downloads never buffer the file in memory.
struct BlobOfferStream {
    blobs: UserBlobs,
    blob: BlobRef,
}

impl OfferStream for BlobOfferStream {
    fn open(
        &self,
        from: u64,
    ) -> Pin<Box<dyn Future<Output = Result<Option<BoxStream<'static, Result<Bytes, String>>>, String>> + Send>>
    {
        let blobs = self.blobs.clone();
        let blob = self.blob.clone();
        Box::pin(async move {
            let opened = blobs
                .open_from(&blob, from)
                .await
                .map_err(|error| error.to_string())?;
            Ok(opened.map(|stream| {
                Box::pin(stream.stream.map_err(|error| error.to_string()))
                    as BoxStream<'static, Result<Bytes, String>>
            }))
        })
    }
}
