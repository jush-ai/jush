//! An ACP client's connection (<https://agentclientprotocol.com>) in the
//! user's shard. An ACP session is a conversation, and its id is the
//! conversation's.
//!
//! The edge serves the WebSocket and the transport's rules
//! (`crates/backend-http/src/acp.rs`) and hands this module each request and
//! notification; the connection answers what needs no session and passes the
//! rest to the session's task:
//!
//! ```text
//!  edge <--- replies ---- session task -- Send, Abort --> Connection
//!   |                      ^      ^                       (as a lane's)
//!   |                      |      +-- transcript_patch,       |
//!   v                      |          shell_output <----------+
//!  connection -- commands -+
//!   initialize, session/new, session/load
//! ```
//!
//! # A client of the conversation lane
//!
//! A session holds the conversation's agent connection, as a page's lane does:
//! its frames go through the admission every frame of a lane takes
//! (`conversation/lane.rs`, `lane_frame`), so there is one way to send, to
//! stop and to restore a conversation. As on the page, a conversation is made
//! with its first message, and its settings change by the operations the
//! page's routes call.
//!
//! The session keeps a copy of the root's transcript, which the root's patches
//! change, and tells the client what of each block it has not been told
//! (`updates.rs`). A transcript read again, after a follow went stale or the
//! client fell behind the outbox, therefore tells only what is new. Subagents
//! have no updates of their own: they show as the root's call that started
//! them, and as what the root makes of their reports.
//!
//! # Turns
//!
//! A `session/prompt` is answered once its message's turn ended and the
//! conversation's tree is idle, root and subagents, so that a subagent's
//! report and what the root answers to it come within the prompt. A later
//! message's turn ends the wait too: the tree then works for that one. The
//! answer is `cancelled` after a stop, an error when the turn failed, also
//! when only its closing save did, else `end_turn`.
//!
//! The client shows the turns that answer its prompts: while it follows the
//! conversation, or once it was told their ends, those ends mark nothing
//! unread and notify nothing (`shown.rs`).
//!
//! # Followed sessions
//!
//! A connection follows a session while one of its prompts waits, and the one
//! it last made or loaded; it lets any other go. A client that leaves ends
//! its sessions' tasks and nothing else: their turns go on.

mod prompt;
mod session;
mod settings;
mod shown;
mod updates;

pub(crate) use shown::ShownTurns;

use std::collections::HashMap;
use std::rc::Rc;

use agent_client_protocol_schema::ProtocolVersion;
use agent_client_protocol_schema::v1::{
    AGENT_METHOD_NAMES, AgentCapabilities, CLIENT_METHOD_NAMES, CancelNotification,
    CloseSessionRequest, Error, Implementation, InitializeResponse, JsonRpcMessage,
    LoadSessionRequest, NewSessionRequest, Notification, PromptCapabilities, PromptRequest,
    RequestId, Response, SessionCapabilities, SessionCloseCapabilities, SessionId,
    SessionNotification, SessionUpdate, SetSessionConfigOptionRequest,
};
use jush_web_api_protocol::ids::ConversationId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use self::session::{Command, Origin};
use crate::shard::Shard;

/// The most requests of one session that wait for its task before the
/// connection reads no further message.
///
/// Bounded because each is held in memory, and a client sends without end.
const COMMANDS: usize = 16;

/// The most bytes of text a message holds that is serialized on the shard's
/// thread; a longer one, and one with a tool call or a file, is serialized on
/// the blocking pool, since it takes more than about a millisecond.
const INLINE_BYTES: usize = 16 * 1024;

/// A request or a notification of the client's, its envelope checked.
#[derive(Debug)]
pub enum AcpMessage {
    Request {
        id: RequestId,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
}

/// An ACP client's connection, as the edge hands it to the shard.
pub struct AcpClient {
    /// The id the connection's `Acp-Connection-Id` and its log lines carry.
    pub connection: jush_shared_types::RequestId,
    /// The client's requests and notifications, in arrival order, from its
    /// `initialize` on.
    pub messages: mpsc::Receiver<AcpMessage>,
    /// Cancelled as the connection ends, the client gone or its web session
    /// over: what it sent that has not begun is dropped.
    pub ended: CancellationToken,
    /// What the client is sent, one message a text frame.
    pub replies: mpsc::Sender<String>,
}

/// The client is gone, and takes nothing more.
#[derive(Debug, Clone, Copy)]
struct Gone;

/// What the connection and its sessions send the client by.
#[derive(Clone)]
struct Peer(mpsc::Sender<String>);

impl Peer {
    /// Answers the request `id`.
    async fn respond<T: Serialize>(&self, id: RequestId, result: Result<T, Error>) -> Result<(), Gone> {
        self.send(serialize(&JsonRpcMessage::wrap(Response::new(id, result)))).await
    }

    /// Tells the client `update` of the session `session`.
    async fn update(&self, session: &SessionId, update: SessionUpdate) -> Result<(), Gone> {
        let message = notification(session, update);
        let inline = matches!(
            message.inner(),
            Notification { params: Some(params), .. } if is_short(&params.update)
        );
        let text = if inline {
            serialize(&message)
        } else {
            blocking(move || serialize(&message)).await?
        };
        self.send(text).await
    }

    async fn send(&self, message: String) -> Result<(), Gone> {
        self.0.send(message).await.map_err(|_| Gone)
    }
}

/// The `session/update` notification of `update`.
fn notification(session: &SessionId, update: SessionUpdate) -> JsonRpcMessage<Notification<SessionNotification>> {
    JsonRpcMessage::wrap(Notification {
        method: CLIENT_METHOD_NAMES.session_update.into(),
        params: Some(SessionNotification::new(session.clone(), update)),
    })
}

/// Whether `update` is short enough to serialize at once.
fn is_short(update: &SessionUpdate) -> bool {
    use agent_client_protocol_schema::v1::ContentBlock;
    match update {
        SessionUpdate::AgentMessageChunk(chunk)
        | SessionUpdate::AgentThoughtChunk(chunk)
        | SessionUpdate::UserMessageChunk(chunk) => {
            matches!(&chunk.content, ContentBlock::Text(text) if text.text.len() <= INLINE_BYTES)
        }
        SessionUpdate::ConfigOptionUpdate(_) => true,
        _ => false,
    }
}

fn serialize(message: &impl Serialize) -> String {
    // The protocol's messages serialize their fields as JSON strings,
    // numbers, arrays and objects with string keys, which serde_json never
    // refuses.
    serde_json::to_string(message).expect("an ACP message serializes to JSON")
}

/// Runs `work` on the blocking pool, which is gone only as the backend's
/// runtime shuts down, when the client is gone with it.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, Gone> {
    tokio::task::spawn_blocking(work).await.map_err(|_| Gone)
}

/// The params of `method`'s request as their type, or the refusal of ones that
/// are not.
fn params<T: for<'de> Deserialize<'de>>(params: Value) -> Result<T, Error> {
    serde_json::from_value(params).map_err(|error| invalid(error.to_string()))
}

/// A request whose params Jush cannot take, for the reason `why`.
fn invalid(why: impl Into<String>) -> Error {
    Error::new(Error::invalid_params().code.into(), why)
}

/// A failure inside the backend, as `why` says it.
fn failed(why: impl std::fmt::Display) -> Error {
    Error::new(Error::internal_error().code.into(), why.to_string())
}

/// The connection's sessions, by their conversations.
struct Sessions {
    shard: Rc<Shard>,
    peer: Peer,
    held: HashMap<ConversationId, mpsc::Sender<Command>>,
    /// The session the connection last made or loaded, which it follows.
    latest: watch::Sender<Option<ConversationId>>,
    ended: CancellationToken,
}

impl Shard {
    /// Serves an ACP client's connection until the client leaves or the shard
    /// closes.
    pub async fn serve_acp(self: Rc<Self>, mut client: AcpClient) {
        // Counted before any wait, as a conversation lane is: the shard's
        // close ends it before the agents shut down.
        let _serving = self.tree_openers().token();
        if self.is_closing() {
            return;
        }
        let mut sessions = Sessions {
            shard: self.clone(),
            peer: Peer(client.replies),
            held: HashMap::new(),
            latest: watch::Sender::new(None),
            ended: client.ended.clone(),
        };
        // A request that began is carried out to its end, since it may be
        // committing; only the wait for the next one is cancelled.
        loop {
            let message = tokio::select! {
                biased;
                () = self.closed() => break,
                () = client.ended.cancelled() => break,
                message = client.messages.recv() => message,
            };
            let Some(message) = message else {
                break;
            };
            if sessions.take(message).await.is_err() {
                break;
            }
        }
        // Ending drops the sessions' senders, which ends their tasks.
        tracing::info!(
            event = "acp_connection.sessions_ended",
            connection = %client.connection,
            user = %self.user(),
            sessions = sessions.held.len(),
            "an ACP connection's sessions ended"
        );
    }
}

impl Sessions {
    /// Takes one message of the client's.
    async fn take(&mut self, message: AcpMessage) -> Result<(), Gone> {
        let (id, method, raw) = match message {
            AcpMessage::Request { id, method, params } => (id, method, params),
            AcpMessage::Notification { method, params } => {
                if method == AGENT_METHOD_NAMES.session_cancel {
                    self.cancel(params).await;
                }
                return Ok(());
            }
        };
        let method = method.as_str();
        let taken = if method == AGENT_METHOD_NAMES.initialize {
            return self.peer.respond(id, Ok(initialized())).await;
        } else if method == AGENT_METHOD_NAMES.session_new {
            self.new_session(id.clone(), raw).await?
        } else if method == AGENT_METHOD_NAMES.session_load {
            self.load_session(id.clone(), raw).await?
        } else if method == AGENT_METHOD_NAMES.session_prompt {
            // A prompt holds files, which take long to read.
            match blocking(move || params::<PromptRequest>(raw)).await? {
                Ok(params) => {
                    let session = params.session_id.clone();
                    self.pass(&session, Command::Prompt { id: id.clone(), params }).await
                }
                Err(error) => Err(error),
            }
        } else if method == AGENT_METHOD_NAMES.session_set_config_option {
            match params::<SetSessionConfigOptionRequest>(raw) {
                Ok(params) => {
                    let session = params.session_id.clone();
                    self.pass(&session, Command::Configure { id: id.clone(), params }).await
                }
                Err(error) => Err(error),
            }
        } else if method == AGENT_METHOD_NAMES.session_close {
            match params::<CloseSessionRequest>(raw) {
                Ok(params) => {
                    let closed = self.pass(&params.session_id, Command::Close { id: id.clone() }).await;
                    if let Some(conversation) = conversation_of(&params.session_id) {
                        self.held.remove(&conversation);
                    }
                    closed
                }
                Err(error) => Err(error),
            }
        } else {
            Err(Error::method_not_found())
        };
        // A request that reached no session's task is answered here.
        match taken {
            Ok(()) => Ok(()),
            Err(error) => self.peer.respond(id, Err::<Value, _>(error)).await,
        }
    }

    async fn new_session(&mut self, id: RequestId, raw: Value) -> Result<Result<(), Error>, Gone> {
        let request: NewSessionRequest = match params(raw) {
            Ok(request) => request,
            Err(error) => return Ok(Err(error)),
        };
        Ok(match self.shard.acp_draft(request).await {
            Ok((conversation, draft)) => {
                self.start(conversation, Origin::Draft(Box::new(draft)), Command::Created { id }).await;
                Ok(())
            }
            Err(error) => Err(error),
        })
    }

    /// Loads a session: by its task when the connection holds one, so that
    /// its prompts stay with it and loads follow one another, else by a new
    /// task.
    async fn load_session(&mut self, id: RequestId, raw: Value) -> Result<Result<(), Error>, Gone> {
        let request: LoadSessionRequest = match params(raw) {
            Ok(request) => request,
            Err(error) => return Ok(Err(error)),
        };
        let load = Command::Load {
            id,
            cwd: request.cwd,
        };
        let load = match self.held(&request.session_id) {
            Some(held) => match held.send(load).await {
                Ok(()) => return Ok(Ok(())),
                // Its task ended.
                Err(mpsc::error::SendError(load)) => load,
            },
            None => load,
        };
        Ok(match self.owned(&request.session_id).await {
            Ok(conversation) => {
                self.start(conversation, Origin::Made, load).await;
                Ok(())
            }
            Err(error) => Err(error),
        })
    }

    /// The user's conversation that `session` names.
    async fn owned(&self, session: &SessionId) -> Result<ConversationId, Error> {
        let unknown = || Error::session_not_found(session.clone());
        let id = conversation_of(session).ok_or_else(unknown)?;
        let record = self
            .shard
            .services()
            .control
            .conversation(id)
            .await
            .map_err(failed)?
            .filter(|record| record.owner == *self.shard.user())
            .ok_or_else(unknown)?;
        Ok(record.id)
    }

    /// Starts the task of the session of `conversation`, with `first` to do.
    async fn start(&mut self, conversation: ConversationId, origin: Origin, first: Command) {
        let (commands, taken) = mpsc::channel(COMMANDS);
        // A fresh channel takes its first command.
        let _ = commands.send(first).await;
        self.held.insert(conversation.clone(), commands);
        let shard = self.shard.clone();
        let peer = self.peer.clone();
        let latest = self.latest.clone();
        let ended = self.ended.clone();
        self.shard.tasks().spawn_local(async move {
            shard.serve_acp_session(conversation, origin, peer, latest, ended, taken).await;
        });
    }

    /// Passes `command` to the task of the session `session`, or says that the
    /// connection holds none.
    async fn pass(&mut self, session: &SessionId, command: Command) -> Result<(), Error> {
        let unknown = || Error::session_not_found(session.clone());
        let held = self.held(session).ok_or_else(unknown)?;
        // A task that ended, as when its conversation was deleted, takes
        // nothing.
        held.send(command).await.map_err(|_| unknown())
    }

    async fn cancel(&mut self, raw: Value) {
        let Ok(request) = params::<CancelNotification>(raw) else {
            return;
        };
        if let Some(held) = self.held(&request.session_id) {
            // A task that ended has nothing to stop.
            let _ = held.send(Command::Cancel).await;
        }
    }

    fn held(&self, session: &SessionId) -> Option<mpsc::Sender<Command>> {
        self.held.get(&conversation_of(session)?).cloned()
    }
}

fn conversation_of(session: &SessionId) -> Option<ConversationId> {
    ConversationId::try_from(&*session.0).ok()
}

/// What Jush offers a client: the protocol's version 1, loading and closing a
/// session, and prompts with images and embedded context. The upgrade
/// authenticated, so it offers no authentication method.
fn initialized() -> InitializeResponse {
    InitializeResponse::new(ProtocolVersion::V1)
        .agent_capabilities(
            AgentCapabilities::new()
                .load_session(true)
                .prompt_capabilities(PromptCapabilities::new().image(true).embedded_context(true))
                .session_capabilities(SessionCapabilities::new().close(SessionCloseCapabilities::new())),
        )
        .agent_info(Implementation::new("jush", jush_shared_artifacts::build_version()).title("Jush".to_owned()))
}
