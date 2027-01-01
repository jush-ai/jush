//! A connection's direct channels (`crates/runner-direct/src/lib.rs`): a page
//! reaches the runner without the backend in the middle, over WebRTC data
//! channels the backend introduces and authorizes.
//!
//! The runner carries out each channel's operation as it carries out the
//! backend's request for the same thing (`jush_runner_device`), with the same
//! functions, limits, atomic writes and file watches. It opens a `stream` as a
//! `resident_open`, with a `user` caller in the conversation the header names.
//!
//! It tells the backend each stream's opening (`direct_stream`), before the
//! stream asks the backend for its artifacts as a stream the backend opened
//! does, its closing, and whether its page watches it
//! (`direct_stream_watched`). The backend counts an open, watched stream as the
//! conversation's activity, so a live view watched only over the direct channel
//! keeps the conversation from its idle release, and one the page only keeps
//! does not.
//!
//! Every peer closes when the connection to the backend ends.

use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Instant,
};


use bytes::Bytes;
use jush_command_protocol::{CommandCaller, CommandContext, TextRefusal, text_of};
use jush_command_sdk::{InputSource, paths::resolve};
use jush_runner_direct::{
    Answer, ByteStream, DrivesListing, FileRange, FileText, GitBody, GitRead, Listing, Operations, Scope,
    PreparedControl, StreamActivity, StreamRequest, WatchStream,
};
use jush_runner_device::{
    device::PageRequests,
    files::{DirectUploads, open_read, write_file},
    fs,
    search::Search,
    subscriptions::{Report, Subscriptions},
    watches::Watches,
};
use jush_runner_jobs::commands::streams::{StreamOpener, StreamRefusal, StreamStart};
use jush_runner_protocol::{
    direct::{BlobCopy, BlobOpened, ChannelError, ChannelErrorCode, ControlReply, UploadWindow, WindowControl, WindowReceipt},
    search::SearchQuery,
    files::{
        DirectoryEntry, Effect, FileWatchMessage, FileWatchRequest, FsFailure, GitFile, GitQuery, PageSubscriptions,
        Subject, protected_path,
    },
    wire::{self, FsResult, Inbound, Outbound, ResidentErrorCode},
};
use futures_util::{StreamExt, future::BoxFuture};
use tokio::{runtime::Handle, sync::{mpsc, oneshot}};
use tokio_util::{sync::CancellationToken, task::AbortOnDropHandle};

/// What a stream's invocation may send ahead of the page taking it: its output
/// is bulk, so the invocation waits for the page rather than the runner holding
/// it without end.
const STREAM_OUTPUT: usize = 4;

/// The device operations and resident streams of one backend connection, which
/// its peers' channels carry out. `Send` and `Sync`: the peers run on a
/// thread of their own.
pub struct DeviceOperations {
    pub page_origin: Option<String>,
    pub link: crate::connection::LinkState,
    pub home: String,
    pub watches: Watches,
    pub requests: PageRequests,
    pub streams: StreamOpener,
    pub controls: Controls,
    pub uploads: DirectUploads,
    /// The connection's runtime, where a stream's invocation runs as the
    /// backend's do.
    pub control: Handle,
    /// The connection's messages to the backend, which also carry its
    /// streams' artifact requests.
    pub backend: mpsc::UnboundedSender<wire::Frame>,
    /// The connection's end, which ends every operation.
    pub closed: CancellationToken,
    /// The forwards this runner is an end of, as the backend last said.
    pub forwards: crate::forward::ForwardList,
    /// Where the pipe channels the other runners open wait for their
    /// readers.
    pub pipes: crate::pairs::InboundPipes,
}

/// A channel may be dropped while permission is still in flight. Its id
/// belongs to this connection only; a late grant has no recipient.
#[derive(Clone, Default)]
pub struct Controls(Arc<Mutex<HashMap<String, PendingControl>>>);

struct PendingControl {
    grant: Option<oneshot::Sender<Box<wire::ControlGrant>>>,
    cancel: CancellationToken,
}

impl Controls {
    pub fn admit(&self, id: &str, grant: Option<Box<wire::ControlGrant>>) {
        let mut calls = self.0.lock().expect("the control table is intact");
        if let Some(call) = calls.get_mut(id)
            && let Some(answer) = call.grant.take()
            && let Some(grant) = grant
        {
            let _ = answer.send(grant);
        }
    }

    pub fn close(&self, id: &str) -> bool {
        let calls = self.0.lock().expect("the control table is intact");
        let Some(call) = calls.get(id) else { return false; };
        call.cancel.cancel();
        true
    }
}

struct ControlChannel {
    id: String,
    calls: Controls,
    backend: mpsc::UnboundedSender<wire::Frame>,
}

impl Drop for ControlChannel {
    fn drop(&mut self) {
        let call = self.calls.0.lock().expect("the control table is intact").remove(&self.id);
        let Some(call) = call else { return; };
        call.cancel.cancel();
        send_report(Outbound::ControlClosed { stream_id: self.id.clone() }, &self.backend);
    }
}

/// An open direct stream as the backend knows it: reported open before it
/// is made, and closed as it is dropped.
struct ReportedStream {
    backend: mpsc::UnboundedSender<wire::Frame>,
    stream: String,
    name: String,
    conversation: String,
}

impl ReportedStream {
    /// Tells the backend the stream opened or closed, unless the
    /// connection ended first: the backend's end of it ended what it knew
    /// of the stream already.
    fn report(&self, open: bool) {
        send_report(
            Outbound::DirectStream {
                stream: self.stream.clone(),
                name: self.name.clone(),
                conversation: self.conversation.clone(),
                open,
            },
            &self.backend,
        );
    }

    /// What tells the backend whether the stream's page watches it, in the
    /// order the page said it.
    fn watched(&self) -> Box<dyn Fn(bool) + Send + Sync> {
        let (backend, stream) = (self.backend.clone(), self.stream.clone());
        Box::new(move |watched| {
            let report = Outbound::DirectStreamWatched { stream: stream.clone(), watched };
            send_report(report, &backend);
        })
    }
}

/// Sends `report` to the backend; a connection that ended has no backend
/// left to tell.
fn send_report(report: Outbound, backend: &mpsc::UnboundedSender<wire::Frame>) {
    match wire::encode(&report) {
        Ok(frame) => drop(backend.send(frame)),
        Err(error) => tracing::warn!(event = "reply.encode_failed", what = "direct_report", %error, "a direct stream's report was not encoded"),
    }
}

impl Drop for ReportedStream {
    fn drop(&mut self) {
        // Its opening went ahead of this, or never went, and then the
        // backend ignores a stream it does not know.
        self.report(false);
    }
}

impl DeviceOperations {
    fn folder(&self, cwd: Option<String>, request: Inbound) -> Answer<(FsResult, wire::ReadAt)> {
        let capacity = self.requests.filesystem_capacity.clone();
        let listings = self.requests.listings.clone();
        let home = self.home.clone();
        let cancel = self.closed.child_token();
        Box::pin(async move {
            let _guard = cancel.clone().drop_guard();
            let _permit = capacity.acquire_owned().await.expect("request capacity stays open");
            let read_at = jush_runner_device::numbers::read_at();
            let answer = fs::call(&request, Path::new(cwd.as_ref().unwrap_or(&home)), &cancel, &listings).await;
            answer.map_err(|error| {
                let mut error = if cwd.is_some() {
                    failed(error)
                } else {
                    let status = if error.kind() == io::ErrorKind::NotFound { 404 } else { 400 };
                    ChannelError::new(ChannelErrorCode::FsError, status, error.to_string())
                };
                error.read_at = Some(read_at.clone());
                error
            }).map(|answer| (answer, read_at))
        })
    }

}

impl Operations for DeviceOperations {
    fn page_origin(&self) -> Option<&str> {
        self.page_origin.as_deref()
    }

    fn at_place(&self, place: &str) -> Option<String> {
        crate::PLATFORM.paths().at_place(place)
    }

    fn html_hash(&self, path: String) -> Answer<wire::FileHash> {
        let cancel = self.closed.child_token();
        let guard = cancel.clone().drop_guard();
        let task = AbortOnDropHandle::new(self.control.spawn(async move {
            jush_runner_device::files::hash(
                Ok(PathBuf::from(path)), jush_command_protocol::EDIT_FILE_BYTES as u64, &cancel,
            ).await
        }));
        Box::pin(async move {
            let _guard = guard;
            task.await.map_err(|error| failed(io::Error::other(error)))?.map_err(failed)
        })
    }

    fn read(&self, scope: Scope, path: String, offset: u64, length: Option<u64>, proof: Option<jush_runner_protocol::direct::ReadProof>) -> Answer<FileRange> {
        let cancel = self.closed.child_token();
        let session = self.link.number();
        Box::pin(async move {
            let _guard = cancel.clone().drop_guard();
            let target = resolve(&scope.cwd, &path);
            // Taken before the read, as every read of what a subscription covers.
            let read_at = jush_runner_device::numbers::read_at();
            let read = open_read(target, offset, length, None, proof, session, &cancel)
                .await
                .map_err(|error| match error.kind() {
                    // A path that is not a regular file is no file to read.
                    io::ErrorKind::IsADirectory => {
                        ChannelError::new(ChannelErrorCode::FsError, 404, "Not a regular file")
                    }
                    _ => failed(error),
                })?;
            Ok(FileRange {
                size: read.opened.stat.size,
                version: read.opened.version,
                modified: read.opened.stat.mtime,
                mark: read.opened.mark,
                read_at,
                body: read.body.unwrap_or_else(|| Box::pin(futures_util::stream::empty())),
            })
        })
    }

    fn blob(&self, copy: BlobCopy) -> Answer<(BlobOpened, Bytes, bool)> {
        let cancel = self.closed.child_token();
        let guard = cancel.clone().drop_guard();
        // Keep digest checks and decoders off the thread driving the peers.
        let task = AbortOnDropHandle::new(self.control.spawn(jush_runner_device::copies::read(copy, cancel)));
        Box::pin(async move {
            let _guard = guard;
            task.await.map_err(|error| failed(io::Error::other(error)))?.map_err(failed)
        })
    }

    fn upload(&self, peer: String, ticket: String, window: UploadWindow, body: ByteStream) -> Answer<WindowReceipt> {
        let uploads = self.uploads.clone();
        Box::pin(async move {
            uploads.receive(&peer, &ticket, window, body).await.ok_or_else(|| {
                ChannelError::new(ChannelErrorCode::DeviceOperationFailed, 409, "No active upload on this peer")
            })
        })
    }

    fn write(&self, scope: Scope, path: String, replace: bool, body: ByteStream) -> Answer<()> {
        let cancel = self.closed.clone();
        Box::pin(async move {
            let target = resolve(&scope.cwd, &path).map_err(failed)?;
            let exists = if replace {
                wire::WriteExists::Replace
            } else {
                wire::WriteExists::Refuse
            };
            let written = write_file(std::future::ready(Ok(body)), &target, exists, &cancel).await;
            match written {
                Ok(_) => Ok(()),
                Err(error) => Err(ChannelError::write(fs::error_code(&error), error.to_string())),
            }
        })
    }

    fn text(&self, scope: Scope, path: String, held: Option<String>) -> Answer<FileText> {
        let cancel = self.closed.clone();
        Box::pin(async move {
            // Before anything is read (`crates/runner-device/src/subscriptions.rs`).
            let read_at = jush_runner_device::numbers::read_at();
            let target = resolve(&scope.cwd, &path);
            let read = jush_runner_device::files::open_text(target, held.as_deref(), &cancel).await.map_err(failed)?;
            let version = read.version;
            let Some(bytes) = read.bytes else {
                return Ok(FileText { version, text: None, read_at });
            };
            let text = text_of(bytes).map_err(|refusal| {
                let error = match refusal {
                    TextRefusal::TooLarge => {
                        ChannelError::new(ChannelErrorCode::FileTooLarge, 413, refusal.to_string())
                    }
                    TextRefusal::NotText => {
                        ChannelError::new(ChannelErrorCode::NotText, 415, refusal.to_string())
                    }
                };
                // Such a file is an answer like any other.
                error.of_file(version.clone(), read_at.clone())
            })?;
            Ok(FileText {
                version,
                text: Some(text),
                read_at,
            })
        })
    }

    fn git(&self, root: String, request: GitRead) -> Answer<GitBody> {
        let PageRequests { git, git_capacity, cwd, .. } = self.requests.clone();
        let cancel = self.closed.child_token();
        // Git may walk a tree and encode a large response. Never monopolize
        // the thread that also drives ICE, video, and acknowledgments.
        let task = AbortOnDropHandle::new(self.control.spawn(async move {
            let _guard = cancel.clone().drop_guard();
            let permit = git_capacity.acquire_owned().await.expect("request capacity stays open");
            let read_at = jush_runner_device::numbers::read_at();
            let history = !matches!(request, GitRead::Query(GitQuery::Changes {})
                | GitRead::File(GitFile::Contents { commit: None, .. } | GitFile::Sides { commit: None, .. }));
            let answer = match request {
                GitRead::Query(query) => git.query(&cwd, &root, &query, &cancel).await.map(|answer| {
                    match answer {
                        wire::GitResult::Changes(changes) => serde_json::to_vec(
                            &jush_runner_protocol::files::WorkingTreeChanges { root, changes },
                        ),
                        other => serde_json::to_vec(&other),
                    }.expect("Git answers serialize")
                }),
                GitRead::File(file) => match resolve(&cwd, &root) {
                    Ok(root) => git.file(&root, &file, &cancel).await,
                    Err(error) => Err(error.into()),
                },
            };
            let bytes = answer.map_err(|error| ChannelError::git(error.code(), error.message(), history, read_at.clone()))?;
            Ok(GitBody { bytes: bytes.into(), read_at, permit })
        }));
        Box::pin(async move { task.await.map_err(|error| failed(io::Error::other(error)))? })
    }

    fn list(&self, cwd: Option<String>, path: Option<String>) -> Answer<Listing> {
        let home = self.home.clone();
        let path = path.unwrap_or_else(|| cwd.as_ref().unwrap_or(&home).clone());
        let answer = self.folder(cwd, Inbound::FsReaddir { id: String::new(), path: path.clone(), cwd: None });
        Box::pin(async move {
            let (FsResult::Readdir(entries), read_at) = answer.await? else {
                unreachable!("a listing answers its entries");
            };
            Ok(Listing {
                path,
                home: Some(home),
                entries: entries.into_iter().filter_map(DirectoryEntry::from_wire).collect(),
                read_at,
            })
        })
    }

    fn drives(&self, cwd: Option<String>) -> Answer<DrivesListing> {
        let answer = self.folder(cwd, Inbound::FsDrives { id: String::new() });
        Box::pin(async move {
            let (FsResult::Drives(drives), read_at) = answer.await? else {
                unreachable!("a drives call answers its drives");
            };
            Ok(DrivesListing { drives, read_at })
        })
    }

    fn mkdir(&self, cwd: Option<String>, path: String) -> Answer<()> {
        let answer = self.folder(cwd, Inbound::FsMkdir {
            id: String::new(), path, cwd: None, recursive: Some(true),
        });
        Box::pin(async move { answer.await.map(|_| ()) })
    }

    fn delete(&self, scope: Scope, path: String) -> Answer<()> {
        let listings = self.requests.listings.clone();
        let cancel = self.closed.clone();
        let home = self.home.clone();
        Box::pin(async move {
            if protected_path(&path, [home.as_str(), scope.cwd.as_str()]) {
                return Err(ChannelError::new(
                    ChannelErrorCode::ProtectedPath,
                    409,
                    "The root, the home directory and the execution directory stay, with every directory holding them",
                ));
            }
            let request = Inbound::FsRm {
                id: String::new(),
                path,
                cwd: None,
                recursive: Some(true),
                force: Some(true),
            };
            fs::call(&request, Path::new(&scope.cwd), &cancel, &listings)
                .await
                .map_err(failed)?;
            Ok(())
        })
    }

    fn search(&self, scope: Scope, root: String, query: SearchQuery) -> Answer<ByteStream> {
        let cancel = self.closed.clone();
        Box::pin(async move {
            let root = resolve(&scope.cwd, &root).map_err(failed)?;
            let search = tokio::task::spawn_blocking(move || Search::new(&root, &query))
                .await
                .map_err(|error| failed(io::Error::other(error)))?
                .map_err(failed)?;
            let lines: ByteStream = Box::pin(search.run(cancel.child_token()));
            Ok(lines)
        })
    }

    fn watch(&self, cwd: Option<String>, outside: bool, requests: mpsc::UnboundedReceiver<FileWatchRequest>) -> WatchStream {
        let (messages, said) = mpsc::unbounded_channel();
        let watch = PageWatchTask {
            outside: outside || cwd.is_none(),
            watches: self.watches.clone(),
            cwd: PathBuf::from(cwd.as_ref().unwrap_or(&self.home)),
            cancel: self.closed.clone(),
            messages,
        };
        // The watch ends when the page's stream of it is dropped.
        let task = AbortOnDropHandle::new(tokio::spawn(watch.run(requests)));
        Box::pin(futures_util::stream::unfold(
            (said, task),
            |(mut said, task)| async move { said.recv().await.map(|message| (message, (said, task))) },
        ))
    }

    fn control(&self, peer: String, control: WindowControl) -> Answer<PreparedControl> {
        let held = ControlChannel {
            id: uuid::Uuid::new_v4().simple().to_string(),
            calls: self.controls.clone(), backend: self.backend.clone(),
        };
        let cancel = self.closed.child_token();
        let opener = self.streams.clone();
        let runtime = self.control.clone();
        Box::pin(async move {
            let (send, admission) = oneshot::channel();
            let pending = PendingControl { grant: Some(send), cancel: cancel.clone() };
            held.calls.0.lock().expect("the control table is intact").insert(held.id.clone(), pending);
            send_report(Outbound::DirectControl { peer, stream_id: held.id.clone(), control }, &held.backend);
            let refused = || ChannelError::new(ChannelErrorCode::ControlUnavailable, 409, "No direct control");
            let grant = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(refused()),
                grant = admission => grant.map_err(|_| refused())?,
            };
            let running = cancel.clone();
            Ok(PreparedControl {
                cancel,
                submit: Box::new(move |body| Box::pin(async move {
                    let result = run_control(&held, *grant, opener, runtime, body, running).await;
                    result.unwrap_or((ControlReply::Failed {}, Bytes::new()))
                })),
            })
        })
    }

    fn stream(&self, scope: Scope, request: StreamRequest) -> Answer<ByteStream> {
        let opener = self.streams.clone();
        let control = self.control.clone();
        let stream = self.closed.child_token();
        Box::pin(async move {
            // Its artifacts are asked for under the id the backend knows it by.
            let start = StreamStart {
                stream_id: request.stream,
                context: CommandContext {
                    conversation: scope.conversation,
                    caller: CommandCaller::User {},
                    locale: request.introduction.locale.clone(),
                    color_scheme: request.introduction.color_scheme,
                    // A view reads none: a device keeps what it was opened with.
                    settings: Default::default(),
                },
                package: request.binding.package,
                operation: request.binding.operation,
                args: request.args,
                json: None,
                cwd: scope.cwd,
            };
            // The channel's end, or this answer dropped before the stream
            // opened, ends the invocation.
            let ending = stream.clone().drop_guard();
            let (opened, opening) = tokio::sync::oneshot::channel();
            let (uploads, uploaded) = mpsc::channel::<io::Result<Bytes>>(STREAM_OUTPUT);
            let input = request.input;
            let running = stream.clone();
            // The invocation runs on the connection's runtime, as the
            // backend's streams do.
            control.spawn(async move {
                let invocation = match opener.open(start, &running).await {
                    Ok(invocation) => invocation,
                    Err(refusal) => {
                        // The channel that asked may have gone.
                        let _ = opened.send(Err(refusal));
                        return;
                    }
                };
                if opened.send(Ok(())).is_err() {
                    return;
                }
                let source = PageSource {
                    input,
                    pending: Bytes::new(),
                };
                invocation.run(source, uploads, &running).await;
            });
            match opening.await {
                Ok(Ok(())) => {}
                Ok(Err(StreamRefusal::Refused { code, message })) => {
                    let code = match code {
                        ResidentErrorCode::UnknownOperation => ChannelErrorCode::UnknownStream,
                        ResidentErrorCode::ResidentFailed
                        | ResidentErrorCode::Refused
                        | ResidentErrorCode::AnswerTooLarge => {
                            ChannelErrorCode::StreamFailed
                        }
                    };
                    let status = if code == ChannelErrorCode::UnknownStream { 404 } else { 502 };
                    return Err(ChannelError::new(code, status, message));
                }
                Ok(Err(StreamRefusal::Cancelled)) | Err(_) => {
                    return Err(ChannelError::new(
                        ChannelErrorCode::StreamFailed,
                        502,
                        "The stream ended before it opened",
                    ));
                }
            }
            let output = futures_util::stream::unfold(
                (uploaded, ending),
                |(mut uploaded, ending)| async move {
                    uploaded.recv().await.map(|item| (item, (uploaded, ending)))
                },
            );
            Ok(Box::pin(output) as ByteStream)
        })
    }

    fn stream_activity(&self, conversation: &str, name: &str) -> BoxFuture<'static, StreamActivity> {
        let stream = ReportedStream {
            backend: self.backend.clone(),
            stream: uuid::Uuid::new_v4().simple().to_string(),
            name: name.to_owned(),
            conversation: conversation.to_owned(),
        };
        Box::pin(async move {
            // In the backend's queue before anything the stream asks it.
            stream.report(true);
            StreamActivity {
                stream: stream.stream.clone(),
                watched: stream.watched(),
                held: Box::new(stream),
            }
        })
    }

    fn forward(&self, forward: String, from: String) -> Answer<jush_runner_direct::Forwarded> {
        let target = crate::forward::connect_target_of(&self.forwards, &forward, &from);
        Box::pin(async move {
            let (address, ended) = target.ok_or_else(|| {
                ChannelError::new(
                    ChannelErrorCode::DeviceOperationFailed,
                    404,
                    "This device connects no such forward",
                )
            })?;
            let tcp = jush_runner_direct::connect_target(&address, &ended)
                .await
                .map_err(|error| ChannelError::new(ChannelErrorCode::DeviceOperationFailed, 502, error.to_string()))?;
            Ok(jush_runner_direct::Forwarded { tcp, ended })
        })
    }

    fn pipe(&self, from: String, pipe: String, at: u64, generation: u64, channel: jush_runner_direct::PipeIn) {
        self.pipes.arrived(from, pipe, at, generation, channel, &self.control);
    }
}

/// Read through the explicit end before opening a resident. A short write,
/// even of a complete JSON object, must have no effect. The command protocol
/// already bounds its metadata; don't collect more than it can take.
async fn run_control(
    channel: &ControlChannel,
    grant: wire::ControlGrant,
    opener: StreamOpener,
    runtime: Handle,
    mut body: ByteStream,
    cancel: CancellationToken,
) -> Option<(ControlReply, Bytes)> {
    let mut bytes = Vec::new();
    while let Some(chunk) = body.next().await {
        let chunk = chunk.ok()?;
        if bytes.len() + chunk.len() > jush_command_protocol::MAX_METADATA_BYTES { return None; }
        bytes.extend_from_slice(&chunk);
    }
    let start = StreamStart {
        stream_id: channel.id.clone(), context: grant.context, cwd: grant.cwd,
        package: grant.binding.package, operation: grant.binding.operation,
        args: Some(serde_json::from_slice(&bytes).ok()?), json: Some(true),
    };
    if cancel.is_cancelled() { return None; }
    let task = AbortOnDropHandle::new(runtime.spawn(async move {
        let refusal = |reason, message| Some((ControlReply::Refused { reason, message }, Bytes::new()));
        let invocation = match opener.open(start, &cancel).await {
            Ok(invocation) => invocation,
            Err(StreamRefusal::Refused { message, .. }) => return refusal(grant.unavailable, message),
            Err(StreamRefusal::Cancelled) => return None,
        };
        let source = PageSource { input: Box::pin(futures_util::stream::empty()), pending: Bytes::new() };
        let (read, result) = invocation.call(source, &cancel).await;
        read.ok()?;
        let (done, bytes) = result.ok()?;
        if done.exit_code != 0 {
            let (code, message) = jush_shared_types::control_failure(&done.stderr)?;
            return refusal(code, message);
        }
        Some((ControlReply::Result { length: u32::try_from(bytes.len()).ok()? }, bytes))
    }));
    task.await.ok()?
}

/// The page's bytes as the invocation asks for them, each chunk within the
/// protocol's record limit.
struct PageSource {
    input: ByteStream,
    pending: Bytes,
}

impl InputSource for PageSource {
    type Error = io::Error;

    async fn next(&mut self) -> io::Result<Option<Bytes>> {
        while self.pending.is_empty() {
            match self.input.next().await {
                Some(chunk) => self.pending = chunk?,
                None => return Ok(None),
            }
        }
        let limit = self.pending.len().min(jush_command_protocol::MAX_RECORD_BYTES);
        Ok(Some(self.pending.split_to(limit)))
    }
}

/// A page's file watch on the runner: the page's subscriptions as the relay's
/// watch keeps them, held as subscriptions of the runner's own through the
/// connection's watches, which the backend's subscriptions share, with the same
/// numbers.
struct PageWatchTask {
    outside: bool,
    watches: Watches,
    cwd: PathBuf,
    cancel: CancellationToken,
    messages: mpsc::UnboundedSender<FileWatchMessage>,
}

impl PageWatchTask {
    async fn run(self, mut requests: mpsc::UnboundedReceiver<FileWatchRequest>) {
        let (subscriptions, mut reports) = Subscriptions::new(self.watches.clone(), self.cwd.clone());
        let mut page = PageSubscriptions::new((!self.outside).then(|| self.cwd.to_string_lossy().into_owned()));
        let mut held = Held::default();
        loop {
            let expiry = page.next_expiry();
            let effects = tokio::select! {
                () = self.cancel.cancelled() => return,
                request = requests.recv() => {
                    let Some(request) = request else {
                        return;
                    };
                    // On the runtime's clock, which a test may hold still.
                    let now = tokio::time::Instant::now().into_std();
                    match request {
                        FileWatchRequest::Subscribe { subscriptions } => page.subscribe(subscriptions, now),
                        FileWatchRequest::Unsubscribe { keys } => page.unsubscribe(&keys),
                        FileWatchRequest::Renew { keys } => page.renew(&keys, now),
                    }
                }
                report = reports.recv() => {
                    let Some(report) = report else {
                        return;
                    };
                    match report {
                        Report::Live { id, since } => match held.subject(&id) {
                            Some(subject) => page.live(&subject, since, jush_runner_device::numbers::epoch()),
                            None => Vec::new(),
                        },
                        Report::Failed { id, reason } => match held.forget(&id) {
                            Some(subject) => page.failed(&subject, &reason),
                            None => Vec::new(),
                        },
                        // The page's own channel bounds what it holds, so the batch is
                        // taken as it is handled.
                        Report::Changed(changes, _taken) => {
                            let changes: Vec<(Subject, u64)> = changes
                                .into_iter()
                                .filter_map(|(id, at)| held.subject(&id).map(|subject| (subject, at)))
                                .collect();
                            page.changed(&changes)
                        }
                    }
                }
                () = sleep_until(expiry), if expiry.is_some() => {
                    page.expire(tokio::time::Instant::now().into_std())
                }
            };
            for effect in effects {
                match effect {
                    Effect::Page(message) => {
                        if self.messages.send(message).is_err() {
                            return;
                        }
                    }
                    Effect::Hold(subject) => {
                        let id = held.hold(subject.clone());
                        subscriptions.subscribe(id, subject.kind, subject.path, subject.suffix);
                    }
                    Effect::Release(subject) => {
                        if let Some(id) = held.release(&subject) {
                            subscriptions.unsubscribe(id);
                        }
                    }
                    Effect::Renew(subjects) => {
                        subscriptions.renew(subjects.iter().filter_map(|subject| held.id(subject)).collect());
                    }
                }
            }
        }
    }
}

/// The runner's subscriptions a page's watch holds, by the subject each
/// is of and the id it was given.
#[derive(Default)]
struct Held {
    ids: HashMap<Subject, String>,
    subjects: HashMap<String, Subject>,
    next: u64,
}

impl Held {
    fn hold(&mut self, subject: Subject) -> String {
        self.next += 1;
        let id = self.next.to_string();
        self.ids.insert(subject.clone(), id.clone());
        self.subjects.insert(id.clone(), subject);
        id
    }

    fn release(&mut self, subject: &Subject) -> Option<String> {
        let id = self.ids.remove(subject)?;
        self.subjects.remove(&id);
        Some(id)
    }

    /// The subscription is over on the runner's side.
    fn forget(&mut self, id: &str) -> Option<Subject> {
        let subject = self.subjects.remove(id)?;
        self.ids.remove(&subject);
        Some(subject)
    }

    fn subject(&self, id: &str) -> Option<Subject> {
        self.subjects.get(id).cloned()
    }

    fn id(&self, subject: &Subject) -> Option<String> {
        self.ids.get(subject).cloned()
    }
}

/// Waits until `deadline`, or forever without one.
async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
        None => std::future::pending().await,
    }
}

/// A file operation's failure as the relay's route answers it.
fn failed(error: io::Error) -> ChannelError {
    match FsFailure::of(fs::error_code(&error)) {
        FsFailure::NotFound => ChannelError::new(ChannelErrorCode::FsError, 404, error.to_string()),
        FsFailure::Forbidden => ChannelError::new(ChannelErrorCode::FsError, 403, error.to_string()),
        FsFailure::Failed => {
            ChannelError::new(ChannelErrorCode::DeviceOperationFailed, 500, error.to_string())
        }
    }
}
