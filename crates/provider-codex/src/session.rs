//! Per-session Codex transport state: turn sticky routing (`x-codex-turn-state`),
//! a kept Responses WebSocket connection, and the incremental continuation
//! baseline of the last completed response on that connection.

use std::{cell::RefCell, rc::Rc, sync::Arc};

use http::HeaderMap;
use jush_provider_common::wire::responses::{ItemDone, ResponsesItem};
use serde_json::Value;
use tokio::{sync::mpsc, task::AbortHandle};
use tokio_tungstenite::tungstenite::{Error as WsError, Utf8Bytes};

use crate::request::{Encoded, EncodedItem, SemanticItem};

/// The response and request header carrying the Codex backend's per-turn
/// sticky-routing token.
pub(crate) const TURN_STATE_HEADER: &str = "x-codex-turn-state";

/// Shared handle to one session's Codex transport state, also borrowed by its
/// sequential compaction copy (`for_compaction`), never shared across
/// concurrent runs.
#[derive(Clone, Default)]
pub(crate) struct Session(Rc<RefCell<SessionState>>);

#[derive(Default)]
struct SessionState {
    account_id: Option<String>,
    turn_id: Option<String>,
    turn_state: Option<String>,
    socket: Option<KeptSocket>,
    continuation: Option<Continuation>,
}

struct KeptSocket {
    account_id: String,
    cache_session: String,
    thread_id: String,
    handle: WsHandle,
}

/// The state of the last completed response on the kept WebSocket.
struct Continuation {
    response_id: String,
    meta_json: String,
    baseline: Vec<BaselineItem>,
}

/// One item held by the server for `Continuation::response_id`.
#[derive(Debug, Clone)]
pub(crate) enum BaselineItem {
    /// An item Jush sent in a request, matched verbatim by its encoded JSON.
    Sent(String),
    /// An item the server emitted in a response, matched semantically against
    /// how Jush replays it on the next request.
    Server(ServerItem),
}

#[derive(Debug, Clone)]
pub(crate) enum ServerItem {
    Reasoning {
        id: Option<String>,
        encrypted_content: String,
    },
    FunctionCall {
        call_id: String,
        name: String,
        arguments: Value,
    },
    AssistantText(String),
    Recorded(Value),
    /// An item that cannot be matched safely against replay (such as an empty
    /// message or unencrypted reasoning); forces full input on the next call.
    Unmatchable,
}

/// Aborts the background pump task once every `WsHandle` clone is dropped so a
/// stalled write or flush can never outlive its runtime.
struct PumpAbort(AbortHandle);

impl Drop for PumpAbort {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A live WebSocket connection driven by a background pump task that answers
/// server `Ping` frames with `Pong` while idle between calls.
#[derive(Clone)]
pub(crate) struct WsHandle {
    cmd_tx: mpsc::UnboundedSender<WsCommand>,
    abort: Arc<PumpAbort>,
}

pub(crate) enum WsCommand {
    Send {
        text: Utf8Bytes,
        reply: mpsc::UnboundedSender<WsEvent>,
    },
    /// The response ended cleanly; return the pump to idle keepalive mode.
    Release,
    Close(&'static str),
}

pub(crate) enum WsEvent {
    Text(String),
    NotText(Vec<u8>),
    /// A `Ping` or `Pong` control frame arrived while a response was active;
    /// restarts the caller's idle timeout without emitting a response event.
    Keepalive,
    SendFailed(WsError),
    Failed(WsError),
    Closed,
}

impl WsHandle {
    pub(crate) fn new(cmd_tx: mpsc::UnboundedSender<WsCommand>, abort: AbortHandle) -> Self {
        Self {
            cmd_tx,
            abort: Arc::new(PumpAbort(abort)),
        }
    }

    pub(crate) fn is_alive(&self) -> bool {
        !self.cmd_tx.is_closed() && !self.abort.0.is_finished()
    }

    pub(crate) fn send(&self, text: Utf8Bytes) -> Option<mpsc::UnboundedReceiver<WsEvent>> {
        let (reply_tx, reply_rx) = mpsc::unbounded_channel();
        self.cmd_tx
            .send(WsCommand::Send {
                text,
                reply: reply_tx,
            })
            .ok()?;
        Some(reply_rx)
    }

    pub(crate) fn release(&self) {
        let _ = self.cmd_tx.send(WsCommand::Release);
    }

    pub(crate) fn close(&self, reason: &'static str) {
        let _ = self.cmd_tx.send(WsCommand::Close(reason));
    }

    pub(crate) fn abort(&self) {
        self.abort.0.abort();
    }

    pub(crate) fn same_channel(&self, other: &Self) -> bool {
        self.cmd_tx.same_channel(&other.cmd_tx)
    }
}

/// What a WebSocket call can reuse from the session before sending.
pub(crate) struct ReusedSocket {
    pub(crate) handle: WsHandle,
    pub(crate) message: Utf8Bytes,
    pub(crate) incremental: bool,
}

impl Session {
    /// Updates turn tracking when `turn_id` starts a new turn: clears
    /// `x-codex-turn-state` (never sent across turns) while keeping the open
    /// WebSocket and continuation baseline across turns of the same session.
    pub(crate) fn begin_turn(&self, turn_id: &str) {
        let mut state = self.0.borrow_mut();
        if state.turn_id.as_deref() != Some(turn_id) {
            state.turn_id = Some(turn_id.to_owned());
            state.turn_state = None;
        }
    }

    /// Resets connection and routing state when the owning account changes.
    pub(crate) fn ensure_account(&self, account_id: &str) {
        let mut state = self.0.borrow_mut();
        if state.account_id.as_deref() != Some(account_id) {
            if let Some(socket) = state.socket.take() {
                socket.handle.close("account_changed");
            }
            state.continuation = None;
            state.turn_state = None;
            state.account_id = Some(account_id.to_owned());
        }
    }

    /// Current turn's sticky-routing token, if captured.
    pub(crate) fn turn_state(&self) -> Option<String> {
        self.0.borrow().turn_state.clone()
    }

    /// Captures the turn's first `x-codex-turn-state` token; subsequent values
    /// within the same turn keep the first token unchanged.
    pub(crate) fn record_turn_state(&self, value: &str) {
        if value.is_empty() {
            return;
        }
        let mut state = self.0.borrow_mut();
        if state.turn_state.is_none() {
            state.turn_state = Some(value.to_owned());
        }
    }

    /// Captures `x-codex-turn-state` from HTTP or WebSocket handshake headers.
    pub(crate) fn capture_turn_state_headers(&self, headers: &HeaderMap) {
        if let Some(value) = headers
            .get(TURN_STATE_HEADER)
            .and_then(|value| value.to_str().ok())
        {
            self.record_turn_state(value);
        }
    }

    /// Reuses the kept WebSocket if it is still alive and belongs to the same
    /// `(account_id, cache_session, thread_id)`. When the continuation baseline
    /// also matches, encodes an incremental `previous_response_id` message.
    pub(crate) fn take_reusable_websocket(
        &self,
        account_id: &str,
        cache_session: &str,
        thread_id: &str,
        encoded: &Encoded,
    ) -> Option<ReusedSocket> {
        let mut state = self.0.borrow_mut();
        let matches = state.socket.as_ref().is_some_and(|socket| {
            socket.handle.is_alive()
                && socket.account_id == account_id
                && socket.cache_session == cache_session
                && socket.thread_id == thread_id
        });
        if !matches {
            if let Some(socket) = state.socket.take() {
                socket.handle.close("session_changed");
            }
            state.continuation = None;
            return None;
        }
        let handle = state.socket.as_ref()?.handle.clone();
        if let Some(continuation) = &state.continuation
            && continuation.meta_json == encoded.meta_json
            && let Some(from_index) = match_prefix(&continuation.baseline, &encoded.items)
        {
            return Some(ReusedSocket {
                handle,
                message: encoded.websocket_incremental(&continuation.response_id, from_index),
                incremental: true,
            });
        }
        let message = encoded.websocket.clone()?;
        Some(ReusedSocket {
            handle,
            message,
            incremental: false,
        })
    }

    /// Installs a freshly opened WebSocket, replacing any previous socket.
    pub(crate) fn store_websocket(
        &self,
        account_id: String,
        cache_session: String,
        thread_id: String,
        handle: WsHandle,
    ) {
        let mut state = self.0.borrow_mut();
        if let Some(previous) = state.socket.replace(KeptSocket {
            account_id,
            cache_session,
            thread_id,
            handle,
        }) {
            previous.handle.close("replaced");
        }
        state.continuation = None;
    }

    /// Records a completed response's continuation baseline for the kept socket.
    pub(crate) fn commit_continuation(
        &self,
        response_id: Option<&str>,
        encoded: &Encoded,
        server_outputs: Vec<ServerItem>,
    ) {
        let mut state = self.0.borrow_mut();
        let Some(response_id) = response_id.filter(|id| !id.is_empty()) else {
            state.continuation = None;
            return;
        };
        if server_outputs
            .iter()
            .any(|item| matches!(item, ServerItem::Unmatchable))
        {
            state.continuation = None;
            return;
        }
        let mut baseline = Vec::with_capacity(encoded.items.len() + server_outputs.len());
        baseline.extend(
            encoded
                .items
                .iter()
                .map(|item| BaselineItem::Sent(item.raw_json.clone())),
        );
        baseline.extend(server_outputs.into_iter().map(BaselineItem::Server));
        state.continuation = Some(Continuation {
            response_id: response_id.to_owned(),
            meta_json: encoded.meta_json.clone(),
            baseline,
        });
    }

    /// Drops the kept WebSocket and continuation while keeping the turn's
    /// sticky-routing token for retries or fallback in the same turn.
    pub(crate) fn drop_websocket(&self, reason: &'static str) {
        let mut state = self.0.borrow_mut();
        if let Some(socket) = state.socket.take() {
            socket.handle.close(reason);
        }
        state.continuation = None;
    }

    /// Drops the kept WebSocket only if it is still `handle`, preventing a
    /// finished or replaced stream's drop guard from disturbing a newer socket.
    pub(crate) fn drop_websocket_if_same(&self, handle: &WsHandle, reason: &'static str) {
        let mut state = self.0.borrow_mut();
        if state
            .socket
            .as_ref()
            .is_some_and(|socket| socket.handle.same_channel(handle))
        {
            if let Some(socket) = state.socket.take() {
                socket.handle.close(reason);
            }
            state.continuation = None;
        }
    }

    /// Closes the kept WebSocket, aborts its pump task immediately so stalled
    /// writes cannot outlive the runtime, and clears all session state.
    pub(crate) fn close(&self) {
        let mut state = self.0.borrow_mut();
        if let Some(socket) = state.socket.take() {
            socket.handle.close("session_closed");
            socket.handle.abort();
        }
        state.continuation = None;
        state.turn_state = None;
        state.turn_id = None;
        state.account_id = None;
    }
}

/// Extracts the authoritative server-ordered `response.output` items from a
/// `response.completed` / `response.done` raw frame. Returns `None` when the
/// completion frame omits `response.output`.
pub(crate) fn server_items_from_completed(raw_frame: &str) -> Option<Vec<ServerItem>> {
    let value: Value = serde_json::from_str(raw_frame).ok()?;
    let output = value
        .get("event")
        .and_then(|event| event.get("response"))
        .or_else(|| value.get("response"))?
        .get("output")?
        .as_array()?;
    Some(output.iter().map(server_item_from_json).collect())
}

fn server_item_from_json(item: &Value) -> ServerItem {
    let Some(object) = item.as_object() else {
        return ServerItem::Unmatchable;
    };
    match object.get("type").and_then(Value::as_str) {
        Some("reasoning") => {
            let Some(encrypted) = object
                .get("encrypted_content")
                .and_then(Value::as_str)
                .map(str::to_owned)
            else {
                return ServerItem::Unmatchable;
            };
            let id = object
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_owned);
            ServerItem::Reasoning {
                id,
                encrypted_content: encrypted,
            }
        }
        Some("function_call") => {
            let (Some(call_id), Some(name), Some(arguments)) = (
                object.get("call_id").and_then(Value::as_str),
                object.get("name").and_then(Value::as_str),
                object.get("arguments").and_then(Value::as_str),
            ) else {
                return ServerItem::Unmatchable;
            };
            let parsed = serde_json::from_str(arguments)
                .unwrap_or_else(|_| Value::String(arguments.to_owned()));
            ServerItem::FunctionCall {
                call_id: call_id.to_owned(),
                name: name.to_owned(),
                arguments: parsed,
            }
        }
        Some("message") => {
            let text: String = object
                .get("content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|part| match part.get("type").and_then(Value::as_str) {
                    Some("output_text") => part.get("text").and_then(Value::as_str),
                    Some("refusal") => part.get("refusal").and_then(Value::as_str),
                    _ => None,
                })
                .collect();
            if text.is_empty() {
                ServerItem::Unmatchable
            } else {
                ServerItem::AssistantText(text)
            }
        }
        Some(_) => ServerItem::Recorded(item.clone()),
        None => ServerItem::Unmatchable,
    }
}

/// Converts a completed output item from `response.output_item.done` into a
/// `ServerItem` when a completion frame omits `response.output`.
pub(crate) fn server_item_from_done(done: &ItemDone, raw_frame: &str) -> ServerItem {
    match done.item.as_ref().and_then(|tagged| tagged.0.as_ref()) {
        Some(ResponsesItem::Reasoning(item)) => match &item.encrypted_content {
            Some(encrypted) => ServerItem::Reasoning {
                id: item.id.clone(),
                encrypted_content: encrypted.clone(),
            },
            None => ServerItem::Unmatchable,
        },
        Some(ResponsesItem::FunctionCall(call)) => {
            let (Some(call_id), Some(name), Some(arguments)) =
                (&call.call_id, &call.name, &call.arguments)
            else {
                return ServerItem::Unmatchable;
            };
            let parsed = serde_json::from_str(arguments)
                .unwrap_or_else(|_| Value::String(arguments.clone()));
            ServerItem::FunctionCall {
                call_id: call_id.clone(),
                name: name.clone(),
                arguments: parsed,
            }
        }
        Some(ResponsesItem::Message(message)) => {
            let text = message.text();
            if text.is_empty() {
                ServerItem::Unmatchable
            } else {
                ServerItem::AssistantText(text)
            }
        }
        None => {
            // An unknown item (such as `web_search_call`) is stored verbatim
            // and replayed whole as a recorded item.
            extract_unknown_item(raw_frame)
                .map(ServerItem::Recorded)
                .unwrap_or(ServerItem::Unmatchable)
        }
    }
}

fn extract_unknown_item(raw_frame: &str) -> Option<Value> {
    let mut value: Value = serde_json::from_str(raw_frame).ok()?;
    let item = if let Some(item) = value.get_mut("event").and_then(|event| event.get_mut("item")) {
        item.take()
    } else {
        value.get_mut("item")?.take()
    };
    item.is_object().then_some(item)
}

/// Returns `Some(baseline.len())` when `current` strictly extends `baseline`
/// (with at least one new item after the matched prefix); `None` forces a full
/// request.
fn match_prefix(baseline: &[BaselineItem], current: &[EncodedItem]) -> Option<usize> {
    if current.len() <= baseline.len() {
        return None;
    }
    for (expected, actual) in baseline.iter().zip(current.iter()) {
        let matched = match expected {
            BaselineItem::Sent(raw) => actual.raw_json == *raw,
            BaselineItem::Server(server) => match (server, &actual.semantic) {
                (
                    ServerItem::Reasoning {
                        id: exp_id,
                        encrypted_content: exp_enc,
                    },
                    SemanticItem::Reasoning {
                        id: act_id,
                        encrypted_content: Some(act_enc),
                    },
                ) => exp_id == act_id && exp_enc == act_enc,
                (
                    ServerItem::FunctionCall {
                        call_id: exp_call,
                        name: exp_name,
                        arguments: exp_args,
                    },
                    SemanticItem::FunctionCall {
                        call_id: act_call,
                        name: act_name,
                        arguments: act_args,
                    },
                ) => exp_call == act_call && exp_name == act_name && exp_args == act_args,
                (ServerItem::AssistantText(exp), SemanticItem::AssistantText(act)) => exp == act,
                (ServerItem::Recorded(exp), SemanticItem::Recorded(act)) => exp == act,
                _ => false,
            },
        };
        if !matched {
            return None;
        }
    }
    Some(baseline.len())
}
