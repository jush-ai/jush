//! The task that owns a kept WebSocket. It answers the server's pings while no
//! request runs, which would otherwise close the socket during a long tool
//! call, and hands a request's messages to the request. Only a request in
//! flight needs to discover a connection that silently stopped working.

use std::{future::poll_fn, io, sync::Arc, task::Context, time::Duration};

use bytes::Bytes;
use futures_util::{Sink, SinkExt as _, StreamExt as _};
use tokio::{
    sync::mpsc,
    task::AbortHandle,
    time::{self, Instant},
};
use tokio_tungstenite::tungstenite::{
    self, Message, Utf8Bytes,
    protocol::{CloseFrame, frame::coding::CloseCode},
};
use tracing::Instrument as _;

use crate::Socket;

/// Check a quiet connection within a minute. Allow a second chance for a
/// delayed pong, but notice a lost connection within about two minutes.
const QUIET: Duration = Duration::from_secs(60);
const PROBE_WAIT: Duration = Duration::from_secs(30);
const PROBES: u32 = 2;

/// Distinguish our delayed pongs from a peer's unsolicited heartbeats,
/// even after the socket has gone on to another request.
const PROBE_PREFIX: &str = "jush:";

/// The most a pong or a close may take to go out, so a peer that takes
/// nothing cannot hold the task.
const CONTROL_WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// Aborts the task once every [`Handle`] is dropped, so a write that hangs
/// does not outlive its session.
struct PumpAbort(AbortHandle);

impl Drop for PumpAbort {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A live socket, held by its task.
#[derive(Clone)]
pub(super) struct Handle {
    commands: mpsc::UnboundedSender<Command>,
    abort: Arc<PumpAbort>,
}

enum Command {
    Send {
        text: Utf8Bytes,
        reply: mpsc::UnboundedSender<Event>,
        span: tracing::Span,
    },
    /// The response ended: the task goes back to answering pings.
    Release,
    Close(&'static str),
}

pub(super) enum Event {
    /// The request left whole.
    Sent,
    Text(String),
    NotText(Vec<u8>),
    /// A ping or a pong arrived while a response ran: the request's idle
    /// time starts again.
    Keepalive,
    SendFailed(tungstenite::Error),
    Failed(tungstenite::Error),
    Closed,
}

impl Handle {
    /// Starts the task that owns `socket`.
    pub(super) fn spawn(socket: Socket) -> Self {
        let (commands, received) = mpsc::unbounded_channel();
        let task = tokio::spawn(pump(socket, received));
        Self {
            commands,
            abort: Arc::new(PumpAbort(task.abort_handle())),
        }
    }

    pub(super) fn is_alive(&self) -> bool {
        !self.commands.is_closed() && !self.abort.0.is_finished()
    }

    /// Sends `text` as a request, whose messages follow; none when the task
    /// has ended.
    pub(super) fn send(&self, text: Utf8Bytes) -> Option<mpsc::UnboundedReceiver<Event>> {
        let (reply, events) = mpsc::unbounded_channel();
        self.commands.send(Command::Send { text, reply, span: tracing::Span::current() }).ok()?;
        Some(events)
    }

    // Each of these reaches a task that may have ended, which needs nothing.

    pub(super) fn release(&self) {
        let _ = self.commands.send(Command::Release);
    }

    pub(super) fn close(&self, reason: &'static str) {
        let _ = self.commands.send(Command::Close(reason));
    }

    pub(super) fn abort(&self) {
        self.abort.0.abort();
    }

    pub(super) fn is(&self, other: &Self) -> bool {
        self.commands.same_channel(&other.commands)
    }
}

async fn pump(mut socket: Socket, mut commands: mpsc::UnboundedReceiver<Command>) {
    loop {
        // Between requests.
        let (text, reply, span) = tokio::select! {
            command = commands.recv() => match command {
                Some(Command::Send { text, reply, span }) => (text, reply, span),
                Some(Command::Release) => continue,
                Some(Command::Close(reason)) => return close(&mut socket, reason).await,
                None => return close(&mut socket, "closed").await,
            },
            message = socket.stream.next() => match message {
                Some(Ok(Message::Ping(_))) => {
                    if !flush_pong(&mut socket).await {
                        return;
                    }
                    continue;
                }
                Some(Ok(Message::Pong(_) | Message::Frame(_))) => continue,
                // The server closed or failed the socket, or sent a message no
                // request asked for: the next request opens another.
                None | Some(Ok(Message::Close(_) | Message::Text(_) | Message::Binary(_)) | Err(_)) => return,
            },
        };
        if !serve(&mut socket, &mut commands, text, &reply).instrument(span).await {
            return;
        }
    }
}

/// Hands one request's messages to `reply` until the request releases the
/// socket; false once the socket is over.
async fn serve(
    socket: &mut Socket,
    commands: &mut mpsc::UnboundedReceiver<Command>,
    text: Utf8Bytes,
    reply: &mpsc::UnboundedSender<Event>,
) -> bool {
    if let Err(error) = send_request(socket, text).await {
        let _ = reply.send(Event::SendFailed(error));
        return false;
    }
    let _ = reply.send(Event::Sent);
    let mut check = Check::new();
    let mut partial = None;
    loop {
        // Bytes of an unfinished message postpone the check, but only the
        // message itself can answer it. A pong can arrive in pieces too.
        let deadline = partial.unwrap_or_else(|| check.deadline());
        socket.read.mark_unchanged();
        let message = tokio::select! {
            biased;
            command = commands.recv() => {
                let reason = match command {
                    Some(Command::Release) => return true,
                    Some(Command::Close(reason)) => reason,
                    None => "closed",
                    // A session runs one request at a time.
                    Some(Command::Send { reply, .. }) => {
                        let _ = reply.send(Event::Closed);
                        "overlap"
                    }
                };
                close(socket, reason).await;
                return false;
            }
            message = poll_fn(|cx| {
                if let Some(probe) = &mut check.pending {
                    probe.write(&mut socket.stream, cx)?;
                }
                socket.stream.poll_next_unpin(cx)
            }) => message,
            Ok(()) = socket.read.changed() => {
                partial = Some(Instant::now() + QUIET);
                continue;
            }
            () = time::sleep_until(deadline) => {
                partial = None;
                if let Err(error) = check.probe() {
                    let _ = reply.send(Event::Failed(error));
                    return false;
                }
                continue;
            }
        };
        partial = None;
        let event = match message {
            Some(Ok(Message::Pong(data))) if check.pong(&data) => continue,
            Some(Ok(Message::Ping(_))) => {
                if !flush_pong(socket).await {
                    let _ = reply.send(Event::Closed);
                    return false;
                }
                Event::Keepalive
            }
            Some(Ok(Message::Pong(_))) => Event::Keepalive,
            Some(Ok(Message::Frame(_))) => continue,
            Some(Ok(Message::Text(text))) => Event::Text(text.as_str().to_owned()),
            Some(Ok(Message::Binary(bytes))) => match String::from_utf8(bytes.to_vec()) {
                Ok(text) => Event::Text(text),
                Err(error) => Event::NotText(error.into_bytes()),
            },
            None | Some(Ok(Message::Close(_))) => {
                let _ = reply.send(Event::Closed);
                return false;
            }
            Some(Err(error)) => {
                let _ = reply.send(Event::Failed(error));
                return false;
            }
        };
        check.heard(if matches!(event, Event::Keepalive) { "keepalive" } else { "data" });
        if reply.send(event).is_err() {
            close(socket, "aborted").await;
            return false;
        }
    }
}

/// A ping cannot pass a half-written request. Bound the time without a
/// write instead, not the time to send a large request.
async fn send_request(socket: &mut Socket, text: Utf8Bytes) -> tungstenite::Result<()> {
    let stall = QUIET + PROBE_WAIT * PROBES;
    socket.written.mark_unchanged();
    let sending = socket.stream.send(Message::Text(text));
    tokio::pin!(sending);
    loop {
        tokio::select! {
            biased;
            result = &mut sending => return result,
            Ok(()) = socket.written.changed() => {}
            () = time::sleep(stall) => {
                tracing::warn!(event = "responses_socket.lost", cause = "write", stalled_ms = stall.as_millis() as u64,
                    "the model request stopped making progress on the WebSocket");
                return Err(io::Error::new(io::ErrorKind::TimedOut, "request write stalled").into());
            }
        }
    }
}

struct Check {
    since: Instant,
    pending: Option<Probe>,
}

struct Probe {
    tag: Bytes,
    attempt: u32,
    deadline: Instant,
    write: Write,
}

enum Write {
    Queued,
    Flushing,
    Sent,
}

impl Probe {
    /// Poll the ping alongside the read. A blocked write must not hide an
    /// answer that's already waiting, or escape the probe's deadline.
    fn write(
        &mut self,
        stream: &mut (impl Sink<Message, Error = tungstenite::Error> + Unpin),
        cx: &mut Context<'_>,
    ) -> tungstenite::Result<()> {
        if matches!(self.write, Write::Queued) && stream.poll_ready_unpin(cx)?.is_ready() {
            stream.start_send_unpin(Message::Ping(self.tag.clone()))?;
            self.write = Write::Flushing;
        }
        if matches!(self.write, Write::Flushing) && stream.poll_flush_unpin(cx)?.is_ready() {
            self.write = Write::Sent;
        }
        Ok(())
    }
}

impl Check {
    fn new() -> Self {
        Self { since: Instant::now(), pending: None }
    }

    fn deadline(&self) -> Instant {
        match &self.pending {
            None => self.since + QUIET,
            Some(probe) => probe.deadline,
        }
    }

    /// Consume probe replies here, not as heartbeats that extend the
    /// provider's wait for a first event.
    fn pong(&mut self, data: &Bytes) -> bool {
        let Some(probe) = &self.pending else { return data.starts_with(PROBE_PREFIX.as_bytes()) };
        if probe.tag == *data {
            self.heard("pong");
        }
        true
    }

    fn heard(&mut self, by: &'static str) {
        if let Some(probe) = self.pending.take() {
            tracing::info!(event = "responses_socket.alive", by, attempt = probe.attempt,
                quiet_ms = self.since.elapsed().as_millis() as u64, "the quiet WebSocket answered");
        }
        self.since = Instant::now();
    }

    fn probe(&mut self) -> tungstenite::Result<()> {
        let quiet_ms = self.since.elapsed().as_millis() as u64;
        let deadline = Instant::now() + PROBE_WAIT;
        let probe = match &mut self.pending {
            None => self.pending.insert(Probe {
                tag: Bytes::from(format!("{PROBE_PREFIX}{}", uuid::Uuid::new_v4())),
                attempt: 1,
                deadline,
                write: Write::Queued,
            }),
            Some(probe) if probe.attempt < PROBES => {
                // Either reply counts. If the first write is still blocked,
                // keep flushing it instead of queuing another behind it.
                if matches!(probe.write, Write::Sent) {
                    probe.write = Write::Queued;
                }
                probe.deadline = deadline;
                probe.attempt += 1;
                probe
            }
            Some(probe) => {
                let cause = if matches!(probe.write, Write::Sent) { "no_pong" } else { "ping_write" };
                tracing::warn!(event = "responses_socket.lost", cause, quiet_ms, attempts = probe.attempt,
                    "the model WebSocket did not answer its pings");
                return Err(io::Error::new(io::ErrorKind::TimedOut, "no response to WebSocket pings").into());
            }
        };
        tracing::info!(event = "responses_socket.probed", quiet_ms, attempt = probe.attempt,
            "checking a quiet model WebSocket");
        Ok(())
    }
}

/// Sends the pong tungstenite queued for a ping; false when it could not.
async fn flush_pong(socket: &mut Socket) -> bool {
    matches!(time::timeout(CONTROL_WRITE_TIMEOUT, socket.stream.flush()).await, Ok(Ok(())))
}

/// Closes the socket with `reason`, as far as the peer takes it.
async fn close(socket: &mut Socket, reason: &'static str) {
    let frame = CloseFrame {
        code: CloseCode::Normal,
        reason: reason.into(),
    };
    // A socket the vendor already closed has nothing to receive the frame.
    let _ = time::timeout(CONTROL_WRITE_TIMEOUT, socket.stream.close(Some(frame))).await;
}
