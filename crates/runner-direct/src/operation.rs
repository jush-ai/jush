//! One channel's operation (`crates/runner-protocol/src/direct.rs`): what the runner supplies to carry it out, and how a channel
//! carries its answer, its bytes and its end.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;

use bytes::Bytes;
use jush_runner_protocol::direct::{
    BlobCopy, BlobOpened, BodyOpened, ChannelError, ChannelErrorCode, ChannelHeader, ChannelRefusal, DrivesListed, Introduction,
    HtmlRead, Listed, MESSAGE_BYTES, Opened, QUEUE_BYTES, ReadMark, ReadOpened, ReadProof, ResidentBinding, StreamWatched,
    TextOpened, WATCH_HEARTBEAT, WriteEnd, WindowControl, ControlReply,
};
use jush_live_view_protocol::{FrameSplitter, VIDEO_FRAME, raw_kind};
use jush_runner_protocol::files::{AbsolutePath, DirectoryEntry, Drive, FileWatchMessage, FileWatchRequest, GitFile, GitQuery};
use jush_runner_protocol::search::SearchQuery;
use jush_runner_protocol::wire::{FileHash, ReadAt};
use futures_util::{Stream, StreamExt, future::BoxFuture};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Bytes that flow one chunk at a time, as the reader asks for them.
pub type ByteStream = Pin<Box<dyn Stream<Item = io::Result<Bytes>> + Send>>;
/// What carrying out an operation answers.
pub type Answer<T> = Pin<Box<dyn Future<Output = Result<T, ChannelError>> + Send>>;
/// What a watch says, in order.
pub type WatchStream = Pin<Box<dyn Stream<Item = FileWatchMessage> + Send>>;
/// An open `stream` channel as the backend knows it: the id the runner gave
/// the stream, which its artifact requests name, and its conversation's
/// activity, which ends when `held` is dropped and which `watched` tells the
/// backend the page's word on (`StreamWatched`).
pub struct StreamActivity {
    pub stream: String,
    pub held: Box<dyn Send>,
    pub watched: Box<dyn Fn(bool) + Send + Sync>,
}

/// A control the backend admitted. A channel can submit it only once.
/// Dropping it before the final input message discards the entire call.
pub struct PreparedControl {
    pub cancel: CancellationToken,
    pub submit: Box<dyn FnOnce(ByteStream) -> BoxFuture<'static, (ControlReply, Bytes)> + Send>,
}

/// The conversation an operation acts for, and the directory its work
/// starts in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub conversation: String,
    pub cwd: String,
}

/// A file's opened range: its size, version and modification time, with
/// the device's number before it opened; its bytes follow.
pub struct FileRange {
    pub size: u64,
    pub version: String,
    pub modified: jush_runner_protocol::wire::Timestamp,
    pub mark: Option<ReadMark>,
    pub read_at: ReadAt,
    pub body: ByteStream,
}

/// A file's text and its version, none when the file still has the version
/// the read named, with the device's number before it read.
pub struct FileText {
    pub version: String,
    pub text: Option<String>,
    pub read_at: ReadAt,
}

pub enum GitRead {
    Query(GitQuery),
    File(GitFile),
}

/// A Git response is one answer, whether sent in one message or a
/// hundred. Keep its admission until the channel takes the last piece.
pub struct GitBody {
    pub read_at: ReadAt,
    pub bytes: Bytes,
    pub permit: tokio::sync::OwnedSemaphorePermit,
}

/// A directory's listing, with the device's number before it listed.
pub struct Listing {
    pub path: String,
    pub home: Option<String>,
    pub entries: Vec<DirectoryEntry>,
    pub read_at: ReadAt,
}

/// The device's Windows logical drives, with the device's number before it listed.
pub struct DrivesListing {
    pub drives: Vec<Drive>,
    pub read_at: ReadAt,
}

/// A user stream to open: the operation its name binds, with the arguments
/// the page gave and the locale of the introducing user.
pub struct StreamRequest {
    /// The id the runner gave the stream with its activity.
    pub stream: String,
    pub binding: ResidentBinding,
    pub args: Option<serde_json::Map<String, serde_json::Value>>,
    pub introduction: Arc<Introduction>,
    /// The page's bytes, the invocation's input; they end when the channel
    /// does.
    pub input: ByteStream,
}

/// What the runner supplies to carry out each operation, the same functions
/// as its answers to the backend's requests for the same thing
/// (`crates/runner-protocol/src/direct.rs`). Each future runs on
/// the peers' thread, and ends, dropped, when its channel closes.
pub trait Operations: Send + Sync + 'static {
    /// A file's bytes from `offset`, `length` of them or to its end.
    fn read(&self, scope: Scope, path: String, offset: u64, length: Option<u64>, proof: Option<ReadProof>)
    -> Answer<FileRange>;
    /// What the HTML grant's decoded URL means on this system.
    fn at_place(&self, place: &str) -> Option<String>;
    /// A weak file version isn't sufficient to run a kept document's scripts.
    fn html_hash(&self, path: String) -> Answer<FileHash>;
    /// The configured HTTPS origin of a paired page, never a channel's claim.
    fn page_origin(&self) -> Option<&str>;
    /// A verified window or preview, and whether it's part of a large original picture.
    fn blob(&self, copy: BlobCopy) -> Answer<(BlobOpened, Bytes, bool)>;
    fn upload(
        &self, peer: String, ticket: String,
        window: jush_runner_protocol::direct::UploadWindow, body: ByteStream,
    ) -> Answer<jush_runner_protocol::direct::WindowReceipt>;
    /// Writes `body` to `path`, in place whole once `body` ends cleanly, and
    /// not at all when it fails.
    fn write(&self, scope: Scope, path: String, replace: bool, body: ByteStream) -> Answer<()>;
    /// A file's text, unless it still has version `held`; a file that is
    /// binary or too large refuses with its version and number.
    fn text(&self, scope: Scope, path: String, held: Option<String>) -> Answer<FileText>;
    fn git(&self, root: String, request: GitRead) -> Answer<GitBody>;
    /// Outside a conversation, the device picker has no working directory.
    fn list(&self, cwd: Option<String>, path: Option<String>) -> Answer<Listing>;
    /// The device's Windows logical drives; empty on Unix.
    fn drives(&self, cwd: Option<String>) -> Answer<DrivesListing>;
    fn mkdir(&self, cwd: Option<String>, path: String) -> Answer<()>;
    fn delete(&self, scope: Scope, path: String) -> Answer<()>;
    /// Searches the text of the files under `root`
    /// (`crates/runner-protocol/src/search.rs`): the search's lines, once its
    /// query is read and `root` is a directory. Dropping them stops it.
    fn search(&self, scope: Scope, root: String, query: SearchQuery) -> Answer<ByteStream>;
    /// The page's file watch: its `subscribe`, `unsubscribe` and `renew`
    /// messages come through `requests`, and the watch says what the
    /// relay's would.
    fn watch(&self, cwd: Option<String>, outside: bool, requests: mpsc::UnboundedReceiver<FileWatchRequest>) -> WatchStream;
    /// Ask the backend to admit a single call on the given peer.
    fn control(&self, peer: String, control: WindowControl) -> Answer<PreparedControl>;
    /// Opens a user stream: its output bytes, once it opened.
    fn stream(&self, scope: Scope, request: StreamRequest) -> Answer<ByteStream>;
    /// A `stream` channel of `conversation` opened the user stream `name`.
    ///
    /// The runner gives the stream an id and tells the backend, which then
    /// knows it as a stream of that name it opened, before the stream asks it
    /// for anything. The runner tells it again when the activity is dropped, as
    /// the channel's end drops it on every path: the stream's end, the page's,
    /// the peer's close and the runner's.
    fn stream_activity(&self, conversation: &str, name: &str) -> BoxFuture<'static, StreamActivity>;
    /// A connection of forward `forward` that the runner of device `from`
    /// opened over its peer (`crates/runner-direct/src/pairs.rs`): the runner's connection to the forward's address, as
    /// its Connect To; refused when this runner connects no forward of that
    /// id whose other end is `from`.
    fn forward(&self, forward: String, from: String) -> Answer<crate::Forwarded>;
    /// The channel the runner of `from` opened for pipe `pipe`, whose sink
    /// this runner is, carrying its bytes from `at` on
    /// (`crates/runner-process/src/pipes/moves.rs`). A channel no reader of
    /// the pipe takes closes.
    fn pipe(&self, from: String, pipe: String, at: u64, generation: u64, channel: crate::PipeIn);
}

/// What the other side sends on a channel after its header.
#[derive(Debug)]
pub(crate) enum Input {
    Bytes(Bytes),
    /// A `write`'s bytes are complete, or a forwarded connection's side
    /// ended.
    End,
    /// A `watch`'s message.
    Watch(FileWatchRequest),
    /// A `stream`'s word on whether anyone watches it.
    Watched(bool),
}

/// What a text message after the header means to a consumer of `kind`;
/// none for one it does not take.
pub(crate) fn text_input(kind: crate::channel::Kind, data: &[u8]) -> Option<Input> {
    use crate::channel::Kind;
    match kind {
        Kind::Write => serde_json::from_slice::<WriteEnd>(data)
            .ok()
            .filter(|end| end.end)
            .map(|_| Input::End),
        Kind::Watch => serde_json::from_slice::<FileWatchRequest>(data)
            .ok()
            .filter(|request| garde::Validate::validate(request).is_ok())
            .map(Input::Watch),
        Kind::Stream => serde_json::from_slice::<StreamWatched>(data)
            .ok()
            .map(|watched| Input::Watched(watched.watched)),
        Kind::Admitting | Kind::Control(_) | Kind::Request => None,
    }
}

/// A message for the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Output {
    Admitted(String),
    Text(String),
    Binary(Bytes),
}

impl Output {
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Text(text) | Self::Admitted(text) => text.len(),
            Self::Binary(bytes) => bytes.len(),
        }
    }
}

/// How many messages wait between an operation and its channel: the
/// channel takes one as its queue drains, so a reader paces the file.
pub(crate) const OUTPUT_MESSAGES: usize = 4;

/// The runner's refusal of an operation, as its channel's only message.
pub(crate) fn refusal(error: ChannelError) -> Output {
    let refusal = ChannelRefusal { error };
    Output::Text(serde_json::to_string(&refusal).expect("a refusal serializes"))
}

/// A live view's `video` channel as its `stream` takes it: where the pictures' chunks go, and the
/// page's acknowledgements of them.
pub(crate) struct VideoEnds {
    pub(crate) chunks: mpsc::Sender<Output>,
    pub(crate) acks: mpsc::UnboundedReceiver<Input>,
}

/// Carries out the operation `header` names, from the page's `input`, into
/// `output`, a live view's pictures into `video`; the channel closes when it
/// returns and its messages are out.
pub(crate) async fn run(
    operations: Arc<dyn Operations>,
    introduction: Arc<Introduction>,
    header: ChannelHeader,
    input: mpsc::UnboundedReceiver<Input>,
    output: mpsc::Sender<Output>,
    video: Option<VideoEnds>,
    local: Option<crate::local::Offer>,
    cancel: CancellationToken,
) {
    let out = Out(output);
    tokio::select! {
        biased;
        () = cancel.cancelled() => {}
        () = carry_out(operations, introduction, header, input, video, local, &out) => {}
    }
}

/// Where an operation's messages go; each send waits for room.
struct Out(mpsc::Sender<Output>);

impl Out {
    /// False once the channel is gone.
    async fn send(&self, message: Output) -> bool {
        self.0.send(message).await.is_ok()
    }

    /// The answer, as one text message that fits the channel's queue; an
    /// answer too large for it refuses with `too_large`, which sends the
    /// page's operation to the relay.
    async fn answer(&self, answer: &impl serde::Serialize) -> bool {
        let text = serde_json::to_string(answer).expect("an answer serializes");
        if text.len() > QUEUE_BYTES {
            let error = ChannelError::new(
                ChannelErrorCode::TooLarge,
                413,
                "The answer is too large for a direct channel",
            );
            return self.send(refusal(error)).await;
        }
        self.send(Output::Text(text)).await
    }

    async fn refuse(&self, error: ChannelError) -> bool {
        self.send(refusal(error)).await
    }

    async fn body(&self, read_at: ReadAt, bytes: Bytes, size: Option<u64>) {
        let opened = BodyOpened { ok: true, length: bytes.len() as u64, size, read_at };
        if self.answer(&opened).await {
            self.bytes(Box::pin(futures_util::stream::once(async move { Ok(bytes) }))).await;
        }
    }

    async fn git(&self, answer: Answer<GitBody>, revision: Option<(Option<String>, bool)>) {
        match answer.await {
            Ok(body) => match revision {
                Some((range, head)) => {
                    let size = body.bytes.len() as u64;
                    let part = jush_runner_protocol::files::RangeAnswer::of(range.as_deref(), size);
                    let bytes = if head { Bytes::new() } else { part.part_of(&body.bytes).unwrap_or_default() };
                    self.body(body.read_at, bytes, Some(size)).await;
                }
                None => self.body(body.read_at, body.bytes, None).await,
            },
            Err(error) => { self.refuse(error).await; }
        }
    }

    /// `body`'s bytes in messages of at most [`MESSAGE_BYTES`]. A body that
    /// fails ends the channel without its remaining bytes, so the page sees
    /// the operation cut short rather than complete.
    async fn bytes(&self, mut body: ByteStream) -> bool {
        while let Some(chunk) = body.next().await {
            let Ok(mut chunk) = chunk else {
                return false;
            };
            while !chunk.is_empty() {
                let part = chunk.split_to(chunk.len().min(MESSAGE_BYTES));
                if !self.send(Output::Binary(part)).await {
                    return false;
                }
            }
        }
        true
    }

    /// A live view's `body`, split at its frames: the pictures' chunks, each
    /// one message, go to `chunks`, everything else here as
    /// [`Out::bytes`] sends it. A body that breaks the framing ends the
    /// stream, as the page would end it.
    async fn live(&self, mut body: ByteStream, chunks: mpsc::Sender<Output>) -> bool {
        let mut frames = FrameSplitter::default();
        while let Some(next) = body.next().await {
            let Ok(next) = next else {
                return false;
            };
            frames.push(&next);
            loop {
                let mut frame = match frames.next_raw() {
                    Ok(Some(frame)) => frame,
                    Ok(None) => break,
                    Err(error) => {
                        tracing::debug!(event = "live_view_stream.framing_broke", %error, "a live view's stream broke its framing");
                        return false;
                    }
                };
                if raw_kind(&frame) == VIDEO_FRAME {
                    if chunks.send(Output::Binary(frame)).await.is_err() {
                        return false;
                    }
                    continue;
                }
                while !frame.is_empty() {
                    let part = frame.split_to(frame.len().min(MESSAGE_BYTES));
                    if !self.send(Output::Binary(part)).await {
                        return false;
                    }
                }
            }
        }
        true
    }
}

async fn carry_out(
    operations: Arc<dyn Operations>,
    introduction: Arc<Introduction>,
    header: ChannelHeader,
    input: mpsc::UnboundedReceiver<Input>,
    video: Option<VideoEnds>,
    local: Option<crate::local::Offer>,
    out: &Out,
) {
    // Only the four folder operations allow a request outside a
    // conversation. Never give a picker a page-supplied working directory.
    let folders = match &header {
        ChannelHeader::List { conversation, cwd, path, .. } => Some((conversation, cwd, path.as_ref())),
        ChannelHeader::Mkdir { conversation, cwd, path } => Some((conversation, cwd, Some(path))),
        ChannelHeader::Drives { conversation, cwd }
        | ChannelHeader::Watch { conversation, cwd, .. } => Some((conversation, cwd, None)),
        _ => None,
    };
    if let Some((conversation, cwd, path)) = folders
        && (conversation.is_some() != cwd.is_some()
            || (cwd.is_none() && path.is_some_and(|path| AbsolutePath::try_from(path.clone()).is_err())))
    {
        out.refuse(ChannelError::new(ChannelErrorCode::InvalidMessage, 400, "Invalid folder scope or path")).await;
        return;
    }
    let header = match header {
        ChannelHeader::Html { conversation, cwd, place, read } => {
            let Some(path) = operations.at_place(&place) else {
                out.refuse(ChannelError::new(ChannelErrorCode::NotFound, 404, "No such file")).await;
                return;
            };
            match read {
                HtmlRead::Document { digest } => {
                    match operations.html_hash(path).await {
                        Ok(FileHash::Hashed { sha256, .. }) if sha256 == digest => out.answer(&Opened::new()).await,
                        Ok(_) => out.refuse(ChannelError::new(
                            ChannelErrorCode::FileChanged, 412, "The document changed",
                        )).await,
                        Err(error) => out.refuse(error).await,
                    };
                    return;
                }
                HtmlRead::Image { length } => ChannelHeader::Read {
                    conversation, cwd, path, offset: None, length: Some(length),
                    version: None, credit: false, proof: None,
                },
            }
        }
        header => header,
    };
    match header {
        ChannelHeader::Html { .. } => unreachable!("resolved above"),
        ChannelHeader::Control { control } => {
            let prepared = match operations.control(introduction.peer.clone(), control).await {
                Ok(prepared) => prepared,
                Err(error) => { out.refuse(error).await; return; }
            };
            let yes = serde_json::to_string(&Opened::new()).expect("an opening serializes");
            if !out.send(Output::Admitted(yes)).await { return; }
            let (reply, bytes) = tokio::select! {
                biased;
                () = prepared.cancel.cancelled() => return,
                answer = (prepared.submit)(write_body(input)) => answer,
            };
            if out.answer(&reply).await && !bytes.is_empty() {
                out.bytes(Box::pin(futures_util::stream::once(async move { Ok(bytes) }))).await;
            }
        }
        ChannelHeader::Read {
            conversation, cwd, path,
            offset,
            length,
            version,
            proof,
            ..
        } => {
            let range = match operations.read(Scope { conversation, cwd }, path, offset.unwrap_or(0), length, proof).await {
                Ok(range) => range,
                Err(error) => {
                    out.refuse(error).await;
                    return;
                }
            };
            // The bytes of a version the page names can only be that
            // version's, never two versions spliced together.
            if version.as_ref().is_some_and(|version| *version != range.version) {
                let error = ChannelError::new(
                    ChannelErrorCode::FileChanged,
                    412,
                    "The file is no longer the version asked for",
                );
                out.refuse(error).await;
                return;
            }
            let Some(opened) = ReadOpened::new(range.size, range.version, range.modified, range.read_at, range.mark) else {
                let error = ChannelError::new(
                    ChannelErrorCode::DeviceOperationFailed,
                    500,
                    "The file's modification time is out of range",
                );
                out.refuse(error).await;
                return;
            };
            if out.answer(&opened).await {
                out.bytes(range.body).await;
            }
        }
        ChannelHeader::Blob { copy, .. } => match operations.blob(copy).await {
            Ok((mut opened, bytes, large_picture)) => {
                let sealed = matches!(local, Some(crate::local::Offer::Sealed(..)));
                let grant = if large_picture && let Some(offer) = local {
                    offer.grant(&mut opened, &bytes).await
                } else {
                    None
                };
                if sealed {
                    drop(bytes);
                    let Some(grant) = grant else {
                        out.refuse(crate::local::unavailable()).await;
                        return;
                    };
                    if out.answer(&opened).await {
                        grant.deliver().await;
                    }
                } else if out.answer(&opened).await {
                    out.bytes(Box::pin(futures_util::stream::iter([Ok(bytes)]))).await;
                }
            }
            Err(error) => { out.refuse(error).await; }
        },
        ChannelHeader::Upload { ticket, window } => {
            match operations.upload(introduction.peer.clone(), ticket, window, write_body(input)).await {
                Ok(receipt) => out.answer(&receipt).await,
                Err(error) => out.refuse(error).await,
            };
        }
        ChannelHeader::Write { conversation, cwd, path, replace } => {
            let body = write_body(input);
            match operations.write(Scope { conversation, cwd }, path, replace, body).await {
                Ok(()) => out.answer(&Opened::new()).await,
                Err(error) => out.refuse(error).await,
            };
        }
        ChannelHeader::Text { conversation, cwd, path, version } => {
            let read = match operations.text(Scope { conversation, cwd }, path, version).await {
                Ok(read) => read,
                Err(error) => {
                    out.refuse(error).await;
                    return;
                }
            };
            let opened = TextOpened {
                ok: true,
                version: read.version,
                unchanged: read.text.is_none(),
                length: read.text.as_ref().map_or(0, |text| text.len() as u64),
                read_at: read.read_at,
            };
            if out.answer(&opened).await
                && let Some(text) = read.text
            {
                let body = futures_util::stream::iter([Ok(Bytes::from(text))]);
                out.bytes(Box::pin(body)).await;
            }
        }
        ChannelHeader::Git { cwd, directory, query, .. } => {
            let root = directory.map_or(cwd, |path| path.as_str().to_owned());
            out.git(operations.git(root, GitRead::Query(query)), None).await;
        }
        ChannelHeader::GitFile { cwd, directory, file, range, head, .. } => {
            let root = directory.map_or(cwd, |path| path.as_str().to_owned());
            let revision = matches!(file, GitFile::Contents { .. }).then_some((range, head));
            out.git(operations.git(root, GitRead::File(file)), revision).await;
        }
        ChannelHeader::List { cwd, path, body, .. } => match operations.list(cwd, path).await {
            Ok(listing) if body => {
                let bytes = serde_json::to_vec(&listing.entries).expect("directory entries serialize");
                out.body(listing.read_at, bytes.into(), None).await;
            }
            Ok(listing) => {
                let listed = Listed {
                    ok: true,
                    path: listing.path,
                    home: listing.home,
                    entries: listing.entries,
                    read_at: listing.read_at,
                };
                out.answer(&listed).await;
            }
            Err(error) => {
                out.refuse(error).await;
            }
        },
        ChannelHeader::Drives { cwd, .. } => match operations.drives(cwd).await {
            Ok(listing) => {
                let listed = DrivesListed {
                    ok: true,
                    drives: listing.drives,
                    read_at: listing.read_at,
                };
                out.answer(&listed).await;
            }
            Err(error) => {
                out.refuse(error).await;
            }
        },
        ChannelHeader::Mkdir { cwd, path, .. } => {
            match operations.mkdir(cwd, path).await {
                Ok(()) => out.answer(&Opened::new()).await,
                Err(error) => out.refuse(error).await,
            };
        }
        ChannelHeader::Delete { conversation, cwd, path } => {
            match operations.delete(Scope { conversation, cwd }, path).await {
                Ok(()) => out.answer(&Opened::new()).await,
                Err(error) => out.refuse(error).await,
            };
        }
        ChannelHeader::Search { conversation, cwd, root, query } => match operations.search(Scope { conversation, cwd }, root, query).await {
            Ok(lines) => {
                if out.answer(&Opened::new()).await {
                    out.bytes(lines).await;
                }
            }
            Err(error) => {
                out.refuse(error).await;
            }
        },
        ChannelHeader::Watch { cwd, outside, .. } => {
            if !out.answer(&Opened::new()).await {
                return;
            }
            let (requests, requested) = mpsc::unbounded_channel();
            let watch = operations.watch(cwd, outside, requested);
            watch_messages(watch, input, requests, out).await;
        }
        // The peer answers it, and the stream that names it carries it.
        ChannelHeader::Video {} => {}
        ChannelHeader::Stream { conversation, cwd, stream, args, .. } => {
            let scope = Scope { conversation, cwd };
            let Some(binding) = introduction.streams.get(&stream).cloned() else {
                let error =
                    ChannelError::new(ChannelErrorCode::UnknownStream, 404, "No such stream");
                out.refuse(error).await;
                return;
            };
            // Held until the channel's operation ends, or is dropped.
            let mut activity = operations.stream_activity(&scope.conversation, &stream).await;
            let watched = std::mem::replace(&mut activity.watched, Box::new(|_| {}));
            let (chunks, input) = match video {
                Some(VideoEnds { chunks, acks }) => (Some(chunks), live_input(input, acks, watched)),
                None => (None, stream_input(input, watched)),
            };
            let request = StreamRequest {
                stream: activity.stream.clone(),
                binding,
                args,
                introduction: introduction.clone(),
                input,
            };
            match operations.stream(scope, request).await {
                Ok(output) => {
                    if out.answer(&Opened::new()).await {
                        match chunks {
                            Some(chunks) => out.live(output, chunks).await,
                            None => out.bytes(output).await,
                        };
                    }
                }
                Err(error) => {
                    out.refuse(error).await;
                }
            }
        }
    }
}

/// A `write`'s bytes, which end cleanly at `{ end: true }`; a channel that
/// closes before it fails them, so the write leaves the file as it was.
fn write_body(input: mpsc::UnboundedReceiver<Input>) -> ByteStream {
    Box::pin(futures_util::stream::unfold(Some(input), |input| async move {
        let mut input = input?;
        match input.recv().await {
            Some(Input::Bytes(bytes)) => Some((Ok(bytes), Some(input))),
            Some(Input::End) => None,
            Some(Input::Watch(_) | Input::Watched(_)) | None => {
                let cut = io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the page ended the write before its last byte",
                );
                Some((Err(cut), None))
            }
        }
    }))
}

/// A live view's input: the frames of its `stream` channel and the
/// acknowledgements of its `video` channel, each whole, so the two never
/// cut into one another's frames. It ends with the `stream` channel; one
/// that breaks the framing fails it. The page's word on whether anyone
/// watches goes to `watched`.
fn live_input(
    stream: mpsc::UnboundedReceiver<Input>,
    acks: mpsc::UnboundedReceiver<Input>,
    watched: Box<dyn Fn(bool) + Send + Sync>,
) -> ByteStream {
    struct Inputs {
        stream: Option<mpsc::UnboundedReceiver<Input>>,
        acks: Option<mpsc::UnboundedReceiver<Input>>,
        from_stream: FrameSplitter,
        from_acks: FrameSplitter,
        watched: Box<dyn Fn(bool) + Send + Sync>,
    }
    let inputs = Inputs {
        stream: Some(stream),
        acks: Some(acks),
        from_stream: FrameSplitter::default(),
        from_acks: FrameSplitter::default(),
        watched,
    };
    Box::pin(futures_util::stream::unfold(inputs, |mut inputs| async move {
        loop {
            let next = match inputs.from_stream.next_raw() {
                Ok(None) => inputs.from_acks.next_raw(),
                next => next,
            };
            match next {
                Ok(Some(frame)) => return Some((Ok(frame), inputs)),
                Ok(None) => {}
                Err(error) => {
                    // Nothing after the break is read.
                    inputs.stream = None;
                    inputs.from_stream = FrameSplitter::default();
                    inputs.from_acks = FrameSplitter::default();
                    let broken = io::Error::new(io::ErrorKind::InvalidData, error);
                    return Some((Err(broken), inputs));
                }
            }
            let stream = inputs.stream.as_mut()?;
            tokio::select! {
                message = stream.recv() => match message {
                    Some(Input::Bytes(bytes)) => inputs.from_stream.push(&bytes),
                    Some(Input::Watched(watched)) => (inputs.watched)(watched),
                    Some(Input::End | Input::Watch(_)) => {}
                    None => return None,
                },
                message = async { inputs.acks.as_mut()?.recv().await }, if inputs.acks.is_some() => match message {
                    Some(Input::Bytes(bytes)) => inputs.from_acks.push(&bytes),
                    Some(Input::End | Input::Watch(_) | Input::Watched(_)) => {}
                    // The page closed its `video` channel; the view's
                    // pictures stop, which ends it.
                    None => inputs.acks = None,
                },
            }
        }
    }))
}

/// A stream's input bytes, which end with the channel; the page's word on
/// whether anyone watches goes to `watched`.
fn stream_input(input: mpsc::UnboundedReceiver<Input>, watched: Box<dyn Fn(bool) + Send + Sync>) -> ByteStream {
    Box::pin(futures_util::stream::unfold((input, watched), |(mut input, watched)| async move {
        loop {
            match input.recv().await? {
                Input::Bytes(bytes) => return Some((Ok(bytes), (input, watched))),
                Input::Watched(now) => watched(now),
                Input::End | Input::Watch(_) => {}
            }
        }
    }))
}

/// Carries a watch's messages to the page, and the page's requests to the
/// watch; after [`WATCH_HEARTBEAT`] without another message it says
/// `heartbeat`, as the relay's watch does. A `changed` too large for one
/// message goes in as many as it takes.
async fn watch_messages(
    mut watch: WatchStream,
    mut input: mpsc::UnboundedReceiver<Input>,
    requests: mpsc::UnboundedSender<FileWatchRequest>,
    out: &Out,
) {
    let mut quiet = Box::pin(tokio::time::sleep(WATCH_HEARTBEAT));
    loop {
        let message = tokio::select! {
            message = watch.next() => match message {
                Some(message) => message,
                None => return,
            },
            requested = input.recv() => {
                match requested {
                    // The watch ends with its channel.
                    None => return,
                    Some(Input::Watch(request)) => {
                        // The watch ended first; its end follows.
                        let _ = requests.send(request);
                    }
                    Some(Input::Bytes(_) | Input::End | Input::Watched(_)) => {}
                }
                continue;
            }
            () = &mut quiet => FileWatchMessage::Heartbeat,
        };
        for text in message.into_texts(QUEUE_BYTES) {
            if !out.send(Output::Text(text)).await {
                return;
            }
        }
        quiet
            .as_mut()
            .reset(tokio::time::Instant::now() + WATCH_HEARTBEAT);
    }
}
