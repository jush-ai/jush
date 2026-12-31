//! The product's `jush attachment` group: `upload` and `download` move files
//! between the device and the conversation's attachments.
//!
//! `upload` copies files of the device into the conversation as attachments `a1`,
//! `a2`, …, which the agent's messages then deliver as `<attachment id="a3" />`
//! blocks.
//!
//! 1. The runner of the invocation's device, the conversation's primary device or
//!    an attached one a `jush device shell` job runs on, hashes each file beside
//!    the invocation, through the conversation's device access, streaming on the
//!    device with no file-size cap.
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
//!    invocation's device and the file's full path as that device writes it,
//!    which a card of a file that is no image or video opens in the Files
//!    window in the copy's place while the page can read it.
//!
//! The command returns no medium: the attachment is for the user.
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
//! `download` writes attachments of the conversation, the user's or the
//! agent's, into the invocation's directory. The runner downloads each from
//! this backend as every file Jush downloads, resumed after a break
//! (`crates/shared-artifacts/src/download.rs`), and takes the first free name,
//! the same bytes under the name being that file.
//!
//! An attachment is a copy of the file's bytes as they were when the command
//! ran, and nothing changes or removes it afterwards, so a message shows it
//! whatever becomes of the file, the device or the conversation. Its number and
//! its record are stored in one transaction, and a Fork's destination keeps its
//! source's attachments, since its history names them.
//!
//! A send writes nothing to a device: the model reads an image, a video, audio or a PDF
//! from the message itself, and fetches a file with `download` only for a
//! command that works on it, which never replaces a file.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use bytes::Bytes;
use futures_util::TryStreamExt as _;
use futures_util::stream::BoxStream;
use jush_agent_store::attachments::{MODEL_MEDIA_MAX_BYTES, upload_media_type};
use jush_agent_store::pixels::{has_pixel_size, pixel_size};
use jush_backend_blobs::blobs::{BlobUpload, FetchError, UserBlobs};
use jush_backend_database::conversation_attachments::{
    self, AttachmentNumber, AttachmentRow, AttachmentSource, StoredAttachment,
};
use jush_backend_database::conversations::ConversationDb;
use jush_backend_database::{StorageError, sequences};
use jush_runner_client::OfferStream;
use jush_runner_protocol::wire::{FileHash, ReadTransfer};
use jush_device_interface::{
    ByteRange, Call, GroupBuilder, Device as _, DeviceError, DeviceErrorKind, LeafBuilder, RpcError, RpcPort, TypedRpc, WhenExists, WriteOptions,
};
use jush_shared_types::{
    BlobRef, NodeId, PictureFailure, PixelSize, Sequence, preview_media_type,
    output::{Cell, Table},
};
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::{DeviceShard, root_of};
use crate::access::{ConversationDevice, DeviceAccessError, Refusal, Waits};
use crate::transfer::OpenTransfer;
use crate::device_commands::{conversation_of, verb};

const SUMMARY: &str = "Give the user files of this device as attachments of the conversation, which your messages show, and fetch the conversation's attachments as files.";

/// The group's entry in the model's capability index.
const ENTRY: &str = "Makes a device file an attachment of the conversation, or downloads one.";

const UPLOAD_SUMMARY: &str = "Copy files into the conversation as attachments a1, a2, ..., each kept as it is now, whatever later becomes of the file, and print each one's number. Deliver one in your reply as <attachment id=\"a3\" /> on a line of its own, not also a link to its path: an image shows, a video and audio play, and any other file is a card the user opens. Returns no medium; jush file view shows you a file.";

const DOWNLOAD_SUMMARY: &str = "Write attachments of the conversation, such as a file the user sent as <attachment id=\"a7\" ... />, into the current directory, or the one --dir names, under their names, and print each one's path. A file never replaces another: it takes the first free name, and the same file already there is that file.";

/// What the media type falls back to when neither the bytes nor the file's
/// name tell it.
const UNKNOWN_MEDIA_TYPE: &str = "application/octet-stream";

/// The input of `jush attachment upload`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UploadArgs {
    /// Files to upload, relative to the current directory or absolute
    #[schemars(length(min = 1))]
    path: Vec<String>,
}

/// An attachment of `jush attachment upload --json`, which lists them in
/// the order of their paths.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct UploadedAttachment {
    /// Its number, such as `a3`.
    id: String,
    /// The path as it was given.
    path: String,
    media_type: String,
    /// In bytes.
    size: u64,
}

/// The input of `jush attachment download`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DownloadArgs {
    /// Attachments to download, such as a7
    #[schemars(length(min = 1))]
    id: Vec<String>,
    /// Directory to write them into, relative to the current directory or
    /// absolute; the current directory when omitted
    dir: Option<String>,
}

/// An attachment of `jush attachment download --json`, which lists them in
/// the order of their numbers as given.
#[derive(Serialize, JsonSchema)]
struct DownloadedAttachment {
    /// Its number, such as `a7`.
    id: String,
    /// Where it was written, as the directory was given joined with its
    /// name.
    path: String,
}

/// The `attachment` group, whose handlers act in `shard`.
pub fn attachment_group(shard: Weak<dyn DeviceShard>) -> GroupBuilder {
    GroupBuilder::new("attachment", SUMMARY)
        .index_entry(ENTRY)
        .leaf(
            LeafBuilder::rpc("upload", UPLOAD_SUMMARY)
                .input::<UploadArgs>()
                .positionals(["path"])
                .json_output::<Vec<UploadedAttachment>>()
                .success_output("a table of the files uploaded: each one's attachment id, such as a3, its media type, size and path")
                .failure_output("a file that cannot be uploaded writes its path and why to stderr; the others are still uploaded, and the command exits 1")
                .bind(TypedRpc::new(verb(shard.clone(), upload))),
        )
        .leaf(
            LeafBuilder::rpc("download", DOWNLOAD_SUMMARY)
                .input::<DownloadArgs>()
                .positionals(["id"])
                .json_output::<Vec<DownloadedAttachment>>()
                .success_output("a table of the attachments written: each one's id and path")
                .failure_output("an attachment that cannot be written writes its id and why to stderr; the others are still written, and the command exits 1")
                .bind(TypedRpc::new(verb(shard, download))),
        )
}

/// The invocation holds one registration even while waiting for a blob or
/// moving between files. Each disk operation takes its own file admission.
struct Batch {
    open: OpenTransfer,
    cancel: CancellationToken,
    interrupted: Pin<Box<dyn Future<Output = ()>>>,
    stopped: Option<u8>,
}

/// Before publication, dropping the future is sufficient. From publication
/// on, tell the owner to stop and collect its answer. A database transaction
/// already submitted can finish; a pending device grant can be withdrawn.
#[derive(Default)]
struct Step {
    cancel: CancellationToken,
    committing: std::cell::Cell<bool>,
}

impl Step {
    fn commit(&self) -> &CancellationToken {
        self.committing.set(true);
        &self.cancel
    }
}

impl Batch {
    async fn open(
        shard: &dyn DeviceShard, conversation: &ConversationId, device: &DeviceId, port: &RpcPort,
    ) -> Result<Self, RpcError> {
        // Capture the session before the first await, not after a gate opens.
        let interrupted = Box::pin(shard.devices().session(device).interrupted());
        let record = shard.owned_conversation(conversation).await.map_err(|error| RpcError::Failed(error.to_string()))?;
        let open = shard.conversations().slot(&record.id).transfers.open()
            .map_err(|_| RpcError::Failed(Refusal::Busy.to_string()))?;
        open.bind(device).map_err(|_| RpcError::Failed(Refusal::Busy.to_string()))?;
        Ok(Self { open, cancel: port.cancellation(), interrupted, stopped: None })
    }

    /// Poll cancellation before the operation itself. A separate watcher
    /// could run after a grant that was already waiting to be sent.
    async fn run<T>(&mut self, operation: impl AsyncFnOnce(&Step) -> T) -> Option<T> {
        if self.stopped.is_some() { return None }
        let step = Step::default();
        let work = operation(&step);
        tokio::pin!(work);
        let status = tokio::select! {
            biased;
            () = self.cancel.cancelled() => 130,
            () = self.open.ended.cancelled() => 1,
            () = &mut self.interrupted => 1,
            result = &mut work => return Some(result),
        };
        self.stopped = Some(status);
        step.cancel.cancel();
        if step.committing.get() { Some(work.await) } else { None }
    }

    async fn report<'a>(
        self,
        port: RpcPort,
        printed: String,
        failed: bool,
        json: bool,
        completed: impl Iterator<Item = (&'a str, &'a str)>,
    ) -> Result<u8, RpcError> {
        let status = self.stopped.unwrap_or(u8::from(failed));
        // Stopping an RPC closes stdout. A failed --json command also
        // withholds its captured stdout, even if the pipe is still open.
        let diagnostics = self.cancel.is_cancelled() || (json && status != 0);
        drop(self);
        if diagnostics {
            for (id, path) in completed {
                port.stderr(format!("Completed {id}: {path}\n")).await?;
            }
        } else {
            port.stdout(printed).await?;
        }
        Ok(status)
    }
}

/// Only for an invocation already running on this device, under `Batch`.
/// A disconnect during admission can require another admission. Once the
/// operation starts, only its own original request can recover.
async fn with_invoking_device<T>(
    shard: &dyn DeviceShard,
    conversation: &ConversationId,
    device: &DeviceId,
    cancel: &CancellationToken,
    operation: impl AsyncFnOnce(&ConversationDevice) -> T,
) -> Result<T, DeviceAccessError> {
    loop {
        shard.devices().until_online(device).await;
        match shard.admit_device(conversation, Some(device), Waits::request(cancel)).await {
            Ok(admitted) if admitted.device.device.online() => return Ok(operation(&admitted.device).await),
            Ok(_) => continue,
            Err(DeviceAccessError::Device(error)) if error.kind == DeviceErrorKind::Offline
                && !shard.devices().connected(device) => continue,
            Err(error) => return Err(error),
        }
    }
}

async fn download(
    shard: Rc<dyn DeviceShard>,
    call: Call<DownloadArgs>,
    port: RpcPort,
) -> Result<u8, RpcError> {
    let Call { args, invocation } = call;
    let conversation = conversation_of(&invocation)?;
    let device = DeviceId::try_from(invocation.device.as_str())
        .map_err(|_| RpcError::Failed(format!("{}: names no device", invocation.device)))?;
    let mut batch = Batch::open(&*shard, &conversation, &device, &port).await?;
    let directory = args.dir.as_deref().unwrap_or(".");
    let mut written = Vec::new();
    let mut failed = false;
    for id in args.id {
        let Some(fetched) = batch.run(async |step| {
            fetch(&*shard, &conversation, &device, &invocation.cwd, directory, &id, step).await
        }).await else { break };
        match fetched {
            Ok(name) => written.push(DownloadedAttachment {
                path: if directory == "." { name } else { format!("{}/{name}", directory.trim_end_matches(['/', '\\'])) },
                id,
            }),
            Err(reason) => {
                failed = true;
                port.stderr(format!("{}: {id}: {reason}\n", invocation.path.join(" ")))
                    .await?;
            }
        }
    }
    let printed = if invocation.json {
        let json = serde_json::to_string(&written)
            .map_err(|error| RpcError::Failed(error.to_string()))?;
        format!("{json}\n")
    } else {
        let mut table = Table::new(["id", "path"]);
        for attachment in &written {
            table.row::<Cell>([attachment.id.as_str().into(), attachment.path.as_str().into()]);
        }
        table.render()
    };
    batch.report(port, printed, failed, invocation.json,
        written.iter().map(|item| (item.id.as_str(), item.path.as_str()))).await
}

/// Writes the conversation's attachment `id` into `directory`, beside `cwd`,
/// on the conversation's device on `device`, and answers the name it took.
/// Answers why when it cannot.
async fn fetch(
    shard: &dyn DeviceShard,
    conversation: &ConversationId,
    device: &DeviceId,
    cwd: &str,
    directory: &str,
    id: &str,
    step: &Step,
) -> Result<String, String> {
    let resolved = |outcome: &'static str| {
        tracing::info!(
            event = "attachment.resolved",
            %conversation,
            attachment = id,
            outcome,
            by = "model",
            "an attachment was looked up"
        );
    };
    let unknown = || {
        resolved("unknown");
        format!("the conversation has no attachment {id}")
    };
    let number: AttachmentNumber = id.parse().map_err(|_| unknown())?;
    let row = shard
        .conversation_db(conversation)
        .read(move |connection| conversation_attachments::read(connection, number))
        .await
        .map_err(|error| error.to_string())?
        .flatten()
        .ok_or_else(unknown)?;
    resolved("found");
    let blobs = shard.blobs();
    let size = blobs
        .head_size(&row.blob)
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("the bytes of {id} are no longer stored"))?;
    let stream = blob_offer_stream(blobs, row.blob.clone());
    let options = WriteOptions {
        exists: WhenExists::Rename,
    };
    with_invoking_device(shard, conversation, device, &step.cancel, async |admitted| {
        let paths = admitted.device.identity().paths;
        let directory = paths.resolve(cwd, directory);
        let path = paths.join(&directory, &row.name);
        let name = admitted.device
            .download_stream(&path, size, stream, row.blob.as_str().to_owned(), options, Some(step.commit()))
            .await?;
        // Keep the file admission through the write: deletion waits for
        // it before removing the database. A hint never fails a download.
        let copy = AttachmentSource { device: device.clone(), path: paths.join(&directory, &name) };
        let saved = shard.conversation_db(conversation).call(move |connection| {
            let transaction = connection.transaction()?;
            let added = row.source.as_ref() != Some(&copy)
                && conversation_attachments::remember_copy(&transaction, &row.blob, &copy)?;
            transaction.commit()?;
            Ok(added)
        }).await;
        match saved {
            Ok(true) => shard.summary_changed(conversation),
            Ok(false) => {}
            Err(error) => tracing::warn!(event = "attachment.copy_not_saved", %error, "could not record the downloaded copy"),
        }
        Ok::<_, DeviceError>(name)
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| error.message)
}

async fn upload(
    shard: Rc<dyn DeviceShard>,
    call: Call<UploadArgs>,
    port: RpcPort,
) -> Result<u8, RpcError> {
    let Call { args, invocation } = call;
    let conversation = conversation_of(&invocation)?;
    let device = DeviceId::try_from(invocation.device.as_str())
        .map_err(|_| RpcError::Failed(format!("{}: names no device", invocation.device)))?;
    // The node of the agent that runs the command, a side question's
    // included, is recorded as the files' uploader; none when the user runs it.
    let node = invocation.caller.as_ref().map(|caller| caller.node.clone());
    let mut batch = Batch::open(&*shard, &conversation, &device, &port).await?;
    let mut uploaded = Vec::new();
    let mut failed = false;
    for path in args.path {
        let Some(stored) = batch.run(async |step| {
            store(&*shard, &conversation, &device, &invocation.cwd, node.clone(), &path, Purpose::Upload, step).await
        }).await else { break };
        match stored {
            Ok(row) => uploaded.push(UploadedAttachment {
                id: row.number.to_string(),
                path,
                media_type: row.media_type,
                size: row.size,
            }),
            Err(reason) => {
                failed = true;
                port.stderr(format!("{}: {path}: {reason}\n", invocation.path.join(" ")))
                    .await?;
            }
        }
    }
    let printed = if invocation.json {
        let json = serde_json::to_string(&uploaded)
            .map_err(|error| RpcError::Failed(error.to_string()))?;
        format!("{json}\n")
    } else {
        let mut table = Table::new(["id", "media type", "size (bytes)", "path"]);
        for attachment in &uploaded {
            table.row::<Cell>([
                attachment.id.as_str().into(),
                attachment.media_type.as_str().into(),
                attachment.size.into(),
                attachment.path.as_str().into(),
            ]);
        }
        table.render()
    };
    batch.report(port, printed, failed, invocation.json,
        uploaded.iter().map(|item| (item.id.as_str(), item.path.as_str()))).await
}

/// Why a file of the device is copied into the conversation, which decides how
/// the device is reached and what the copy may be.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    /// An agent's `jush attachment upload`: the command wakes a stopped Cloud
    /// as any command does, and any file is a copy.
    Upload,
    /// A picture a reply shows: the device is looked at, never woken, and only
    /// while it is the device the agent ran on; the file must be an image.
    Picture,
}

/// Why a file of the device was not copied into the conversation. The words
/// are the upload command's; a picture of a reply keeps the cause alone
/// ([`CopyError::failure`]).
#[derive(Debug, thiserror::Error)]
pub(crate) enum CopyError {
    /// The device has no such file.
    #[error("{0}")]
    Missing(String),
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
            Self::Empty => PictureFailure::Unreadable,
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
            | DeviceAccessError::Cloud(_)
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
    shard: &dyn DeviceShard,
    conversation: &ConversationId,
    device: &DeviceId,
    purpose: Purpose,
    cancel: &CancellationToken,
    operation: impl AsyncFnOnce(&ConversationDevice) -> T,
) -> Result<T, CopyError> {
    match purpose {
        Purpose::Upload => Ok(with_invoking_device(shard, conversation, device, cancel, operation).await?),
        Purpose::Picture => shard
            .look_at_reachable_device(conversation, device, cancel, operation)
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
    shard: &dyn DeviceShard,
    conversation: &ConversationId,
    device: &DeviceId,
    cwd: &str,
    node: NodeId,
    path: &str,
) -> Result<String, PictureFailure> {
    let row = store(shard, conversation, device, cwd, Some(node), path, Purpose::Picture, &Step::default())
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
    shard: &dyn DeviceShard,
    conversation: &ConversationId,
    device: &DeviceId,
    cwd: &str,
    node: Option<NodeId>,
    path: &str,
    purpose: Purpose,
    step: &Step,
) -> Result<AttachmentRow, CopyError> {
    let cancel = &step.cancel;
    let hash = on_device(shard, conversation, device, purpose, cancel, async |admitted| {
        admitted.device
            .hash_file_in(cwd, path, u64::MAX, purpose == Purpose::Upload)
            .await
    })
    .await??;
    // The full path of the file the device read, as it writes it, which a file
    // card opens in the Files window in the copy's place.
    let (file_size, sha256, full_path) = match hash {
        FileHash::Hashed { size: 0, .. } => return Err(CopyError::Empty),
        FileHash::Hashed { size, sha256, path } => (size, sha256, path),
        FileHash::TooLarge { size } => return Err(CopyError::TooLarge { size }),
    };
    let blobs = shard.blobs();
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
                    on_device(shard, conversation, device, purpose, cancel, async |admitted| {
                        stream_pipe_into(&admitted.device, cwd, path, upload,
                            (purpose == Purpose::Upload).then_some(ReadTransfer::Attachment)).await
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
    let name = path
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(path)
        .to_owned();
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
        copies: Vec::new(),
    };
    let announce = {
        let shard = shard.this();
        let conversation = conversation.clone();
        move || shard.summary_changed(&conversation)
    };
    let node_id = attachment.node.clone();
    step.commit();
    let stored = commit(shard.tasks(), shard.conversation_db(conversation), attachment, Numbering::SameBytes, announce)
        .await
        .map_err(CopyError::Unreadable)?;
    tracing::info!(
        event = "attachment.stored",
        %conversation,
        node = node_id.as_ref().map(tracing::field::display),
        attachment = %stored.number,
        bytes = stored.size,
        deduplicated,
        by = if purpose == Purpose::Picture { "reply_picture" } else { "command" },
        "an attachment was stored"
    );
    Ok(stored)
}

/// Gives `to` the attachments of `from` that the tags in `text`, a message
/// from `from`'s agent to `to`'s, name, and answers `text` with the numbers
/// they have in `to`. A tag without a file becomes an unavailable marker.
///
/// The same bytes keep one number, so the same message carried again reads the
/// same. The bytes are not read.
pub async fn carry(
    shard: &dyn DeviceShard,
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
    let rows = shard
        .conversation_db(from)
        .read(move |connection| conversation_attachments::read_all(connection, &named))
        .await
        .map_err(|error| error.to_string())?
        .unwrap_or_default();
    // A write to a deleted conversation would create its database again.
    if rows.is_empty() || shard.control().conversation(to.clone()).await.map_err(|error| error.to_string())?.is_none() {
        return Ok(message.renumbered(&numbers));
    }
    for (row, copies) in rows {
        shard.blobs().keep(&row.blob).await;
        let attachment = Unnumbered {
            name: row.name,
            media_type: row.media_type,
            size: row.size,
            pixels: row.pixels,
            blob: row.blob,
            node: Some(root_of(from)),
            source: row.source,
            copies,
        };
        let announce = {
            let shard = shard.this();
            let to = to.clone();
            move || shard.summary_changed(&to)
        };
        let stored = commit(shard.tasks(), shard.conversation_db(to), attachment, Numbering::SameBytes, announce).await?;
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
    /// sends (`conversation_attachments::StoredAttachment`).
    pub(crate) node: Option<NodeId>,
    /// The file it is copied from; none for a file the user sends.
    pub(crate) source: Option<AttachmentSource>,
    /// A viewed file can accelerate a read but isn't a file card's action.
    pub(crate) copies: Vec<AttachmentSource>,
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
/// answered instead. Announce it again only for a new copy.
///
/// The write and the announcement run in a task of `tasks`, which the shard's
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
                    let mut copies = attachment.copies;
                    copies.extend(attachment.source);
                    let added = conversation_attachments::remember_copies(&transaction, &row, &copies)?;
                    transaction.commit()?;
                    return Ok((row, added));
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
                    copies: attachment.copies,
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
pub(crate) async fn stream_pipe_into(
    device: &jush_runner_client::RemoteDevice,
    cwd: &str,
    path: &str,
    upload: &mut BlobUpload,
    transfer: Option<ReadTransfer>,
) -> Result<(), CopyError> {
    let mut opened = device.read_pipe_in(cwd, path, ByteRange::default(), transfer).await?;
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
