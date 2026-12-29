//! The socket a session keeps, what its endpoint holds of the last response,
//! and a request's events on it.

use std::{cell::RefCell, collections::BTreeMap, rc::Rc, time::Duration};

use futures_util::StreamExt as _;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::{self, Utf8Bytes};
use tokio_util::sync::CancellationToken;

use super::{
    Encoded, Events, Wire,
    encoded::{ItemDigest, SemanticItem, parsed_arguments},
    pump::{Event, Handle},
};
use crate::{
    ProviderFailure, Socket,
    wire::{
        responses::{ItemDone, Received, ResponsesEvent, ResponsesItem},
        undecodable,
    },
};

/// A session's kept socket, shared by its clones, such as the one of a
/// compaction pass, which runs while the session is idle. Its requests run one
/// at a time.
#[derive(Clone, Default)]
pub struct KeptSocket(Rc<RefCell<State>>);

#[derive(Default)]
struct State {
    open: Option<Open>,
    continuation: Option<Continuation>,
    /// How many answers in a row began on a socket and were cut off there.
    cut_off: u32,
    /// The endpoint said nothing of the last request for longer than it may.
    silent: bool,
}

/// How many answers in a row may be cut off before the session's requests
/// leave the WebSocket: one is a network's bad moment, and a way that cuts
/// each answer would fail every retry of the same request.
const CUT_OFF_LIMIT: u32 = 2;

struct Open {
    /// What a request must have in common with the one the socket was opened
    /// for, such as its account.
    scope: Vec<String>,
    handle: Handle,
}

/// The last completed response on the socket.
struct Continuation {
    response_id: String,
    /// The fields of its request but `input`.
    meta: std::sync::Arc<str>,
    /// The items of its request, which the next one must carry in the same
    /// bytes.
    sent: Vec<ItemDigest>,
    /// The items of its output, which Jush replays in bytes of its own.
    written: Vec<WrittenItem>,
}

/// One item the endpoint wrote.
enum WrittenItem {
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
    /// One Jush could not tell in a replay, such as an empty message: the next
    /// request carries the whole context.
    Unmatchable,
}

/// A request the endpoint began to answer.
pub struct Answer {
    pub first: Received,
    pub rest: Events,
}

impl Answer {
    /// Every event, the first included.
    pub fn events(self) -> Events {
        let first = self.first;
        futures_util::stream::once(async { Ok(first) }).chain(self.rest).boxed_local()
    }
}

/// Why a request did not go out on the kept socket, or got nothing there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Missed {
    /// There is none the request can use.
    NoSocket,
    /// The socket was lost before the first event.
    Lost,
    /// The endpoint took the request and said nothing for [`Wire::silence`].
    Silent,
    /// The endpoint does not know the response it gave last on this very
    /// socket: it cannot go on from any.
    Forgotten,
}

/// A request a new socket took that got no answer Jush can use: what came in
/// its place, if anything, and what followed.
pub struct Unanswered {
    pub first: Option<Result<Received, ProviderFailure>>,
    pub rest: Events,
}

impl Unanswered {
    /// Every event, what came first included.
    pub fn events(self) -> Events {
        futures_util::stream::iter(self.first).chain(self.rest).boxed_local()
    }
}

impl KeptSocket {
    /// Sends `body` on the kept socket when it is alive and was opened for
    /// `scope`: what is new alone when `body` extends the last response, and
    /// the whole of it otherwise. It answers with the first event; a request
    /// cancelled meanwhile answers [`Missed::Lost`].
    pub async fn go_on(
        &self,
        scope: &[&str],
        body: &Encoded,
        wire: &Wire,
        cancel: &CancellationToken,
    ) -> Result<Answer, Missed> {
        let (handle, message, previous) = self.reuse(scope, body).ok_or(Missed::NoSocket)?;
        let mut events = self.events(handle, message, body.clone(), wire.clone(), cancel.clone());
        let missed = match events.next().await {
            Some(Ok(first)) if previous.as_deref().is_some_and(|previous| forgot(&first, previous)) => Missed::Forgotten,
            Some(Ok(first)) if !reached_its_limit(&first) => return Ok(Answer { first, rest: events }),
            _ if std::mem::take(&mut self.0.borrow_mut().silent) => Missed::Silent,
            _ => Missed::Lost,
        };
        drop(events);
        self.drop_socket("reconnect");
        if missed == Missed::Lost && !cancel.is_cancelled() {
            tracing::info!(event = "responses_socket.reconnecting",
                "the kept WebSocket was lost before the first event; trying the full request on a new one");
        }
        Err(missed)
    }

    /// Keeps `socket`, just opened for `scope`, in place of any other, and
    /// sends the whole of `body` on it.
    pub async fn start(
        &self,
        socket: Socket,
        scope: &[&str],
        body: &Encoded,
        wire: &Wire,
        cancel: &CancellationToken,
    ) -> Result<Answer, Unanswered> {
        let handle = Handle::spawn(socket);
        self.keep(scope, handle.clone());
        let mut events = self.events(handle, body.whole(), body.clone(), wire.clone(), cancel.clone());
        match events.next().await {
            Some(Ok(first)) if !reached_its_limit(&first) => Ok(Answer { first, rest: events }),
            first => Err(Unanswered { first, rest: events }),
        }
    }

    /// Whether the session's sockets keep cutting its answers off, which
    /// server-sent events may not; the count starts anew once told.
    pub fn keeps_cutting_off(&self) -> bool {
        let mut state = self.0.borrow_mut();
        let keeps = state.cut_off >= CUT_OFF_LIMIT;
        if keeps {
            state.cut_off = 0;
        }
        keeps
    }

    /// Closes the kept socket: the next request opens another.
    pub fn drop_socket(&self, reason: &'static str) {
        let mut state = self.0.borrow_mut();
        if let Some(open) = state.open.take() {
            open.handle.close(reason);
        }
        state.continuation = None;
    }

    /// Closes the kept socket for good, without waiting for a write that
    /// hangs.
    pub fn close(&self) {
        let mut state = self.0.borrow_mut();
        if let Some(open) = state.open.take() {
            open.handle.close("session_closed");
            open.handle.abort();
        }
        state.continuation = None;
    }

    /// The kept socket for a request of `scope`, its message, and the response
    /// the message goes on from, if any.
    fn reuse(&self, scope: &[&str], body: &Encoded) -> Option<(Handle, Utf8Bytes, Option<String>)> {
        let state = self.0.borrow();
        let usable = state
            .open
            .as_ref()
            .filter(|open| open.handle.is_alive() && open.scope == scope)
            .map(|open| open.handle.clone());
        let Some(handle) = usable else {
            drop(state);
            self.drop_socket("session_changed");
            return None;
        };
        let continued = state.continuation.as_ref().and_then(|last| Some((last, last.unheld(body)?)));
        Some(match continued {
            Some((last, unheld)) => {
                (handle, body.increment(&last.response_id, &unheld), Some(last.response_id.clone()))
            }
            None => (handle, body.whole(), None),
        })
    }

    fn keep(&self, scope: &[&str], handle: Handle) {
        self.drop_socket("replaced");
        self.0.borrow_mut().open = Some(Open {
            scope: scope.iter().map(|part| (*part).to_owned()).collect(),
            handle,
        });
    }

    /// Keeps the completed response `id` to `body`, with its output `written`,
    /// as what the next request goes on from; none when the endpoint gave it
    /// no id or an item Jush could not tell in a replay.
    fn completed(&self, id: Option<&str>, body: &Encoded, written: Vec<WrittenItem>) {
        let id = id.filter(|id| !id.is_empty());
        let matchable = !written.iter().any(|item| matches!(item, WrittenItem::Unmatchable));
        let mut state = self.0.borrow_mut();
        state.cut_off = 0;
        state.continuation = id.filter(|_| matchable).map(|id| Continuation {
            response_id: id.to_owned(),
            meta: body.meta.clone(),
            sent: body.items.iter().map(|item| item.digest).collect(),
            written,
        });
    }

    /// Closes the kept socket only while it is still `handle`: a request that
    /// ended late leaves a newer socket alone.
    fn drop_if(&self, handle: &Handle, reason: &'static str) {
        let current = self.0.borrow().open.as_ref().is_some_and(|open| open.handle.is(handle));
        if current {
            self.drop_socket(reason);
        }
    }

    /// Sends `message` on `handle` and streams the response's events.
    ///
    /// - A completed response becomes what the next request goes on from, and
    ///   the socket stays open.
    /// - Any other end, a failure, a cancellation or a stream dropped early,
    ///   closes the socket, whose half-read response no request may meet.
    fn events(&self, handle: Handle, message: Utf8Bytes, body: Encoded, wire: Wire, cancel: CancellationToken) -> Events {
        let kept = self.clone();
        let Wire { label, silence, idle, decode, sent } = wire;
        async_stream::stream! {
            let mut guard = Guard {
                kept: kept.clone(),
                handle: handle.clone(),
                completed: false,
                reason: "aborted",
            };
            let mut began = false;
            kept.0.borrow_mut().silent = false;
            let weight = message.len() as u64;
            let Some(mut received) = handle.send(message) else {
                guard.reason = "closed";
                yield Err(ProviderFailure::no_answer(format!("{label} WebSocket closed before send")));
                return;
            };
            sent.set(sent.get() + weight);
            let mut output = Output::default();
            // The limit on the next message: `silence` between the request's
            // last byte and the endpoint's first word.
            let mut limit = idle;
            let mut heard = false;
            loop {
                let next = tokio::select! {
                    biased;
                    () = cancel.cancelled() => return,
                    next = next_event(&mut received, limit) => next,
                };
                if began && matches!(next, Next::Closed | Next::Failed(_) | Next::Idle(_)) {
                    kept.0.borrow_mut().cut_off += 1;
                }
                let text = match next {
                    Next::Sent => {
                        limit = silence.or(idle);
                        continue;
                    }
                    Next::Text(text) => text,
                    Next::Closed => {
                        guard.reason = "closed";
                        return;
                    }
                    Next::Idle(idle) => {
                        guard.reason = "idle_timeout";
                        kept.0.borrow_mut().silent = !heard && silence.is_some();
                        yield Err(ProviderFailure::no_answer(format!("{label} WebSocket stream idled for {}ms", idle.as_millis())));
                        return;
                    }
                    Next::SendFailed(error) => {
                        guard.reason = "send_failed";
                        yield Err(ProviderFailure::no_answer(format!("{label} WebSocket send failed: {error}")));
                        return;
                    }
                    Next::Failed(error) => {
                        guard.reason = "failed";
                        yield Err(ProviderFailure::no_answer(format!("{label} WebSocket failed: {error}")));
                        return;
                    }
                    Next::NotText(bytes) => {
                        guard.reason = "protocol_error";
                        let message = format!("{label} API stream sent a binary message that is not UTF-8 text");
                        yield Err(ProviderFailure::protocol(message, String::from_utf8_lossy(&bytes)));
                        return;
                    }
                };
                heard = true;
                limit = idle;
                let event = match decode(&text) {
                    Ok(Some(event)) => event,
                    Ok(None) => continue,
                    Err(error) => {
                        guard.reason = "decode_error";
                        yield Err(undecodable(label, &error, &text));
                        return;
                    }
                };
                match &event.event {
                    ResponsesEvent::TextDelta(_) => output.streamed_text = true,
                    ResponsesEvent::ItemDone(done) => output.item(done, &event.text),
                    ResponsesEvent::Completed(completed) => {
                        let id = completed.response.as_ref().and_then(|response| response.id.as_deref());
                        match output.whole(&event.text) {
                            Some(written) => kept.completed(id, &body, written),
                            None => kept.completed(None, &body, Vec::new()),
                        }
                        guard.completed = true;
                        handle.release();
                        yield Ok(event);
                        return;
                    }
                    ResponsesEvent::Failed(_) | ResponsesEvent::Incomplete(_) | ResponsesEvent::Error(_) => {
                        guard.reason = "response_failed";
                        yield Ok(event);
                        return;
                    }
                    _ => {}
                }
                began = true;
                yield Ok(event);
            }
        }
        .boxed_local()
    }
}

/// Closes the socket of a response that did not complete.
struct Guard {
    kept: KeptSocket,
    handle: Handle,
    completed: bool,
    reason: &'static str,
}

impl Drop for Guard {
    fn drop(&mut self) {
        if !self.completed {
            self.kept.drop_if(&self.handle, self.reason);
        }
    }
}

enum Next {
    Sent,
    Text(String),
    NotText(Vec<u8>),
    Closed,
    SendFailed(tungstenite::Error),
    Failed(tungstenite::Error),
    Idle(Duration),
}

async fn next_event(received: &mut mpsc::UnboundedReceiver<Event>, limit: Option<Duration>) -> Next {
    loop {
        let event = match limit {
            None => received.recv().await,
            Some(limit) => match tokio::time::timeout(limit, received.recv()).await {
                Ok(event) => event,
                Err(_) => return Next::Idle(limit),
            },
        };
        return match event {
            Some(Event::Keepalive) => continue,
            Some(Event::Sent) => Next::Sent,
            None | Some(Event::Closed) => Next::Closed,
            Some(Event::SendFailed(error)) => Next::SendFailed(error),
            Some(Event::Failed(error)) => Next::Failed(error),
            Some(Event::NotText(bytes)) => Next::NotText(bytes),
            Some(Event::Text(text)) => Next::Text(text),
        };
    }
}

/// Whether `event` refuses to go on from the response `previous`: by the code
/// OpenAI documents, or in words that name the response, as xAI's `Response
/// with id=… not found` does.
fn forgot(event: &Received, previous: &str) -> bool {
    let (code, message) = failure(&event.event);
    code == Some("previous_response_not_found") || message.is_some_and(|message| message.contains(previous))
}

/// Whether `event` says that the socket has been open for as long as the
/// endpoint lets one, an hour as a rule.
fn reached_its_limit(event: &Received) -> bool {
    failure(&event.event).0 == Some("websocket_connection_limit_reached")
}

/// The code and the message of a failure, each none where the endpoint gave
/// none, or where `event` is no failure.
fn failure(event: &ResponsesEvent) -> (Option<&str>, Option<&str>) {
    match event {
        ResponsesEvent::Error(error) => {
            let inner = error.error.as_ref();
            (
                inner.and_then(|inner| inner.code.as_deref()).or_else(|| error.code.as_deref()),
                inner.and_then(|inner| inner.message.as_deref()).or_else(|| error.message.as_deref()),
            )
        }
        ResponsesEvent::Failed(failed) => {
            let inner = failed.response.as_ref().and_then(|response| response.error.as_ref());
            (
                inner.and_then(|inner| inner.code.as_deref()),
                inner.and_then(|inner| inner.message.as_deref()),
            )
        }
        _ => (None, None),
    }
}

/// A response's output as its items arrive, for an endpoint whose completion
/// does not repeat it, or lists nothing.
#[derive(Default)]
struct Output {
    items: BTreeMap<u64, WrittenItem>,
    /// An item came without a place of its own.
    unplaced: bool,
    streamed_text: bool,
    message_done: bool,
}

impl Output {
    fn item(&mut self, done: &ItemDone, frame: &str) {
        let item = WrittenItem::done(done, frame);
        self.message_done |= matches!(item, WrittenItem::AssistantText(_));
        match done.output_index {
            Some(index) => self.unplaced |= self.items.insert(index, item).is_some(),
            None => self.unplaced = true,
        }
    }

    /// The whole output: what the completion `frame` lists, else the items
    /// that arrived when none is missing; none when one may be.
    fn whole(&mut self, frame: &str) -> Option<Vec<WrittenItem>> {
        if let Some(listed) = listed_output(frame).filter(|listed| !listed.is_empty()) {
            return Some(listed);
        }
        let complete = !self.unplaced
            && (!self.streamed_text || self.message_done)
            && self.items.keys().zip(0..).all(|(index, expected)| *index == expected);
        complete.then(|| std::mem::take(&mut self.items).into_values().collect())
    }
}

/// The output items the completion `frame` lists; none when it lists none.
fn listed_output(frame: &str) -> Option<Vec<WrittenItem>> {
    let value: Value = serde_json::from_str(frame).ok()?;
    let output = value
        .get("event")
        .and_then(|event| event.get("response"))
        .or_else(|| value.get("response"))?
        .get("output")?
        .as_array()?;
    Some(output.iter().map(WrittenItem::listed).collect())
}

impl WrittenItem {
    /// An item as a completion lists it.
    fn listed(item: &Value) -> Self {
        let text = |key: &str| item.get(key).and_then(Value::as_str).map(str::to_owned);
        match item.get("type").and_then(Value::as_str) {
            Some("reasoning") => Self::reasoning(text("id"), text("encrypted_content")),
            Some("function_call") => Self::function_call(text("call_id"), text("name"), text("arguments")),
            Some("message") => Self::message(
                item.get("content")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|part| match part.get("type").and_then(Value::as_str) {
                        Some("output_text") => part.get("text").and_then(Value::as_str),
                        Some("refusal") => part.get("refusal").and_then(Value::as_str),
                        _ => None,
                    })
                    .collect(),
            ),
            Some(_) => Self::Recorded(item.clone()),
            None => Self::Unmatchable,
        }
    }

    /// An item as its own event brings it.
    fn done(done: &ItemDone, frame: &str) -> Self {
        match done.item.as_ref().and_then(|tagged| tagged.0.as_ref()) {
            Some(ResponsesItem::Reasoning(item)) => Self::reasoning(item.id.clone(), item.encrypted_content.clone()),
            Some(ResponsesItem::FunctionCall(call)) => {
                Self::function_call(call.call_id.clone(), call.name.clone(), call.arguments.clone())
            }
            Some(ResponsesItem::Message(message)) => Self::message(message.text()),
            // One Jush keeps whole, such as a `web_search_call`, and replays
            // as it came.
            None => unmapped_item(frame).map_or(Self::Unmatchable, Self::Recorded),
        }
    }

    fn reasoning(id: Option<String>, encrypted_content: Option<String>) -> Self {
        encrypted_content.map_or(Self::Unmatchable, |encrypted_content| Self::Reasoning { id, encrypted_content })
    }

    fn function_call(call_id: Option<String>, name: Option<String>, arguments: Option<String>) -> Self {
        let (Some(call_id), Some(name), Some(arguments)) = (call_id, name, arguments) else {
            return Self::Unmatchable;
        };
        Self::FunctionCall {
            call_id,
            name,
            arguments: parsed_arguments(&arguments),
        }
    }

    fn message(text: String) -> Self {
        if text.is_empty() { Self::Unmatchable } else { Self::AssistantText(text) }
    }

    /// Whether `replayed` says what the endpoint wrote.
    fn is(&self, replayed: &SemanticItem) -> bool {
        match (self, replayed) {
            (
                Self::Reasoning { id, encrypted_content },
                SemanticItem::Reasoning {
                    id: replayed_id,
                    encrypted_content: Some(replayed_content),
                },
            ) => id == replayed_id && encrypted_content == replayed_content,
            (
                Self::FunctionCall { call_id, name, arguments },
                SemanticItem::FunctionCall {
                    call_id: replayed_call,
                    name: replayed_name,
                    arguments: replayed_arguments,
                },
            ) => call_id == replayed_call && name == replayed_name && arguments == replayed_arguments,
            (Self::AssistantText(text), SemanticItem::AssistantText(replayed)) => text == replayed,
            (Self::Recorded(item), SemanticItem::Recorded(replayed)) => item == replayed,
            _ => false,
        }
    }
}

/// The item of an event as it came, for a type Jush does not map.
fn unmapped_item(frame: &str) -> Option<Value> {
    let mut value: Value = serde_json::from_str(frame).ok()?;
    let item = match value.get_mut("event").and_then(|event| event.get_mut("item")) {
        Some(item) => item.take(),
        None => value.get_mut("item")?.take(),
    };
    item.is_object().then_some(item)
}

impl Continuation {
    /// The places of the items of `body` that the endpoint does not hold; none
    /// when `body` does not go on from the response, or adds nothing to it.
    ///
    /// Jush replays each call's result right after its call, with the pictures
    /// the tool returned in a user item, so the results of parallel calls stand
    /// between items the endpoint wrote in a row.
    fn unheld(&self, body: &Encoded) -> Option<Vec<usize>> {
        let (sent, after) = body.items.split_at_checked(self.sent.len())?;
        if self.meta != body.meta || !self.sent.iter().zip(sent).all(|(held, item)| *held == item.digest) {
            return None;
        }
        let mut unheld = Vec::new();
        let mut written = self.written.iter().peekable();
        for (place, item) in (self.sent.len()..).zip(after) {
            match (written.peek(), &item.semantic) {
                (None, _) | (Some(_), SemanticItem::CallOutput) => unheld.push(place),
                (Some(next), replayed) if next.is(replayed) => {
                    written.next();
                }
                (Some(_), SemanticItem::SentOnly) if !unheld.is_empty() => unheld.push(place),
                (Some(_), _) => return None,
            }
        }
        (written.next().is_none() && !unheld.is_empty()).then_some(unheld)
    }
}
