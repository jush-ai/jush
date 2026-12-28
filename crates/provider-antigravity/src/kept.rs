//! A conversation whose sessions `agy` keeps: where the transcript stands in
//! them, and how a new process goes on.
//!
//! Jush reaches a session only through `session/new`, `session/load`,
//! `session/fork` and `session/prompt`. It keeps no history to send: each
//! block the session took or gave keeps an [`Anchor`], an entry of the block,
//! as the steps of the other family are (`record.rs`). An edit cuts the
//! anchors with the blocks and a Fork of the conversation copies them, so the
//! blocks alone say which session holds the history, and up to where.
//!
//! ```text
//! blocks     user ──── text ─ call ─── text ──── user ──── ...
//! anchors    Sent      -      Called   Ended     Sent
//!                             └ Sent, once the call's result was given
//! ```
//!
//! A new process goes on from the last anchor ([`opening`]):
//!
//! - in the session itself, when it holds what the anchor says and nothing
//!   more: `agy` replays the user's texts as it loads a session, and their
//!   number, which only grows, says how far the session went;
//! - in a fork of it, when it went further, as after an edit, or may have, as
//!   when an answer is regenerated, or is not this conversation's to go on in.
//!   `agy` forks at the end of the turn a message is in and nowhere else
//!   (measured), so a history that ends inside a turn the session went on from
//!   is refused.
//!
//! What the blocks hold after the anchor is then the prompt: the user's
//! messages, and the result of a call that ended with no process to take it.

use jush_provider_common::{EntriesOf, ErrorCode, InferenceItem, InferenceRequest, OutputBlocks, ProviderEvent, ProviderFailure};
use jush_shared_types::Entry;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The tag on `Entry` values that hold an [`Anchor`].
const ANCHOR_OWNER: &str = "antigravity-compat:";

/// Where in a session a block of the transcript stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Anchor {
    /// `agy`'s id of the session.
    session: String,
    /// The agent whose session it is in Jush, which alone goes on in it: a
    /// Fork of the conversation copies the anchor to another one.
    node: String,
    /// The hash of the agent the session was made with, which `agy` keeps for
    /// good: another system prompt needs a fork.
    agent: String,
    /// How many texts the user's side sent the session so far.
    texts: usize,
    /// `agy`'s id of the model's latest message of the turn, if it wrote one.
    message: Option<String>,
    point: Point,
}

/// What the session had just done at an anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Point {
    /// It was given the block's message, or the result of its call.
    Sent,
    /// The model called a tool, whose result it waits for.
    Called,
    /// The turn ended.
    Ended,
}

/// How a process opens its session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Opening {
    /// The history holds nothing of a model: a new session.
    New,
    /// The session itself, as long as it holds `texts` texts.
    Continue {
        session: String,
        texts: usize,
        /// The first item the session was not given.
        from: usize,
    },
    /// A new session with the history of `session`, up to the end of the turn
    /// the message `at` is in, or all of it.
    Fork {
        session: String,
        at: Option<String>,
        texts: usize,
        from: usize,
    },
    /// No session of `agy` holds the history.
    Refuse(Reason),
}

/// Why no session holds the history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reason {
    /// Another provider's model answered in it.
    Foreign,
    /// The account has no such session, or not all of it.
    Gone,
    /// It ends inside a turn that went on in the session.
    InsideTurn,
}

impl Reason {
    /// The failure of a request refused for it, which no retry fixes.
    pub(crate) fn failure(self) -> ProviderFailure {
        let (code, why) = match self {
            Self::Foreign => (
                ErrorCode::HistoryForeign,
                "Another provider’s model answered in this conversation, and agy goes on only in its own sessions. Start a new conversation, or choose another provider’s model.",
            ),
            Self::Gone => (
                ErrorCode::HistoryGone,
                "This account has no session of agy for this conversation. Switch to the account that has it, start a new conversation, or choose another provider’s model.",
            ),
            Self::InsideTurn => (
                ErrorCode::HistoryInsideTurn,
                "agy goes back only to the end of a turn. Edit the message that started the turn, start a new conversation, or choose another provider’s model.",
            ),
        };
        ProviderFailure {
            message: why.to_owned(),
            code: Some(code),
            diagnostics: None,
            retry_after: None,
        }
    }
}

/// How `request` opens on the agent whose hash is `agent`.
///
/// `held` is how many texts a load of the last anchor's session replayed, none
/// before one was tried; a `Continue` answered without it stands only when
/// the load replays as many as it says. A `copy`, such as the one a compaction
/// asks for its summary, never writes into the conversation's session, and its
/// last message is its own even where the block's was sent before.
pub(crate) fn opening(request: &InferenceRequest, agent: &str, copy: bool, held: Option<usize>) -> Opening {
    let items = &request.items;
    let mut anchors = anchors(request);
    if copy {
        let input = items.iter().rposition(|item| !is_input(item)).map_or(0, |last| last + 1);
        anchors.retain(|(from, anchor)| *from <= input || anchor.point != Point::Sent);
    }
    let Some((from, last)) = anchors.last() else {
        return match items.iter().any(is_output) {
            true => Opening::Refuse(Reason::Foreign),
            false => Opening::New,
        };
    };
    let from = *from;
    // Only what a stopped or failed run wrote of its answer has no anchor
    // after the input that asked for it.
    let mut unanswered = last.point == Point::Ended;
    for item in &items[from..] {
        if is_output(item) && unanswered {
            return Opening::Refuse(Reason::Foreign);
        }
        unanswered |= is_input(item);
    }
    // A message no answer follows is sent again from where the last turn ended:
    // the session may hold an answer the user had regenerated.
    if last.point == Point::Sent
        && let Some(before) = before_unanswered(items, &anchors)
    {
        return before;
    }
    let forks = copy || last.node != request.session_id || last.agent != agent;
    if forks && last.point == Point::Ended && last.message.is_some() {
        return fork(from, last);
    }
    match held {
        Some(held) if held > last.texts => {
            before_unanswered(items, &anchors).unwrap_or(Opening::Refuse(Reason::InsideTurn))
        }
        // The session lost what was sent last, as when the server lost power.
        // It goes on from an earlier anchor when nothing was answered since.
        Some(held) if held < last.texts => {
            let earlier = anchors
                .iter()
                .rev()
                .find(|(_, anchor)| anchor.session == last.session && anchor.texts == held);
            match earlier {
                Some((from, anchor)) if !items[*from..].iter().any(is_output) => {
                    whole(forks, *from, anchor)
                }
                _ => Opening::Refuse(Reason::Gone),
            }
        }
        Some(_) => whole(forks, from, last),
        None => whole(false, from, last),
    }
}

/// A session that holds the turns answered in full, and not the messages after
/// them; none when `items` hold a part of an answer to those.
fn before_unanswered(items: &[InferenceItem], anchors: &[(usize, Anchor)]) -> Option<Opening> {
    let ended = anchors
        .iter()
        .rev()
        .find(|(_, anchor)| anchor.point == Point::Ended && anchor.message.is_some());
    match ended {
        Some((from, ended)) => (!items[*from..].iter().any(is_output)).then(|| fork(*from, ended)),
        None => (!items.iter().any(is_output)).then_some(Opening::New),
    }
}

/// The session of `anchor` as it is, or a fork of all of it.
fn whole(forks: bool, from: usize, anchor: &Anchor) -> Opening {
    let session = anchor.session.clone();
    let texts = anchor.texts;
    match forks {
        true => Opening::Fork { session, at: None, texts, from },
        false => Opening::Continue { session, texts, from },
    }
}

/// A fork at the end of the turn `ended` is the end of.
fn fork(from: usize, ended: &Anchor) -> Opening {
    Opening::Fork {
        session: ended.session.clone(),
        at: ended.message.clone(),
        texts: ended.texts,
        from,
    }
}

/// The anchors of `request`'s blocks in order, each with the first item after
/// what it says the session holds.
fn anchors(request: &InferenceRequest) -> Vec<(usize, Anchor)> {
    let mut anchors = Vec::new();
    for block in request.blocks.iter() {
        for entry in &block.entries {
            if entry.owner() != ANCHOR_OWNER {
                continue;
            }
            let Ok(anchor) = entry.decode::<Anchor>() else {
                continue;
            };
            // A call's block gives its result too, which a session that
            // waits for it does not have.
            let result = request.items[block.items.clone()]
                .iter()
                .position(|item| matches!(item, InferenceItem::ToolResult { .. }))
                .filter(|_| anchor.point == Point::Called);
            let from = result.map_or(block.items.end, |result| block.items.start + result);
            anchors.push((from, anchor));
        }
    }
    anchors
}

/// Whether the session is given `item`.
fn is_input(item: &InferenceItem) -> bool {
    matches!(
        item,
        InferenceItem::UserMessage { .. }
            | InferenceItem::UserSteer { .. }
            | InferenceItem::DeveloperContext { .. }
            | InferenceItem::ToolResult { .. }
    )
}

/// Whether a model wrote `item`.
fn is_output(item: &InferenceItem) -> bool {
    matches!(
        item,
        InferenceItem::AssistantText { .. }
            | InferenceItem::AssistantThinking { .. }
            | InferenceItem::Opaque { .. }
            | InferenceItem::ToolUse { .. }
    )
}

/// Whether `update`, a `session/update`'s, replays a text the user's side sent.
pub(crate) fn is_sent_text(update: &Value) -> bool {
    update.get("sessionUpdate").and_then(Value::as_str) == Some("user_message_chunk")
        && update["content"].get("text").is_some()
}

/// How a process's session grows, for the anchors its runs leave.
pub(crate) struct Thread {
    /// Where the session stands: the anchor of what happens next, but for its
    /// point.
    at: Anchor,
    /// The items given since the run began, whose blocks get an anchor.
    given: Vec<usize>,
    output: OutputBlocks,
}

impl Thread {
    /// The thread of a session of `node` that holds `texts` texts, made with
    /// the agent whose hash is `agent`.
    pub(crate) fn new(session: String, node: String, agent: String, texts: usize) -> Self {
        Self {
            at: Anchor {
                session,
                node,
                agent,
                texts,
                message: None,
                point: Point::Sent,
            },
            given: Vec::new(),
            output: OutputBlocks::default(),
        }
    }

    /// A run of the turn `turn_id` begins by giving the session `items` of its
    /// request.
    pub(crate) fn begin_run(&mut self, turn_id: &str, items: Vec<usize>) {
        self.output.begin_run(turn_id);
        self.given = items;
    }

    /// The session was sent a prompt of `blocks`, ACP content; `opens` when it
    /// starts a turn. `agy` replays each text of it, and no image (measured).
    pub(crate) fn prompted(&mut self, blocks: &[Value], opens: bool) {
        self.at.texts += blocks.iter().filter(|block| block["type"] == "text").count();
        if opens {
            self.at.message = None;
        }
    }

    /// Notes what the session's `update` says of the model's message.
    pub(crate) fn update(&mut self, update: &Value) {
        if update.get("sessionUpdate").and_then(Value::as_str) == Some("agent_message_chunk")
            && let Some(id) = update.get("messageId").and_then(Value::as_str)
        {
            self.at.message = Some(id.to_owned());
        }
    }

    pub(crate) fn observe(&mut self, event: &ProviderEvent) {
        self.output.observe(event);
    }

    /// The anchors of what the run gave the session.
    pub(crate) fn given(&mut self) -> Vec<ProviderEvent> {
        std::mem::take(&mut self.given)
            .into_iter()
            .map(|item| self.anchor(EntriesOf::Item(item), Point::Sent))
            .collect()
    }

    /// The anchor of the run's end, at a call or at the turn's end; none for a
    /// run that wrote no block.
    pub(crate) fn ended(&self, called: bool) -> Option<ProviderEvent> {
        let point = if called { Point::Called } else { Point::Ended };
        Some(self.anchor(EntriesOf::Output(self.output.last()?), point))
    }

    fn anchor(&self, of: EntriesOf, point: Point) -> ProviderEvent {
        let anchor = Anchor { point, ..self.at.clone() };
        ProviderEvent::Entries {
            of,
            entries: vec![Entry::new(ANCHOR_OWNER, &anchor).expect("an anchor serializes")],
        }
    }
}
