//! The runner's pipe connection. A WebSocket carries many independent
//! lanes. Ordinary stream writers end with the socket. A session end keeps
//! its handoff and window outside this module and replaces only its lane.
//! Neither a blocked consumer nor a missing acknowledgment stops the reader.

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use jush_runner_protocol::{
    values::DeviceToken,
    wire::{self, PIPE_CONNECTION_ROUTE, PIPE_LANE_CREDIT, PipeLaneRefusal, PipeLaneTarget},
};
use jush_shared_lanes::{Assembly, Frame, LANE_PIECE_BYTES, Message as LaneMessage, Schedule, pieces};
use futures_util::{SinkExt as _, StreamExt as _};
use tokio::sync::{Semaphore, mpsc, watch};
use tokio_tungstenite::tungstenite::{
    self, Message,
    client::IntoClientRequest,
    http::{HeaderValue, header::AUTHORIZATION},
    protocol::WebSocketConfig,
};
use tokio_util::sync::CancellationToken;

use super::{Attempt, reconnecting, refused, socket_error};
use crate::backend::Backend;

/// The most bytes of one frame the backend sends: a piece and its header,
/// or a close and its reason, with room to spare. Bounded because a message
/// is read whole into memory.
const MAX_FRAME_BYTES: usize = LANE_PIECE_BYTES + 1024;

/// The runner's pipe connection, opened again whenever it ended.
pub(crate) struct Lanes {
    backend: Backend,
    url: String,
    token: watch::Receiver<Option<DeviceToken>>,
    connect_timeout: Duration,
    current: tokio::sync::Mutex<Option<Arc<Connection>>>,
}

struct Connection {
    writes: mpsc::UnboundedSender<Frame>,
    lanes: Mutex<Open>,
    ended: CancellationToken,
}

#[derive(Default)]
struct Open {
    last: u32,
    lanes: HashMap<u32, LaneEnd>,
}

struct LaneEnd {
    assembly: Assembly,
    receiver: Receiver,
}

enum Receiver {
    Stream {
        heard: mpsc::UnboundedSender<io::Result<Heard>>,
        credit: Arc<Semaphore>,
    },
    Session(wire::LaneFeed),
}

impl LaneEnd {
    fn fail(self, error: io::Error) {
        match self.receiver {
            Receiver::Session(feed) => feed.fail(error),
            Receiver::Stream { heard, .. } => { let _ = heard.send(Err(error)); }
        }
    }
}

/// What a pipe hears from the backend on its lane.
pub(crate) enum Heard {
    Text(String),
    Closed { code: u16, reason: String },
}

impl Lanes {
    /// The pipe connection to `backend`, whose `origin` it is, with the
    /// device token `token` holds, each connection taking at most
    /// `connect_timeout` to open.
    pub(crate) fn new(
        backend: &Backend,
        origin: &reqwest::Url,
        token: watch::Receiver<Option<DeviceToken>>,
        connect_timeout: Duration,
    ) -> io::Result<Self> {
        let mut url = origin.join(PIPE_CONNECTION_ROUTE).map_err(io::Error::other)?;
        let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
        url.set_scheme(scheme)
            .map_err(|_| io::Error::other("invalid WebSocket scheme"))?;
        Ok(Self {
            backend: backend.clone(),
            url: url.to_string(),
            token,
            connect_timeout,
            current: tokio::sync::Mutex::new(None),
        })
    }

    /// Opens a lane that carries what `target` names: its first messages may
    /// follow at once.
    pub(crate) async fn open(&self, target: &PipeLaneTarget) -> io::Result<(LaneSender, LaneReceiver)> {
        let connection = self.connection().await?;
        let (heard, hearing) = mpsc::unbounded_channel();
        let credit = Arc::new(Semaphore::new(usize::from(PIPE_LANE_CREDIT)));
        let lane = connection.open(|_| Ok((target.clone(), Receiver::Stream { heard, credit: credit.clone() })))?;
        let sender = LaneSender {
            lane,
            connection,
            credit,
            closed: false,
        };
        Ok((sender, LaneReceiver(hearing)))
    }

    pub(super) async fn attach(
        &self,
        target: impl FnOnce(&wire::LanePort) -> io::Result<wire::Attach>,
    ) -> io::Result<(Lease, wire::LanePort)> {
        let connection = self.connection().await?;
        let mut opened = None;
        let lane = connection.open(|lane| {
            let writes = connection.writes.clone();
            let (feed, port) = wire::LanePort::pair(false, move |message| {
                pieces(lane, true, message).all(|frame| writes.send(frame).is_ok())
            });
            let attach = target(&port)?;
            opened = Some(port);
            Ok((PipeLaneTarget::Resume(attach), Receiver::Session(feed)))
        })?;
        Ok((Lease { connection, lane }, opened.expect("the lane opened")))
    }

    /// Opens the connection in the background unless it is open, so the
    /// first pipe waits for no handshake.
    pub(crate) fn warm(self: &Arc<Self>) {
        let lanes = self.clone();
        tokio::spawn(async move {
            if let Err(error) = lanes.connection().await {
                tracing::debug!(event = "pipe_connection.failed", %error, "the pipe connection did not open");
            }
        });
    }

    /// The open connection, opened now unless one is.
    async fn connection(&self) -> io::Result<Arc<Connection>> {
        let mut current = self.current.lock().await;
        if let Some(connection) = current.as_ref()
            && !connection.ended.is_cancelled()
        {
            return Ok(connection.clone());
        }
        let token = self.token.borrow().clone().ok_or_else(|| {
            io::Error::new(io::ErrorKind::PermissionDenied, "runner has no device token")
        })?;
        let mut request = self.url.as_str().into_client_request().map_err(io::Error::other)?;
        let authorization =
            HeaderValue::from_str(&format!("Bearer {}", token.expose())).map_err(io::Error::other)?;
        request.headers_mut().insert(AUTHORIZATION, authorization);
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_FRAME_BYTES))
            .max_frame_size(Some(MAX_FRAME_BYTES));
        // Out of open files, the connection waits for one (`crates/command-sdk/src/descriptors.rs`).
        let never = CancellationToken::new();
        let (socket, _) = reconnecting(|| async {
            let connecting = jush_command_sdk::descriptors::retry(&never, || async {
                self.backend
                    .websocket(request.clone(), config)
                    .await
                    .map_err(|error| match error {
                        // A refused handshake reached the backend.
                        tungstenite::Error::Http(_) => Attempt::Refused(socket_error(error)),
                        error => Attempt::Lost(socket_error(error)),
                    })
            });
            tokio::time::timeout(self.connect_timeout, connecting)
                .await
                .unwrap_or_else(|_| Err(Attempt::Lost(io::Error::new(io::ErrorKind::TimedOut, "pipe connection did not open"))))
        })
        .await?;
        let (sink, stream) = socket.split();
        let (writes, writing) = mpsc::unbounded_channel();
        let connection = Arc::new(Connection {
            writes,
            lanes: Mutex::default(),
            ended: CancellationToken::new(),
        });
        tokio::spawn(write(sink, writing, connection.ended.clone()));
        tokio::spawn(read(stream, connection.clone()));
        *current = Some(connection.clone());
        Ok(connection)
    }
}

impl Connection {
    /// Assign the number and queue its open under one lock, so concurrent
    /// callers cannot put lane 2 on the wire before lane 1.
    fn open(&self, make: impl FnOnce(u32) -> io::Result<(PipeLaneTarget, Receiver)>) -> io::Result<u32> {
        let mut open = self.lanes.lock().expect("the lanes are whole");
        if self.ended.is_cancelled() { return Err(lost()); }
        let Some(lane) = open.last.checked_add(1) else {
            self.ended.cancel();
            return Err(lost());
        };
        let (target, receiver) = make(lane)?;
        let target = Bytes::from(serde_json::to_vec(&target).expect("a lane's target serializes"));
        self.write(Frame::Open { lane, target })?;
        open.last = lane;
        open.lanes.insert(lane, LaneEnd { assembly: Assembly::default(), receiver });
        Ok(lane)
    }

    fn write(&self, frame: Frame) -> io::Result<()> {
        self.writes.send(frame).map_err(|_| lost())
    }

    fn take(&self, lane: u32) -> Option<LaneEnd> {
        self.lanes.lock().expect("the lanes are whole").lanes.remove(&lane)
    }
}

pub(super) struct Lease {
    connection: Arc<Connection>,
    lane: u32,
}

impl Drop for Lease {
    fn drop(&mut self) {
        if self.connection.take(self.lane).is_some() {
            let _ = self.connection.write(Frame::Close { lane: self.lane, code: 1000, reason: String::new() });
        }
    }
}

async fn write<S>(mut sink: S, mut writing: mpsc::UnboundedReceiver<Frame>, ended: CancellationToken)
where
    S: futures_util::Sink<Message, Error = tungstenite::Error> + Unpin,
{
    let mut schedule = Schedule::default();
    loop {
        for _ in 0..writing.len() {
            if let Ok(frame) = writing.try_recv() { schedule.push(frame); }
        }
        let message = match schedule.pop() {
            Some(frame) => Message::Binary(frame.encode()),
            None => tokio::select! {
                () = ended.cancelled() => break,
                frame = writing.recv() => match frame {
                    Some(frame) => Message::Binary(frame.encode()),
                    None => break,
                },
                () = tokio::time::sleep(wire::PIPE_IDLE) => Message::Ping(Bytes::new()),
            },
        };
        tokio::select! {
            () = ended.cancelled() => break,
            result = tokio::time::timeout(super::PING_ANSWER, sink.send(message)) => {
                if !matches!(result, Ok(Ok(()))) { break; }
            }
        }
    }
    ended.cancel();
}

async fn read<S>(mut stream: S, connection: Arc<Connection>)
where
    S: futures_util::Stream<Item = Result<Message, tungstenite::Error>> + Unpin,
{
    let mut challenge = 0u64;
    let mut waiting = None;
    let mut due = tokio::time::Instant::now() + super::PING_EVERY;
    loop {
        let message = tokio::select! {
            () = connection.ended.cancelled() => break,
            () = tokio::time::sleep_until(due) => {
                if waiting.is_some() { break; }
                if connection.lanes.lock().expect("the lanes are whole").lanes.is_empty() {
                    due = tokio::time::Instant::now() + super::PING_EVERY;
                    continue;
                }
                challenge += 1;
                let nonce = Bytes::from(challenge.to_string());
                if connection.write(Frame::Connection(nonce.clone())).is_err() { break; }
                waiting = Some(nonce);
                due = tokio::time::Instant::now() + super::PING_ANSWER;
                continue;
            }
            message = stream.next() => message,
        };
        let frame = match message {
            Some(Ok(Message::Binary(bytes))) => Frame::decode(bytes),
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            _ => break,
        };
        match frame {
            Ok(Frame::Opened { .. }) => {}
            Ok(Frame::Connection(echo)) => {
                if waiting.as_ref() == Some(&echo) {
                    waiting = None;
                    due = tokio::time::Instant::now() + super::PING_EVERY;
                }
            }
            Ok(Frame::Refused { lane, refusal }) => {
                let refusal = serde_json::from_slice::<PipeLaneRefusal>(&refusal).unwrap_or_else(|error| PipeLaneRefusal {
                    status: 502,
                    message: format!("the backend's refusal was not understood: {error}"),
                });
                if let Some(end) = connection.take(lane) {
                    let status = reqwest::StatusCode::from_u16(refusal.status).unwrap_or(reqwest::StatusCode::BAD_GATEWAY);
                    end.fail(refused(status, refusal.message.as_bytes()));
                }
            }
            Ok(Frame::Data { lane, flags, piece }) => {
                let mut lanes = connection.lanes.lock().expect("the lanes are whole");
                let Some(end) = lanes.lanes.get_mut(&lane) else { continue };
                let message = match end.receiver {
                    Receiver::Session(_) => end.assembly.take_reserved(flags, piece, wire::PIPE_SESSION_MESSAGE_BYTES),
                    Receiver::Stream { .. } => end.assembly.take(flags, piece, wire::STREAM_PIPE_MESSAGE_BYTES),
                };
                match (&end.receiver, message) {
                    (_, Ok(None)) => {}
                    (Receiver::Stream { heard, .. }, Ok(Some(LaneMessage::Text(text)))) => {
                        let _ = heard.send(Ok(Heard::Text(text)));
                    }
                    (Receiver::Session(feed), Ok(Some(LaneMessage::Binary(bytes)))) => {
                        if let Err(error) = feed.push(bytes) { feed.fail(error); }
                    }
                    _ => {
                        if let Some(end) = lanes.lanes.remove(&lane) {
                            end.fail(io::Error::new(io::ErrorKind::InvalidData, "invalid pipe lane message"));
                        }
                    }
                }
            }
            Ok(Frame::Close { lane, code, reason }) => {
                if let Some(end) = connection.take(lane) {
                    match end.receiver {
                        Receiver::Stream { heard, .. } => { let _ = heard.send(Ok(Heard::Closed { code, reason })); }
                        Receiver::Session(feed) => {
                            if code != 1000 { feed.fail(io::Error::other(reason)); }
                        }
                    }
                }
            }
            Ok(Frame::Credit { lane, messages }) => {
                let lanes = connection.lanes.lock().expect("the lanes are whole");
                if let Some(LaneEnd { receiver: Receiver::Stream { credit, .. }, .. }) = lanes.lanes.get(&lane) {
                    credit.add_permits(usize::from(messages));
                }
            }
            Ok(Frame::Open { .. }) | Err(_) => break,
        }
    }
    connection.ended.cancel();
    let lanes = std::mem::take(&mut connection.lanes.lock().expect("the lanes are whole").lanes);
    for end in lanes.into_values() { end.fail(lost()); }
}

/// What a pipe sends on its lane, as the lane's credit lets it.
pub(crate) struct LaneSender {
    lane: u32,
    connection: Arc<Connection>,
    credit: Arc<Semaphore>,
    /// Whether the pipe said its end.
    closed: bool,
}

impl LaneSender {
    pub(crate) async fn binary(&mut self, bytes: Bytes) -> io::Result<()> {
        self.message(true, bytes).await
    }

    pub(crate) async fn text(&mut self, text: String) -> io::Result<()> {
        self.message(false, Bytes::from(text)).await
    }

    /// Ends the pipe, with `code` and `reason` as a WebSocket's close frame
    /// would say it, its reason cut to the frame's room, so a close always
    /// fits a frame the backend takes.
    pub(crate) fn close(&mut self, code: u16, reason: &str) -> io::Result<()> {
        self.closed = true;
        self.connection.write(Frame::Close {
            lane: self.lane,
            code,
            reason: wire::close_reason(reason).to_owned(),
        })
    }

    async fn message(&mut self, binary: bool, bytes: Bytes) -> io::Result<()> {
        let permit = tokio::select! {
            permit = self.credit.acquire() => permit.map_err(|_| lost())?,
            () = self.connection.ended.cancelled() => return Err(lost()),
        };
        permit.forget();
        for piece in pieces(self.lane, binary, bytes) {
            self.connection.write(piece)?;
        }
        Ok(())
    }
}

impl Drop for LaneSender {
    /// A pipe that let go without its end fails, as a WebSocket dropped
    /// without a close frame fails it.
    fn drop(&mut self) {
        if !self.closed {
            let _ = self.close(u16::from(tungstenite::protocol::frame::coding::CloseCode::Error), "the pipe's source let go");
        }
    }
}

/// What a pipe hears on its lane.
pub(crate) struct LaneReceiver(mpsc::UnboundedReceiver<io::Result<Heard>>);

impl LaneReceiver {
    /// The next thing the backend says; an error once the lane was refused or
    /// its connection ended.
    pub(crate) async fn recv(&mut self) -> io::Result<Heard> {
        self.0.recv().await.unwrap_or_else(|| Err(lost()))
    }
}

fn lost() -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionAborted, "the pipe connection ended")
}
