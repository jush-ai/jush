//! A Files upload has one disk task. Only it can advance the hash, offset,
//! or attempt. A takeover interrupts a pending read, never a pending write.
//! A window keeps its last byte until a clean end: even a lost end after
//! all the bytes leaves a real suffix for the next attempt to check.

use std::sync::OnceLock;

use futures_util::stream::BoxStream;
use jush_runner_protocol::direct::{
    TRANSFER_IDLE, UPLOAD_WINDOW_BYTES, UploadWindow, WindowReceipt,
};
use jush_runner_protocol::wire::{PipeReport, SinkResult};
use jush_shared_types::BlobHasher;
use tokio::sync::oneshot;
use tokio::time::{Instant, sleep_until};

use super::*;

type Body = BoxStream<'static, io::Result<Bytes>>;

/// A connection starts its peers before hello chooses the session. An old
/// peer can never follow a replacement session to its new file table.
#[derive(Clone, Default)]
pub struct DirectUploads(Arc<OnceLock<Operations>>);

impl DirectUploads {
    pub fn bind(&self, files: &FileTransfers) {
        let _ = self.0.set(files.operations.clone());
    }

    pub async fn receive(
        &self, peer: &str, ticket: &str, window: UploadWindow, body: Body,
    ) -> Option<WindowReceipt> {
        let address = self.0.get()?.direct(peer, ticket)?;
        let (reply, result) = oneshot::channel();
        address.sender.send(Attachment {
            window: Some(window),
            input: Input::Direct(body, reply),
        }).ok()?;
        result.await.ok()
    }
}

#[derive(Clone)]
pub(super) struct Address {
    ticket: String,
    peers: Vec<String>,
    sender: mpsc::UnboundedSender<Attachment>,
}

impl Address {
    pub fn permits(&self, peer: &str, ticket: &str) -> bool {
        self.ticket == ticket && self.peers.iter().any(|accepted| accepted == peer)
    }
}

struct Attachment {
    window: Option<UploadWindow>,
    input: Input,
}

enum Input {
    Direct(Body, oneshot::Sender<WindowReceipt>),
    Relay(Lane),
}

struct Lane {
    pipes: PipeClient,
    input: PipeRef,
    cancel: CancellationToken,
    result: SinkResult,
}

impl Drop for Lane {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.pipes.report_end(&self.input, PipeReport::Sink(self.result.clone()));
    }
}

impl Input {
    fn conflict(self, offset: u64) {
        if let Self::Direct(_, reply) = self {
            let _ = reply.send(WindowReceipt { offset, conflict: true });
        }
    }

    fn open(self, bytes: u64) -> io::Result<Reading> {
        let (body, reply) = match self {
            Self::Direct(body, reply) => (body, Reply::Direct(reply)),
            Self::Relay(lane) => {
                let body = lane.pipes.receive_window(&lane.input, lane.cancel.clone(), bytes)?;
                (body, Reply::Relay(lane))
            }
        };
        Ok(Reading { body, reply, last: None })
    }
}

struct Reading {
    body: Body,
    reply: Reply,
    last: Option<u8>,
}

enum Reply {
    Direct(oneshot::Sender<WindowReceipt>),
    Relay(Lane),
}

impl Reply {
    fn finish(self, offset: u64, conflict: bool) {
        match self {
            Self::Direct(reply) => { let _ = reply.send(WindowReceipt { offset, conflict }); }
            Self::Relay(mut lane) => {
                if !conflict { lane.result = SinkResult::Delivered; }
            }
        }
    }
}

impl FileTransfers {
    pub fn window(&self, id: &str, window: Option<UploadWindow>, input: PipeRef) {
        let lane = Lane {
            pipes: self.pipes.clone(), input, cancel: self.cancel.child_token(),
            result: SinkResult::Failed("the upload window was not accepted".into()),
        };
        if lane.input.lane != self.session || lane.input.zstd_blocks { return; }
        let Some(address) = self.operations.upload(id) else { return };
        // Reserve synchronously, before the session can deliver a subsequent
        // settlement or cancellation for this very lane.
        if self.pipes.admit_pipes(None, Some(&lane.input), None).is_ok() {
            let _ = address.sender.send(Attachment { window, input: Input::Relay(lane) });
        }
    }

    pub fn upload(&self, message: Inbound) -> io::Result<()> {
        let Inbound::FsUpload { id, path, cwd, exists, size, ticket, peers } = message else {
            return Err(io::Error::other("not a Files upload"));
        };
        self.admit()?;
        let cancel = self.cancel.child_token();
        let registration = self.operations.insert(&id, cancel.clone())?;
        let (sender, mut incoming) = mpsc::unbounded_channel();
        registration.receive(Address { ticket, peers, sender });
        let read_at = crate::numbers::read_at();
        let output = self.output.clone();
        self.transfers.spawn(async move {
            let result = async {
                let target = resolve(Path::new(&cwd), &path)?;
                let file = staged_write(&target, exists, &cancel).await?;
                let stage = Stage {
                    file, size, offset: 0, attempt: 0, digest: None, hash: BlobHasher::new(),
                    id: &id, output: &output, until: Instant::now() + TRANSFER_IDLE,
                    reported: None, direct: 0,
                };
                let file = stage.fill(&mut incoming, &registration, &cancel).await?;
                // The owner granted publication. Even if the connection or
                // session now goes, finish and report the actual rename.
                publish_write(file, &target, exists).await
            }.await;
            let answer = match result {
                Ok(name) => wire::encode(&wire::Outbound::FsOk(wire::FsOk {
                    id, read_at, result: wire::FsResult::WriteFile(name),
                })),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => wire::encode(&wire::Outbound::FsError {
                    id, read_at, code: Some("cancelled".into()), message: error.to_string(),
                }),
                Err(error) => fs_error(id, read_at, &error),
            };
            send(&output, answer);
            drop(registration);
        });
        Ok(())
    }
}

struct Stage<'a> {
    file: Staged,
    size: Option<u64>,
    offset: u64,
    attempt: u64,
    digest: Option<BlobRef>,
    hash: BlobHasher,
    id: &'a str,
    output: &'a Replies,
    until: Instant,
    reported: Option<(u64, Instant)>,
    direct: u64,
}

impl Stage<'_> {
    async fn fill(
        mut self, incoming: &mut mpsc::UnboundedReceiver<Attachment>,
        registration: &Registration, cancel: &CancellationToken,
    ) -> io::Result<Staged> {
        let start = Instant::now();
        let mut reading: Option<Reading> = None;
        if self.size != Some(0) { self.report(true)?; }
        while self.size != Some(self.offset) {
            let next = async {
                match &mut reading {
                    Some(read) => read.body.next().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(cancelled()),
                () = sleep_until(self.until) => return Err(idle()),
                Some(Attachment { window, input }) = incoming.recv() => {
                    let attempt = window.as_ref().map_or(1, |w| w.attempt);
                    if attempt <= self.attempt || attempt > jush_shared_types::MAX_SAFE_INTEGER || self.size.is_some() != window.is_some() {
                        self.report(true)?;
                        input.conflict(self.offset);
                        continue;
                    }
                    self.attempt = attempt;
                    self.report(true)?;
                    if let Some(old) = reading.take() { old.reply.finish(self.offset, true); }
                    if let Some(window) = window {
                        if window.offset != self.offset {
                            input.conflict(self.offset);
                            continue;
                        }
                        if self.digest.as_ref().is_some_and(|digest| *digest != window.digest) {
                            return Err(invalid("the upload window changed"));
                        }
                        self.digest = Some(window.digest);
                    }
                    reading = Some(input.open(self.remaining().unwrap_or(UPLOAD_WINDOW_BYTES))?);
                }
                chunk = next => {
                    let read = reading.as_mut().expect("only an attached reader supplied bytes");
                    let direct = matches!(read.reply, Reply::Direct(_));
                    match chunk {
                        Some(Ok(bytes)) => self.accept(read, &bytes, direct).await?,
                        end => {
                            let read = reading.take().expect("the attached reader");
                            let whole = end.is_none() && (self.size.is_none() || read.last.is_some());
                            if !whole {
                                self.report(true)?;
                                read.reply.finish(self.offset, true);
                                if self.size.is_none() { return Err(invalid("the upload ended early")); }
                                continue;
                            }
                            if let Some(last) = read.last {
                                self.hash.update(&[last]);
                                if Some(std::mem::take(&mut self.hash).finish()) != self.digest.take() {
                                    return Err(invalid("the upload window did not match its SHA-256"));
                                }
                                self.write(&[last], direct).await?;
                            }
                            if self.size.is_none_or(|total| self.offset == total) {
                                reading = Some(read);
                                break;
                            }
                            self.report(true)?;
                            read.reply.finish(self.offset, false);
                        }
                    }
                }
            }
        }
        let granted = registration.prepare(self.output, Some(self.until))?;
        if let Some(read) = reading { read.reply.finish(self.offset, false); }
        tokio::pin!(granted);
        loop {
            tokio::select! {
                biased;
                result = &mut granted => {
                    result.map_err(io::Error::other)?;
                    tracing::info!(event = "upload.verified", unique_bytes = self.offset,
                        direct_bytes = self.direct, relay_bytes = self.offset - self.direct,
                        ms = start.elapsed().as_millis() as u64, "verified a Files upload");
                    return Ok(self.file);
                }
                () = cancel.cancelled() => return Err(cancelled()),
                () = sleep_until(self.until) => return Err(idle()),
                Some(late) = incoming.recv() => late.input.conflict(self.offset),
            }
        }
    }

    fn remaining(&self) -> Option<u64> {
        self.size.map(|total| (total - self.offset).min(UPLOAD_WINDOW_BYTES - self.offset % UPLOAD_WINDOW_BYTES))
    }

    async fn accept(&mut self, read: &mut Reading, bytes: &[u8], direct: bool) -> io::Result<()> {
        if bytes.is_empty() { return Ok(()); }
        let mut data = bytes;
        if let Some(remaining) = self.remaining() {
            if read.last.is_some() || bytes.len() as u64 > remaining {
                return Err(invalid("too many bytes in the upload window"));
            }
            if bytes.len() as u64 == remaining {
                read.last = bytes.last().copied();
                data = &bytes[..bytes.len() - 1];
            }
            self.hash.update(data);
        }
        if !data.is_empty() {
            self.write(data, direct).await?;
            self.report(false)?;
        }
        Ok(())
    }

    async fn write(&mut self, bytes: &[u8], direct: bool) -> io::Result<()> {
        self.file.file().write_all(bytes).await?;
        // Tokio's last write can still be running on the blocking pool.
        self.file.file().flush().await?;
        self.offset += bytes.len() as u64;
        if direct { self.direct += bytes.len() as u64; }
        self.until = Instant::now() + TRANSFER_IDLE;
        Ok(())
    }

    fn report(&mut self, force: bool) -> io::Result<()> {
        // Checkpoints, not per-packet control traffic. A slow direct write
        // also shows progress while still inside the first block.
        if let Some((at, when)) = self.reported
            && (self.offset == at || (!force && self.offset - at < jush_runner_protocol::direct::READ_BLOCK_BYTES
                && when.elapsed() < wire::RECONNECT_PAUSE))
        { return Ok(()); }
        self.reported = Some((self.offset, Instant::now()));
        let message = wire::Outbound::UploadPosition { id: self.id.into(), offset: self.offset };
        if !send(self.output, wire::encode(&message)) { return Err(cancelled()); }
        Ok(())
    }
}

fn invalid(reason: &'static str) -> io::Error { io::Error::new(io::ErrorKind::InvalidData, reason) }
fn idle() -> io::Error { io::Error::new(io::ErrorKind::TimedOut, "the upload stalled") }
fn cancelled() -> io::Error { io::Error::new(io::ErrorKind::Interrupted, "the upload was cancelled") }
