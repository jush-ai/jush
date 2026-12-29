//! The task that owns a kept WebSocket. It answers the server's pings while no
//! request runs, which would otherwise close the socket during a long tool
//! call, and hands a request's messages to the request.

use std::{sync::Arc, time::Duration};

use futures_util::{SinkExt as _, StreamExt as _};
use tokio::{sync::mpsc, task::AbortHandle};
use tokio_tungstenite::tungstenite::{
    self, Message, Utf8Bytes,
    protocol::{CloseFrame, frame::coding::CloseCode},
};

use crate::Socket;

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
        self.commands.send(Command::Send { text, reply }).ok()?;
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
        let reply = tokio::select! {
            command = commands.recv() => match command {
                Some(Command::Send { text, reply }) => {
                    if let Err(error) = socket.send(Message::Text(text)).await {
                        let _ = reply.send(Event::SendFailed(error));
                        return;
                    }
                    // A request that went meanwhile releases or closes the
                    // socket, which `serve` reads.
                    let _ = reply.send(Event::Sent);
                    reply
                }
                Some(Command::Release) => continue,
                Some(Command::Close(reason)) => return close(&mut socket, reason).await,
                None => return close(&mut socket, "closed").await,
            },
            message = socket.next() => match message {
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
        if !serve(&mut socket, &mut commands, &reply).await {
            return;
        }
    }
}

/// Hands one request's messages to `reply` until the request releases the
/// socket; false once the socket is over.
async fn serve(
    socket: &mut Socket,
    commands: &mut mpsc::UnboundedReceiver<Command>,
    reply: &mpsc::UnboundedSender<Event>,
) -> bool {
    loop {
        let event = tokio::select! {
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
            message = socket.next() => match message {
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
            }
        };
        if reply.send(event).is_err() {
            close(socket, "aborted").await;
            return false;
        }
    }
}

/// Sends the pong tungstenite queued for a ping; false when it could not.
async fn flush_pong(socket: &mut Socket) -> bool {
    matches!(tokio::time::timeout(CONTROL_WRITE_TIMEOUT, socket.flush()).await, Ok(Ok(())))
}

/// Closes the socket with `reason`, as far as the peer takes it.
async fn close(socket: &mut Socket, reason: &'static str) {
    let frame = CloseFrame {
        code: CloseCode::Normal,
        reason: reason.into(),
    };
    // A socket the vendor already closed has nothing to receive the frame.
    let _ = tokio::time::timeout(CONTROL_WRITE_TIMEOUT, socket.close(Some(frame))).await;
}
