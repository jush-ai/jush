//! The conversation lane: a conversation's lane of the page connection, which
//! the user's core serves once it opened.
//!
//! The lane decodes each message into a client frame and hands it to the
//! conversation's agent connection, one at a time in arrival order. The
//! connection's outbox carries every server frame back, with the failure facts
//! of the error blocks it brings; its media are references into the owner's
//! blobs already.
//!
//! # Refused frames
//!
//! A frame the backend refuses before the agent sees it is answered with an
//! `error` frame:
//!
//! - `invalid_frame`: the message is not a valid frame.
//! - `run_refused`: a plugin of the program's refused what the frame starts
//!   (`Request::BeforeRun`).
//! - `model_not_selected`: an `open` of a conversation that has no model yet.
//! - `provider_not_found`: an `open` of a conversation whose provider the user
//!   may no longer use.
//! - `frame_delivery_failed`: storage failed to prepare the frame.
//!
//! Whoever serves the lane refuses frames of its own before the lane does
//! anything of them ([`LaneSide::refuses`]). A message that is not JSON
//! closes the lane.
//!
//! # Its two halves
//!
//! The lane reads the page and writes to it at once, and neither half waits
//! for the other:
//!
//! ```text
//! page ──► reading: one frame at a time ──► the agent
//!             │ replies, what it follows       │ outbox
//!             ▼                                ▼
//! page ◄── writing ◄── the conversation's own frames, once read
//! ```
//!
//! So a stop reaches the agent, and the page sees the agent idle, while the
//! lane still reads the conversation's metadata or the page is slow to take
//! what it was sent.
//!
//! # The conversation's own frames
//!
//! Beside the agents' frames, the lane sends what the core keeps of the
//! conversation itself (`ConversationFrame`) as it changes, never as the
//! answer to an `open`: its metadata, whole, or, to a page that holds it and
//! understands `metadata_changed`, as the fields that changed
//! (`metadata_changes`); and the description of an attachment an agent
//! uploaded since the page's `open`, as a reply may name it before it exists.
//! The page reads the metadata by its route, then follows it by the `open` and
//! `follow` frames, naming the tag it holds; the lane reads the value and
//! sends it when its tag differs, and at each change. A value the page does
//! not follow is not sent. Only a lane of the conversation hears of them.
//!
//! What whoever serves the lane keeps beside the conversation, as Jush's
//! server keeps a draft, goes the same way through its [`LaneSide`], in the
//! same message.
//!
//! # A conversation's first message
//!
//! The request that creates a conversation may carry its first message
//! (`admit_first_message`). A connection of its own then takes the frames a
//! page's lane would send, an `open` and the `send`, through the same
//! handling, so the message is admitted as any `send` is: its files resolved
//! in the conversation, its id checked against the messages already taken. The
//! request answers from what the connection's outbox holds, and the connection
//! goes; the page's lane opens afterwards, and the page reads the reply so far
//! with the root's latest page.
//!
//! # Attachments
//!
//! A transcript frame carries the attachments its blocks and its appended
//! text name, whichever agent stored them, and the facts of the plugins'
//! reply blocks they name (`attachment_facts`), read as it is sent, as its
//! failure facts are. A reply streams in pieces, so a frame that
//! completes a tag in the text so far names it, whichever piece it ends in.
//!
//! # Frames the lane rewrites
//!
//! - An `open` takes the conversation's settings order, so the tree opens with
//!   the model selection the record holds.
//! - A `send_saved` becomes the `send` or `steer` of the message saved for later
//!   it names, as the lane's side holds it or as an edit changed it, and the
//!   side hears once the session took it. One the side does not hold is
//!   answered with a `rejected` frame (`saved_not_found`), unless an edit
//!   changed it: the edit holds the whole message, which goes as it is.

use std::rc::{Rc, Weak};

use axum::extract::ws::close_code;
use jush_agent_server::{ContentError, ContentResolver, FileReference, Outgoing, ResolvedFiles, RestoreError, Taken};
use jush_agent_store::media::HeldMedia;
use jush_agent_store::StoreError;
use tokio::sync::{mpsc, oneshot};
use jush_core_store::StorageError;
use jush_core_store::conversation_index::{ConversationRecord, RecordChange};
use jush_core_sync::Part;
use jush_core_store::conversation_attachments::{AttachmentRow, uploaded_after};
use jush_core_store::tree::{self, BlockRead, Transcript};
use jush_conversation_lane_protocol::{
    SteerOutcome, Follow, Followed,
    ClientContent, ClientFrame, ClientFrameKind, EditOutcome, FrameError, Refusal,
    RemoveOutcome, SavedDelivery, SendMessage, ServerFrame, ShellStatus, TranscriptPatch, Understood, Version, decode_client_frame,
};
use jush_device_interface::RpcPort;
use jush_plugin_host::RunAsk;
use jush_plugin_interface::{RunAction, RunMessage};
use jush_shared_gates::{GateLease, Purpose};
use jush_shared_types::{Attribution, Block, BlockId, Labels, TurnId, UserContentBlock};
use jush_web_api_protocol::conversations::{ConversationFrame, ConversationMetadata, FirstMessageAnswer};
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::ids::{ConversationId, ProviderId};
use futures_util::future::LocalBoxFuture;

use super::attachment_facts::StreamedText;
use super::metadata_changes;
use super::failure_facts;
use crate::lane::Series;
use jush_core_sync::etag_of;
use crate::{Lane, LaneClose, LaneEnd, LaneMessage, LaneReader, Core};
use jush_core_device_access::remote_files::{RemoteFile, RemoteFileRefusal};
use jush_core_device_access::root_of;

/// The close code of a lane whose page fell a full outbox behind; the page
/// reconnects and adopts the running tree.
const LAGGED: u16 = 4001;

/// How a conversation lane ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ending {
    /// The page closed the lane, or it broke.
    Gone,
    /// The page sent a message that is not JSON.
    NotJson,
    /// The page fell a full outbox behind.
    Lagged,
    /// The backend is shutting down.
    Closing,
    /// The agent connection's outbox closed, so nothing more reaches the
    /// page; the lane goes without a close frame.
    Detached,
}

impl Ending {
    /// How the lane ends: with the close the backend sends, or without one.
    fn lane_end(self) -> LaneEnd {
        let close = |code, reason| LaneClose { code, reason };
        match self {
            Self::Gone => LaneEnd::Gone,
            Self::NotJson => LaneEnd::Close(close(close_code::INVALID, "not_json")),
            Self::Lagged => LaneEnd::Fail(close(LAGGED, "lagged")),
            Self::Closing => LaneEnd::Close(close(close_code::AWAY, "backend_closing")),
            Self::Detached => LaneEnd::Dropped("agent connection closed"),
        }
    }
}

/// What came of a frame handed over by [`Core::lane_frame`].
pub struct LaneAnswer {
    /// What the backend refused the frame with, before the session saw it;
    /// empty once it was delivered.
    pub refused: Vec<ServerFrame>,
    /// What the connection's outbox holds, the session's answer among it.
    pub sent: Vec<ServerFrame>,
}

/// What handling one frame came to.
enum Handled {
    /// The frame reached its session, or the backend refused it with these
    /// frames.
    Replies(Vec<ServerFrame>),
    /// An `open` reached the tree, which answers it with `opened`.
    Opened { replies: Vec<ServerFrame> },
    /// The backend refused an `open` with these frames, as a conversation
    /// with no model yet is: the lane answers `opened` after them, since
    /// the page still reads the conversation and follows its changes.
    OpenRefused { replies: Vec<ServerFrame> },
}

/// What the lane's reading half hands its writing half.
enum ToPage {
    /// The backend's own answers to a frame.
    Replies(Vec<ServerFrame>),
    /// What a frame changes of what the lane follows itself; `shown`, an
    /// `open`'s, hears once the page was sent what it lacked of it.
    Follows { own: OwnFollows, shown: Option<oneshot::Sender<()>> },
}

/// The conversation as the lane reads it for its page: each value the page
/// follows, and what is newer than the page holds.
struct Current {
    metadata: Option<ConversationMetadata>,
    /// The number of the conversation's latest attachment.
    last_attachment: u64,
    side: Vec<ConversationFrame>,
    uploaded: Vec<AttachmentRow>,
}

/// A read of the conversation for the page, under way.
struct Showing<'a> {
    read: LocalBoxFuture<'a, Option<Current>>,
    /// Who hears once the page was sent what the read found.
    shown: Option<oneshot::Sender<()>>,
}

/// What a frame changes of what the lane follows itself: the conversation's
/// metadata and its lists, which the agents' connection knows nothing of.
#[derive(Default)]
struct OwnFollows {
    /// The revision of the draft the page holds, when the frame is its `open`.
    opening: Option<u64>,
    /// Whether the page understands `metadata_changed`, when the frame is its
    /// `open`.
    changes: Option<bool>,
    follow: Vec<Follow>,
    unfollow: Vec<Followed>,
}

impl OwnFollows {
    /// Splits `frame` into what it changes of what the lane follows itself,
    /// and the frame the agents' connection takes: an `open` is both, and a
    /// frame that follows or ends following a value is one of them.
    fn split(frame: ClientFrame) -> (Option<Self>, Option<ClientFrame>) {
        match frame {
            ClientFrame::Open { draft, follows, understands } => {
                let (own, rest) = follows.into_iter().partition(|follow| is_own(&follow.value));
                let own = Self {
                    opening: Some(draft.unwrap_or(0)),
                    changes: Some(understands.contains(&Understood::MetadataChanged)),
                    follow: own,
                    unfollow: Vec::new(),
                };
                (Some(own), Some(ClientFrame::Open { draft, follows: rest, understands }))
            }
            ClientFrame::Follow(follow) if is_own(&follow.value) => {
                (Some(Self { follow: vec![follow], ..Self::default() }), None)
            }
            ClientFrame::Unfollow { value } if is_own(&value) => {
                (Some(Self { unfollow: vec![value], ..Self::default() }), None)
            }
            frame => (None, Some(frame)),
        }
    }
}

/// Whether the lane, or its side, follows `value` itself: the agents'
/// connection follows the agents and the transcripts.
fn is_own(value: &Followed) -> bool {
    !matches!(value, Followed::Agents | Followed::Transcript { .. })
}

/// What a lane follows of the conversation itself: its metadata, with the
/// entity tag the page holds of it, which it is told against. Metadata whose
/// tag differs is sent whole, with its tag, or as its changed fields.
#[derive(Default)]
struct Shown {
    /// None while the page does not follow it.
    metadata: Option<String>,
    /// The digests of the metadata at the tag `metadata`, once the lane knows
    /// it: it sent it, or the page's tag was the metadata's now. None for a
    /// page that takes only the whole metadata.
    metadata_digests: Option<metadata_changes::Digests>,
    /// Whether the page understands `metadata_changed`, which carries only the
    /// fields of the metadata that changed.
    understands_changes: bool,
    /// The number of the latest attachment the page holds, whose uploads since
    /// go to it with their descriptions; none before its open.
    attached_through: Option<u64>,
    /// Whether the page opened the lane or follows a value: until then,
    /// nothing is read for it.
    following: bool,
}

impl Shown {
    /// Applies `own`, whose values that are not the core's `side` follows.
    fn apply(&mut self, own: OwnFollows, side: &dyn LaneSide) {
        self.following = true;
        if let Some(draft) = own.opening {
            side.opened(draft);
        }
        if let Some(changes) = own.changes {
            self.understands_changes = changes;
        }
        let followed = own.follow.into_iter().map(|Follow { value, holds }| {
            let tag = match holds {
                jush_conversation_lane_protocol::Held::Tag { tag } => tag,
                // A version names no whole value: the page holds none of it.
                jush_conversation_lane_protocol::Held::Version { .. } => String::new(),
            };
            (value, Some(tag))
        });
        for (value, tag) in followed.chain(own.unfollow.into_iter().map(|value| (value, None))) {
            if value == Followed::Metadata {
                self.metadata_digests = None;
                self.metadata = tag;
            } else {
                side.follows(&value, tag);
            }
        }
    }
}

/// An `error` frame the backend answers a refused frame with.
fn refusal(code: ErrorCode, message: impl Into<String>) -> ServerFrame {
    ServerFrame::Error {
        message: message.into(),
        code: Some(code.to_string()),
        diagnostics: None,
        request_id: None,
    }
}

/// What whoever serves a conversation's lane adds to it and withholds from
/// it, for one page.
///
/// Jush's server keeps values of its own beside a conversation, such as its
/// draft, which its pages follow on the same lane, and takes no message for
/// an archived one (`crates/backend-user-shard/src/list/lane.rs`). A lane
/// whose side does neither is served whole, and holds nothing beside the
/// conversation ([`PlainLane`]).
pub trait LaneSide {
    /// Why the page may not send `frame`, asked before anything of it is
    /// done; none to take it.
    fn refuses<'a>(&'a self, _frame: &'a ClientFrame) -> LocalBoxFuture<'a, Option<(ErrorCode, String)>> {
        Box::pin(std::future::ready(None))
    }

    /// The page opened the lane, and holds the revision `draft` of the
    /// conversation's draft, 0 for none.
    fn opened(&self, _draft: u64) {}

    /// The page follows `value`, which the core has none of, and holds the
    /// one of the entity tag `tag`, empty for none; none ends the following.
    fn follows(&self, _value: &Followed, _tag: Option<String>) {}

    /// The frames that bring the page what it follows here and holds
    /// otherwise, asked as it opens or follows a value and at each mark of
    /// the conversation. A new subscription can cancel this read. Advance
    /// held versions only when returning the frames that carry them.
    fn changed(&self) -> LocalBoxFuture<'_, Vec<ConversationFrame>> {
        Box::pin(std::future::ready(Vec::new()))
    }

    /// The message saved for later as `id`, which the page sends as the turn
    /// `turn`, on its turn after the sends before it.
    fn saved<'a>(&'a self, _id: &'a str, _turn: &'a TurnId) -> LocalBoxFuture<'a, Result<SavedSend, String>> {
        Box::pin(std::future::ready(Ok(SavedSend::Gone { turn: None })))
    }
}

/// The side of a lane that is served whole, with nothing beside it.
pub struct PlainLane;

impl LaneSide for PlainLane {}

/// What a send of a message saved for later finds ([`LaneSide::saved`]).
pub enum SavedSend {
    /// The message, which `turn` takes off its list once the session took it.
    Listed { content: Vec<ClientContent>, turn: Box<dyn SavedTurn> },
    /// A send took it before as the same turn, which the session holds.
    Sent,
    /// Its list no longer holds it. `turn` holds its place among the list's
    /// sends, while the message goes as an edit changed it.
    Gone { turn: Option<Box<dyn SavedTurn>> },
}

/// One send's turn among the sends of a list of saved messages, which its
/// drop ends.
pub trait SavedTurn {
    /// The session took the message.
    fn taken(self: Box<Self>) -> LocalBoxFuture<'static, ()>;
}

impl Core {
    /// Serves a lane of `conversation` until either end closes it or the core
    /// closes, for the page `side` serves it to.
    ///
    /// - A frame the lane has handed to the agent is handled to its end, even
    ///   when the core closes meanwhile; until then, the outbox's frames keep
    ///   flowing to the page.
    /// - The lane ends with its connection, which ends with the session it
    ///   opened with.
    pub async fn serve_conversation_lane(
        self: Rc<Self>,
        conversation: ConversationRecord,
        mut page: Lane,
        mut stream: LaneReader,
        side: Rc<dyn LaneSide>,
    ) {
        // Counted before any wait, so the core's close waits for this
        // lane; one adopted as the close begins ends at once.
        let Some(_lane) = self.use_trees() else { return };
        let id = conversation.id;
        let watch = self
            .services()
            .sync
            .watch_conversation(self.user(), id.clone());
        let resolver = Rc::new(ConversationFiles {
            core: Rc::downgrade(&self),
            conversation: id.clone(),
        });
        let (connection, mut frames) = self.agent().connect(root_of(&id), resolver.clone());
        // One waits at most, so a page that sends without reading is read no
        // further than the replies it has not taken.
        let (to_page, mut from_reading) = mpsc::channel(1);
        let mut handling: Option<LocalBoxFuture<'_, bool>> = None;
        let mut shown = Shown::default();
        let mut streamed = StreamedText::default();
        let reading = async {
            loop {
                let text = match stream.next().await {
                    Some(LaneMessage::Text(text)) => text,
                    Some(LaneMessage::Binary(_)) => break Ending::NotJson,
                    None => break Ending::Gone,
                };
                let (core, id, connection, to_page, side) = (&self, &id, &connection, &to_page, &*side);
                let is_json = handling
                    .insert(Box::pin(async move { core.handle_message(id, connection, &text, to_page, side).await }))
                    .await;
                handling = None;
                if !is_json {
                    break Ending::NotJson;
                }
            }
        };
        let writing = async {
            let mut showing: Option<Showing<'_>> = None;
            loop {
                tokio::select! {
                    biased;
                    current = async { showing.as_mut().expect("the branch runs only while a read is under way").read.as_mut().await },
                        if showing.is_some() =>
                    {
                        let heard = showing.take().and_then(|showing| showing.shown);
                        if let Some(current) = current
                            && !send_current(&mut page, &mut shown, current).await
                        {
                            break Ending::Gone;
                        }
                        if let Some(heard) = heard {
                            // The reading half waits for it, unless the lane ends.
                            let _ = heard.send(());
                        }
                    }
                    Some(message) = from_reading.recv() => match message {
                        ToPage::Replies(replies) => {
                            for reply in replies {
                                if !self.send_frame(&id, &mut page, &mut streamed, reply).await {
                                    return Ending::Gone;
                                }
                            }
                        }
                        // The read takes the place of one under way, which it
                        // covers.
                        ToPage::Follows { own, shown: heard } => {
                            let opening = own.opening.is_some();
                            shown.apply(own, &*side);
                            showing = Some(Showing {
                                read: self.read_current(&id, &shown, opening, &*side),
                                shown: heard,
                            });
                        }
                    },
                    // The marks coalesce while a read is under way: the next
                    // read finds all that changed meanwhile.
                    () = watch.marked(), if showing.is_none() => {
                        watch.take();
                        showing = Some(Showing { read: self.read_current(&id, &shown, false, &*side), shown: None });
                    }
                    outgoing = frames.recv() => match outgoing {
                        Outgoing::Frames(step) => {
                            // Every step the outbox holds goes in one
                            // message, never a step in two: the page
                            // applies a message as one change.
                            let mut batch = step;
                            let mut after = None;
                            while let Some(next) = frames.try_recv() {
                                match next {
                                    Outgoing::Frames(step) => batch.extend(step),
                                    Outgoing::Lagged => {
                                        after = Some(Ending::Lagged);
                                        break;
                                    }
                                    Outgoing::Closed => {
                                        after = Some(Ending::Detached);
                                        break;
                                    }
                                }
                            }
                            if !self.send_frames(&id, &mut page, &mut streamed, batch).await {
                                break Ending::Gone;
                            }
                            if let Some(ending) = after {
                                break ending;
                            }
                        }
                        Outgoing::Lagged => break Ending::Lagged,
                        Outgoing::Closed => break Ending::Detached,
                    },
                }
            }
        };
        // The core's close ends both halves wherever they wait, a send to a
        // page that stopped reading included
        // (`crates/backend/src/backend.rs`).
        let ending = tokio::select! {
            biased;
            () = self.closed() => Ending::Closing,
            ending = reading => ending,
            ending = writing => ending,
        };
        // What the reading half still hands over is dropped, so a frame that
        // waits for the page to be shown a value waits no more.
        drop(from_reading);
        // A frame that reached the agent is handled to its end: its session
        // may be in the middle of taking it. What it replies goes nowhere.
        if let Some(handled) = handling.take() {
            handled.await;
        }
        page.end(stream, ending.lane_end());
        // Dropping the connection, last, detaches it from its tree, whose
        // turns go on.
    }

    /// Retry only the open, releasing the file and settings gates between
    /// attempts. Never retry the action that needed the tree.
    pub async fn restore_for_work(
        &self, conversation: &ConversationId, operation: &'static str,
    ) -> Result<(), String> {
        self.retry_handoff(operation, conversation, || async {
            match self.restore_tree(conversation).await {
                Err(error @ TreeRefusal::Database(_))
                | Err(error @ TreeRefusal::Agent(RestoreError::Read(StoreError::Failed(_))
                    | RestoreError::Continue(StoreError::Failed(_)))) => Err(error),
                result => Ok(result.map_err(|error| error.to_string())),
            }
        }).await.unwrap_or_else(|| Err("the backend is shutting down".to_owned()))
    }

    /// Restores the conversation's tree with no page attached, as an `open` does.
    ///
    /// It runs under the conversation's file gate and its settings order, with the
    /// model its record holds, and only when the backend would deliver an `open`.
    /// A tree that is live already is left as it is.
    pub(crate) async fn restore_tree(&self, conversation: &ConversationId) -> Result<(), TreeRefusal> {
        let slot = self.conversations().slot(conversation);
        let files = slot.file_gate().enter(Purpose::Demand).await;
        self.restore_tree_under_gate(conversation, files).await
    }

    /// Ensures `conversation`'s live tree is open and fully restored for an
    /// RPC command whose caller already holds a file-gate lease (such as a
    /// change watch).
    ///
    /// Waits for any open or restore in flight before answering so concurrent
    /// calls never read a half-restored tree. When no tree is open, spawns the
    /// restore on `tree_openers` so cancelling `port` never drops an open
    /// mid-flight after publication, and refuses instead of blocking when a
    /// reservation waits on the file gate.
    pub(crate) async fn ensure_tree_for_call(
        &self,
        conversation: &ConversationId,
        port: &RpcPort,
    ) -> Result<(), String> {
        let root = root_of(conversation);
        let ready = tokio::select! {
            tree = self.agent().ready_tree(&root) => tree,
            () = port.cancelled() => return Err("the command was stopped".to_owned()),
        };
        if ready.is_some() {
            return Ok(());
        }
        let opening = self.use_trees().ok_or("the backend is shutting down")?;
        let slot = self.conversations().slot(conversation);
        let Some(files) = slot.file_gate().try_enter(Purpose::Demand) else {
            return Err("the conversation is being closed".to_owned());
        };
        let (tx, rx) = oneshot::channel();
        let core = self.this();
        let conversation = conversation.clone();
        self.tasks().spawn_local(async move {
            let _opening = opening;
            let result = core.restore_tree_under_gate(&conversation, files).await;
            let _ = tx.send(result.map_err(|error| error.to_string()));
        });
        tokio::select! {
            restored = rx => restored.unwrap_or_else(|_| Err("the backend is shutting down".to_owned())),
            () = port.cancelled() => Err("the command was stopped".to_owned()),
        }
    }

    async fn restore_tree_under_gate(
        &self,
        conversation: &ConversationId,
        _files: GateLease,
    ) -> Result<(), TreeRefusal> {
        let slot = self.conversations().slot(conversation);
        let _settings = slot.settings.acquire().await;
        match self
            .prepare_frame(
                conversation,
                &ClientFrame::Open { draft: None, follows: Vec::new(), understands: Vec::new() },
            )
            .await?
        {
            Prepared::Deliver => {}
            Prepared::Refused(code, message) => return Err(TreeRefusal::Refused(code, message)),
        }
        self.agent().restore(&root_of(conversation)).await?;
        Ok(())
    }

    /// Restores the conversation's tree for a read that names its version,
    /// which a tree that is not live has only as the stored one: the version
    /// a page follows must be the live tree's own, or its first follow is
    /// stale. A conversation whose tree cannot open is read as it is stored.
    pub async fn restore_for_read(&self, conversation: &ConversationId) {
        if self.agent().tree(&root_of(conversation)).is_some() {
            return;
        }
        if let Err(reason) = self.restore_tree(conversation).await {
            tracing::debug!(event = "conversation.read_without_tree", %conversation, %reason, "a conversation is read without its tree");
        }
    }

    /// Admits the first message of a conversation just created, as the
    /// lane would: a connection of its own opens the conversation's session
    /// and hands it the `send` frame through the admission every `send`
    /// takes, then goes. The page opens its lane afterwards, and that
    /// opening carries the reply so far
    /// (`docs/decisions/0045-a-new-conversation-sends-with-its-creation.md`).
    ///
    /// A message already taken under its id is taken again without a second
    /// turn, as the session does for a repeated `send`.
    pub(crate) async fn admit_first_message(
        self: &Rc<Self>,
        conversation: &ConversationId,
        message: SendMessage,
    ) -> FirstMessageAnswer {
        // The open and the send together are one use of the tree. Neither
        // the page's later lane nor the HTTP caller owns that interval.
        let Some(_sending) = self.use_trees() else {
            return FirstMessageAnswer::Refused {
                refusal: Refusal::new(ErrorCode::BackendClosing, "The backend is shutting down"),
            };
        };
        let resolver = Rc::new(ConversationFiles {
            core: Rc::downgrade(self),
            conversation: conversation.clone(),
        });
        let (connection, mut frames) = self.agent().connect(root_of(conversation), resolver);
        let message_id = message.message_id.clone();
        let steps = [ClientFrame::Open { draft: None, follows: Vec::new(), understands: Vec::new() }, ClientFrame::Send(message)];
        for frame in steps {
            let sending = matches!(frame, ClientFrame::Send(_));
            let LaneAnswer { refused, sent } = self.lane_frame(conversation, &connection, &mut frames, frame).await;
            for reply in refused.into_iter().chain(sent) {
                match reply {
                    ServerFrame::Rejected { refusal, .. } => return FirstMessageAnswer::Refused { refusal },
                    ServerFrame::Error { message, code, .. } => {
                        let code = code.unwrap_or_else(|| ErrorCode::SendFailed.to_string());
                        return FirstMessageAnswer::Refused { refusal: Refusal::new(code, message) };
                    }
                    ServerFrame::SendResult { message_id: taken, .. } if sending && taken == message_id => {
                        return FirstMessageAnswer::Taken;
                    }
                    _ => {}
                }
            }
        }
        FirstMessageAnswer::Refused {
            refusal: Refusal::new(ErrorCode::SendFailed, "The session did not answer the message"),
        }
    }

    /// Hands `frame` to `connection` as a page's lane does, and answers what
    /// came of it. A connection that is no page's lane, a new conversation's
    /// first message or an ACP session's on the server, sends its frames by this.
    pub async fn lane_frame(
        &self,
        conversation: &ConversationId,
        connection: &jush_agent_server::Connection<super::CoreDevices>,
        frames: &mut jush_agent_server::FrameRx,
        frame: ClientFrame,
    ) -> LaneAnswer {
        let refused = match self.handle_frame(conversation, connection, frame, &PlainLane).await {
            Handled::Replies(replies) | Handled::Opened { replies } | Handled::OpenRefused { replies } => replies,
        };
        let mut sent = Vec::new();
        while let Some(Outgoing::Frames(step)) = frames.try_recv() {
            sent.extend(step);
        }
        LaneAnswer { refused, sent }
    }

    /// Whether the backend would deliver the user's Resume of the
    /// conversation; it refuses it, for example, when a plugin does.
    pub(crate) async fn resume_admitted(&self, conversation: &ConversationId) -> Result<bool, StorageError> {
        let prepared = self.prepare_frame(conversation, &ClientFrame::Resume {}).await?;
        Ok(matches!(prepared, Prepared::Deliver))
    }

    /// Decodes one message and hands the frame to the conversation's agent
    /// connection, unless the backend refuses it first.
    ///
    /// The backend refuses:
    ///
    /// - a frame that is not valid;
    /// - one the lane's side or a plugin refuses;
    /// - an `open` of a conversation without a model or whose provider the user
    ///   may not use;
    /// - a frame storage failed to prepare.
    ///
    /// A refused edit answers its `edit_result`, and a refused removal its
    /// `remove_result`.
    async fn handle_message(
        &self,
        conversation: &ConversationId,
        connection: &jush_agent_server::Connection<super::CoreDevices>,
        text: &str,
        to_page: &mpsc::Sender<ToPage>,
        side: &dyn LaneSide,
    ) -> bool {
        let frame = match decode_client_frame(text) {
            Ok(frame) => frame,
            Err(FrameError::NotJson(_)) => return false,
            Err(FrameError::Invalid(error)) => {
                let refused = refusal(ErrorCode::InvalidFrame, format!("Invalid client frame: {error}"));
                // The writing half is gone only as the lane ends, when
                // nothing reaches the page.
                let _ = to_page.send(ToPage::Replies(vec![refused])).await;
                return true;
            }
        };
        let (own, frame) = OwnFollows::split(frame);
        if let Some(own) = own {
            // An `open` is handled once the values the page follows were
            // compared with what it holds, and the attachments its open holds
            // were noted. A frame that only follows holds back none after it.
            let (shown, heard) = frame.is_some().then(oneshot::channel).unzip();
            if to_page.send(ToPage::Follows { own, shown }).await.is_err() {
                return true;
            }
            if let Some(heard) = heard
                && heard.await.is_err()
            {
                return true;
            }
        }
        let Some(frame) = frame else {
            return true;
        };
        let replies = match self.handle_frame(conversation, connection, frame, side).await {
            Handled::Replies(replies) | Handled::Opened { replies } => replies,
            Handled::OpenRefused { mut replies } => {
                replies.push(ServerFrame::Opened { confirms_stops: false });
                replies
            }
        };
        if !replies.is_empty() {
            let _ = to_page.send(ToPage::Replies(replies)).await;
        }
        true
    }

    /// Handles `frame` to its end: an `open` once the page was shown the
    /// conversation (`Handled::Opening`), any other at once.
    async fn handle_frame(
        &self,
        conversation: &ConversationId,
        connection: &jush_agent_server::Connection<super::CoreDevices>,
        frame: ClientFrame,
        side: &dyn LaneSide,
    ) -> Handled {
        let started = std::time::Instant::now();
        if let Some((code, message)) = side.refuses(&frame).await {
            return self.refused(connection, frame.kind(), frame, code, message).await;
        }
        // A message saved for later goes as the frame the composer would send, as
        // the turn the page named, one at a time. It leaves the list once the
        // session takes it, and stays when the session refuses it.
        //
        // One a send already took as that turn answers as that send did: the
        // session holds it, so nothing is sent again. An edited one another
        // page deleted or sent meanwhile goes as the user changed it, with
        // nothing to take off the list.
        let (frame, saved, from_list, _sending) = match frame {
            ClientFrame::SendSaved { id, turn_id, delivery, content } => match side.saved(&id, &turn_id).await {
                Ok(SavedSend::Listed { content: listed, turn }) => {
                    (saved_frame(content.unwrap_or(listed), turn_id, delivery), Some(turn), true, None)
                }
                Ok(SavedSend::Sent) => {
                    let at = self.agent().tree(&root_of(conversation)).map(|tree| tree.agents_version());
                    return Handled::Replies(sent_again(turn_id, delivery, at));
                }
                Ok(SavedSend::Gone { turn }) => match content {
                    Some(content) => (saved_frame(content, turn_id, delivery), None, true, turn),
                    None => return Handled::Replies(vec![saved_gone(turn_id)]),
                },
                Err(error) => return Handled::Replies(vec![send_failed(turn_id, error)]),
            },
            frame => (frame, None, false, None),
        };
        // The frame is handled under the conversation's file gate, which a
        // transition holding the conversation makes it wait for, never refuse
        // (`crates/backend-cloud/src/uses.rs`). Its uploads go to no device
        // (`crates/core-device-access/src/uploads.rs`).
        let files = self
            .conversations()
            .slot(conversation)
            .file_gate()
            .enter(Purpose::Demand)
            .await;
        let files_pending_ms = millis(started.elapsed());
        // An open takes its turn among the changes of the model settings: the
        // tree opens with the selection the record holds, never with one a
        // change is about to replace. A delivered open keeps both gates until
        // the tree took it.
        let settings = match &frame {
            ClientFrame::Open { .. } => Some(
                self.conversations()
                    .slot(conversation)
                    .settings
                    .acquire()
                    .await,
            ),
            _ => None,
        };
        // A refusal names the command the page sent: a saved message's is
        // its `send_saved`'s, whatever frame it became.
        let command = if from_list { ClientFrameKind::SendSaved } else { frame.kind() };
        let sent = sent_facts(&frame);
        let opening = matches!(frame, ClientFrame::Open { .. });
        let handled = match self.prepare_frame(conversation, &frame).await {
            Ok(Prepared::Deliver) => {
                if opening {
                    connection.handle_as(frame, command).await;
                    drop((files, settings));
                    return Handled::Opened { replies: Vec::new() };
                }
                let taken = connection.handle_as(frame, command).await;
                // Input sent again, which the session took before, is no new
                // message; a message saved for later leaves the list however
                // the session holds it.
                let now = taken == Taken::Now;
                if let (true, Some((message, attachments))) = (now, sent) {
                    // The plugins' directories reach the devices it may use
                    // while the model reads the message.
                    self.device_core().check_installed_everywhere();
                    tracing::info!(
                        event = "message.accepted",
                        %conversation,
                        user = %self.user(),
                        turn = message.as_str(),
                        kind = kind_name(command),
                        attachments,
                        files_pending_ms,
                        ms_to_accept = millis(started.elapsed()),
                        "a message was taken by its conversation"
                    );
                }
                if let (true, Some(saved)) = (taken != Taken::No, saved) {
                    saved.taken().await;
                }
                Handled::Replies(Vec::new())
            }
            Ok(Prepared::Refused(code, message)) => self.refused(connection, command, frame, code, message).await,
            Err(error) => {
                tracing::error!(event = "frame.prepare_failed", %conversation, frame_kind = kind_name(command), error = &error as &dyn std::error::Error, "a frame was not prepared");
                // A send's failure inside the backend is told as one, with
                // the request ID beside it.
                let code = match command {
                    ClientFrameKind::Send | ClientFrameKind::SendSaved => ErrorCode::SendFailed,
                    _ => ErrorCode::FrameDeliveryFailed,
                };
                self.refused(connection, command, frame, code, error.to_string()).await
            }
        };
        handled
    }

    /// The answer to `frame`, which the page sent as `command` and which is
    /// refused with `code` and `message`.
    async fn refused(
        &self,
        connection: &jush_agent_server::Connection<super::CoreDevices>,
        command: ClientFrameKind,
        frame: ClientFrame,
        code: ErrorCode,
        message: String,
    ) -> Handled {
        // A conversation whose tree cannot open, as one with no model yet, is
        // still shown, and follows its changes. The tree does not take the
        // open, so the connection follows what the page follows of it by
        // frames of their own: what it holds of a tree that is not live is
        // stale.
        if let ClientFrame::Open { follows, .. } = &frame {
            for follow in follows.clone() {
                connection.handle(ClientFrame::Follow(follow)).await;
            }
            return Handled::OpenRefused { replies: vec![refused_frame(frame, command, code, message)] };
        }
        Handled::Replies(vec![refused_frame(frame, command, code, message)])
    }

    /// What the backend does before the agent sees `frame`:
    ///
    /// - An `open` needs the model the conversation's record holds, of a provider
    ///   of the user's scope.
    /// - The plugins that decide on it let what the frame starts start.
    /// - A `send` is activity in the conversation.
    async fn prepare_frame(
        &self,
        conversation: &ConversationId,
        frame: &ClientFrame,
    ) -> Result<Prepared, StorageError> {
        let services = self.services();
        let record = self.store().conversation(conversation.clone()).await?;
        let Some(record) = record else {
            return Ok(Prepared::Refused(
                ErrorCode::ConversationNotFound,
                "No such conversation".into(),
            ));
        };
        let starts = match frame {
            ClientFrame::Regenerate { request } => {
                Some(self.answered_again(&record.id, request.target_block_id.clone()).await?)
            }
            frame => started_by(frame),
        };
        if let Some((action, message, attribution)) = starts {
            let asked = RunAsk { conversation: record.id.clone(), action, agent: None, message, attribution };
            if let Err(reason) = self.plugins().before_run(asked).await {
                return Ok(Prepared::Refused(ErrorCode::RunRefused, reason));
            }
            self.hold_again(&record).await?;
        } else if matches!(frame, ClientFrame::SteerNow { .. } | ClientFrame::SendQueuedMessage { .. }) {
            // The message it sends was asked about as it came.
            self.hold_again(&record).await?;
        }
        match frame {
            ClientFrame::Open { .. } => {
                let Some(model) = &record.model else {
                    return Ok(Prepared::Refused(
                        ErrorCode::ModelNotSelected,
                        "Choose a model for the conversation before opening it".into(),
                    ));
                };
                let visible = match ProviderId::try_from(model.provider_id.as_str()) {
                    Ok(provider) => services
                        .vault
                        .visible(self.user(), &provider)
                        .await?
                        .is_some(),
                    Err(_) => false,
                };
                if !visible {
                    return Ok(Prepared::Refused(
                        ErrorCode::ProviderNotFound,
                        "No such provider".into(),
                    ));
                }
            }
            ClientFrame::Send(_) => {
                self.store().touch_conversation(record.id.clone())
                    .await?;
                self.mark(Part::Conversation(record.id));
            }
            _ => {}
        }
        Ok(Prepared::Deliver)
    }

    /// What a Regenerate of the answer to the message `target` starts: that
    /// message again, with its labels and its assignment.
    async fn answered_again(&self, conversation: &ConversationId, target: BlockId) -> Result<Starts, StorageError> {
        let transcript = Transcript::Agent(root_of(conversation));
        let read = self
            .store()
            .databases()
            .read(conversation, move |connection| tree::read_block(connection, &transcript, &target))
            .await?;
        let (content, sent_by, attribution) = match read {
            Some(BlockRead::Block(Block::User(user))) => (
                user.content,
                user.sent_by.map(|sent_by| sent_by.plugin),
                Attribution { labels: user.labels, assignment_id: user.assignment_id },
            ),
            Some(BlockRead::Block(Block::Steer(steer))) => (
                steer.content,
                steer.sent_by.map(|sent_by| sent_by.plugin),
                Attribution { labels: steer.labels, assignment_id: steer.assignment_id },
            ),
            // The session refuses it.
            _ => return Ok((RunAction::Message, None, Attribution::default())),
        };
        let texts = content.iter().filter_map(|part| match part {
            UserContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        });
        let message = RunMessage { text: joined(texts), sent_by };
        Ok((RunAction::Message, Some(message), attribution))
    }

    /// Has the devices of the conversation `record` hold what its work leaves
    /// on them again, when it was released.
    pub(crate) async fn hold_again(&self, record: &ConversationRecord) -> Result<(), StorageError> {
        if record.released {
            self.store().change_conversation(record.id.clone(), RecordChange::Released(false)).await?;
        }
        Ok(())
    }

    /// Sends one server frame, presented as the page receives it; false when
    /// the lane is gone.
    async fn send_frame(&self, conversation: &ConversationId, page: &mut Lane, streamed: &mut StreamedText, frame: ServerFrame) -> bool {
        self.send_frames(conversation, page, streamed, vec![frame]).await
    }

    /// Sends `frames` as one message: a frame alone as itself, several as
    /// a JSON array of them in order, which the page applies as one change. Every `error`
    /// and `rejected` frame carries the request ID of the lane's open, and every
    /// refused send of `conversation` is logged.
    async fn send_frames(
        &self,
        conversation: &ConversationId,
        page: &mut Lane,
        streamed: &mut StreamedText,
        frames: Vec<ServerFrame>,
    ) -> bool {
        // Opening a follow can carry all the updates the page missed in
        // the same batch as the acknowledgement.
        let compressible = frames.iter().all(|frame| matches!(frame,
            ServerFrame::Opened { .. } | ServerFrame::Stale { .. } | ServerFrame::Rebased { .. }
            | ServerFrame::TranscriptPatch { .. } | ServerFrame::Agent { .. } | ServerFrame::Agents { .. }
            | ServerFrame::CacheChart { .. } | ServerFrame::RequestOutput { .. }
            | ServerFrame::ShellOutput { .. } | ServerFrame::ShellProgress { .. }
            | ServerFrame::SendResult { .. }
        ));
        let single = frames.len() == 1;
        let mut series = None;
        let mut texts = Vec::with_capacity(frames.len());
        for frame in frames {
            let mut frame = self.present(conversation, streamed, frame).await;
            if single {
                series = output_series(&frame);
            }
            if let ServerFrame::Error { request_id, .. } | ServerFrame::Rejected { request_id, .. } = &mut frame {
                *request_id = Some(page.request().clone());
            }
            if let ServerFrame::Rejected {
                command: command @ (ClientFrameKind::Send | ClientFrameKind::SendSaved),
                refusal,
                ..
            } = &frame
            {
                // The backend decides a send failed, and says so here, under
                // the lane's request ID.
                tracing::warn!(
                    event = "message.refused",
                    %conversation,
                    user = %self.user(),
                    frame_kind = kind_name(*command),
                    code = %refusal.code,
                    cause = %refusal.reason,
                    "a send was refused"
                );
            }
            let Some(text) = serialize(frame).await else {
                return false;
            };
            texts.push(text);
        }
        let text = if texts.len() == 1 {
            texts.remove(0)
        } else {
            format!("[{}]", texts.join(","))
        };
        if compressible {
            page.send_compressible(text, series).await.is_ok()
        } else {
            page.send(text).await.is_ok()
        }
    }

    /// A server frame as the page receives it: a transcript frame carries
    /// the failure facts of the error blocks it brings, and the attachments
    /// and the reply blocks its blocks and its appended text name.
    /// Its blocks hold their media by reference already (§ Media by
    /// reference).
    async fn present(&self, conversation: &ConversationId, streamed: &mut StreamedText, frame: ServerFrame) -> ServerFrame {
        let services = self.services();
        let provider_registry = &services.provider_registry;
        match frame {
            ServerFrame::TranscriptPatch {
                node, patches, version, ..
            } => {
                let added = blocks_added(&patches);
                let failures = failure_facts(&services.vault, provider_registry, &added).await;
                let (attachments, reply_blocks) = streamed
                    .named(&self.store().databases(), self.plugins(), conversation, &node, &patches)
                    .await;
                let attachments = attachments.unwrap_or_else(|error| {
                    tracing::warn!(
                        event = "frame_attachments.read_failed",
                        %conversation,
                        error = &error as &dyn std::error::Error,
                        "the attachments a transcript frame names were not read"
                    );
                    Vec::new()
                });
                ServerFrame::TranscriptPatch {
                    node,
                    patches,
                    version,
                    failures,
                    attachments,
                    reply_blocks,
                }
            }
            other => other,
        }
    }

    /// Read without blocking the agent's outbox. Only the writing half
    /// advances the tags held by this page.
    fn read_current<'a>(
        &'a self,
        conversation: &'a ConversationId,
        shown: &Shown,
        opening: bool,
        side: &'a dyn LaneSide,
    ) -> LocalBoxFuture<'a, Option<Current>> {
        let follows = shown.following;
        let metadata = shown.metadata.is_some();
        let attached = shown.attached_through.filter(|_| !opening);
        let read = async move {
            let Some(record) = self.store().conversation(conversation.clone()).await? else { return Ok(None) };
            let (metadata, last_attachment) = if metadata {
                let metadata = self.conversation_metadata(record).await?;
                let last = metadata.last_attachment;
                (Some(metadata), last)
            } else {
                (None, self.summary_facts(conversation).await.last_attachment)
            };
            let uploaded = match attached {
                Some(held) if last_attachment > held => self.store().databases()
                    .read(conversation, move |connection| uploaded_after(connection, held))
                    .await?
                    .unwrap_or_default(),
                _ => Vec::new(),
            };
            let side = side.changed().await;
            Ok::<_, StorageError>(Some(Current { metadata, last_attachment, side, uploaded }))
        };
        Box::pin(async move {
            if !follows { return None }
            read.await.unwrap_or_else(|error| {
                tracing::warn!(
                    event = "conversation_view.read_failed",
                    %conversation,
                    error = &error as &dyn std::error::Error,
                    "what a page shows of a conversation was not read"
                );
                None
            })
        })
    }
}

/// Sends the page what of `current` differs from what it holds, `shown`, in
/// one message: the metadata and each list with their entity tags, the draft
/// and the attachments; false when the lane is gone.
async fn send_current(page: &mut Lane, shown: &mut Shown, current: Current) -> bool {
    let Current { metadata, last_attachment, side, uploaded } = current;
    let mut frames = Vec::new();
    shown.attached_through = Some(last_attachment);
    if let (Some(held), Some(metadata)) = (&mut shown.metadata, metadata) {
        let etag = etag_of(&metadata);
        // The digests of a metadata the page holds already are kept; a
        // page that takes only the whole metadata needs none.
        let unknown = *held != etag || shown.metadata_digests.is_none();
        let now = (shown.understands_changes && unknown).then(|| {
            let serde_json::Value::Object(fields) =
                serde_json::to_value(&metadata).expect("the metadata serializes to JSON")
            else {
                unreachable!("the metadata serializes to a JSON object");
            };
            let digests = metadata_changes::Digests::of(&fields);
            (fields, digests)
        });
        if *held != etag {
            let changes = match (&shown.metadata_digests, &now) {
                (Some(before), Some((fields, digests))) => before.changes(digests, fields),
                _ => None,
            };
            let base = std::mem::replace(held, etag.clone());
            frames.push(match changes {
                Some(fields) => ConversationFrame::MetadataChanged { base, etag, fields },
                None => ConversationFrame::Conversation {
                    metadata: Box::new(metadata),
                    etag,
                },
            });
        }
        if let Some((_, digests)) = now {
            shown.metadata_digests = Some(digests);
        }
    }
    frames.extend(side);
    if !uploaded.is_empty() {
        frames.push(ConversationFrame::Attachments {
            attachments: uploaded.into_iter().map(|row| row.description()).collect(),
        });
    }
    if frames.is_empty() {
        return true;
    }
    // The frames' types serialize as JSON objects, which serde_json
    // never refuses.
    let text = serde_json::to_string(&frames).expect("a conversation frame serializes to JSON");
    page.send(text).await.is_ok()
}

/// What the backend decided about a frame before the agent sees it.
enum Prepared {
    Deliver,
    Refused(ErrorCode, String),
}

/// The answer to a frame the backend refused:
///
/// - an edit's or a Regenerate's `edit_result`;
/// - a removal's `remove_result` `gone_on`, since it reached no session to hold
///   what it names;
/// - a send's `rejected` as the page's `command`;
/// - a saved message's whichever frame it became;
/// - a steer's `steer_result`;
/// - an `error` frame for any other.
fn refused_frame(frame: ClientFrame, command: ClientFrameKind, code: ErrorCode, message: String) -> ServerFrame {
    if matches!(command, ClientFrameKind::Send | ClientFrameKind::SendSaved) {
        // A send is refused as itself, so the page marks its message not
        // delivered with the cause.
        let sent = match frame {
            ClientFrame::Send(send) => Some(send.message_id),
            ClientFrame::SendSaved { turn_id, .. } => Some(turn_id),
            ClientFrame::Steer { steer_id, .. } => TurnId::try_from(steer_id.into_string()).ok(),
            _ => None,
        };
        return ServerFrame::Rejected {
            command,
            refusal: Refusal::new(code, message),
            message_id: sent,
            request_id: None,
        };
    }
    match frame {
        ClientFrame::Steer { steer_id, .. } => ServerFrame::SteerResult {
            steer_id,
            outcome: SteerOutcome::Rejected {
                refusal: Refusal::new(code, message),
            },
        },
        ClientFrame::EditAndSend { request } => ServerFrame::EditResult {
            operation_id: request.operation_id,
            outcome: EditOutcome::Rejected {
                refusal: Refusal::new(code, message),
            },
        },
        ClientFrame::Regenerate { request } => ServerFrame::EditResult {
            operation_id: request.operation_id,
            outcome: EditOutcome::Rejected {
                refusal: Refusal::new(code, message),
            },
        },
        ClientFrame::CancelPendingSteer { steer_id } => ServerFrame::RemoveResult {
            id: steer_id.into_string(),
            outcome: RemoveOutcome::GoneOn,
            at: None,
        },
        ClientFrame::DequeueMessage { message_id } => ServerFrame::RemoveResult {
            id: message_id.into_string(),
            outcome: RemoveOutcome::GoneOn,
            at: None,
        },
        _ => refusal(code, message),
    }
}

/// The answer to a `send_saved` as `turn` whose message the list no longer
/// holds.
fn saved_gone(turn: TurnId) -> ServerFrame {
    ServerFrame::Rejected {
        command: ClientFrameKind::SendSaved,
        refusal: Refusal::new(ErrorCode::SavedNotFound, "No such message saved for later"),
        message_id: Some(turn),
        request_id: None,
    }
}

/// Why a conversation's tree did not open without a page.
#[derive(Debug, thiserror::Error)]
pub enum TreeRefusal {
    /// The conversation refuses an open as it refuses a page's: it is gone,
    /// or its model or provider is.
    #[error("{0}: {1}")]
    Refused(ErrorCode, String),
    #[error(transparent)]
    Database(#[from] StorageError),
    #[error(transparent)]
    Agent(#[from] RestoreError),
}

impl From<TreeRefusal> for String {
    fn from(refusal: TreeRefusal) -> Self {
        refusal.to_string()
    }
}

/// The answer to a `send_saved` as `turn` the backend failed on inside, such
/// as a storage failure of the list, which has no cause of its own for the
/// user.
fn send_failed(turn: TurnId, message: String) -> ServerFrame {
    ServerFrame::Rejected {
        command: ClientFrameKind::SendSaved,
        refusal: Refusal::new(ErrorCode::SendFailed, message),
        message_id: Some(turn),
        request_id: None,
    }
}

/// The refusal of a message whose files on devices cannot be referenced:
/// each cause the user can act on as its own code, a storage failure as a
/// failure inside the backend.
fn remote_file_refused(refusal: RemoteFileRefusal) -> ContentError {
    let code = match &refusal {
        RemoteFileRefusal::NotAccessible => ErrorCode::DeviceNotFound,
        RemoteFileRefusal::Offline(_) => ErrorCode::DeviceOffline,
        RemoteFileRefusal::Unquotable => ErrorCode::PathUnquotable,
        RemoteFileRefusal::Storage(_) => ErrorCode::SendFailed,
    };
    ContentError {
        message: refusal.to_string(),
        code: Some(code.to_string()),
    }
}

/// What a send of a saved message a send already took as `turn` answers: the
/// session holds the turn, whose frames went out with the first send and
/// come with every opening, so the message or the steer is answered as taken
/// at `at`, the agents' version now, which shows it.
fn sent_again(turn: TurnId, delivery: SavedDelivery, at: Option<Version>) -> Vec<ServerFrame> {
    match delivery {
        SavedDelivery::Message | SavedDelivery::Queue => vec![ServerFrame::SendResult { message_id: turn, at }],
        SavedDelivery::Steer => vec![ServerFrame::SteerResult {
            steer_id: BlockId::try_from(turn.into_string()).expect("a turn id is not empty"),
            outcome: SteerOutcome::Accepted { at },
        }],
    }
}

/// What a frame starts in a conversation, with the message that starts it and
/// what that message was given.
type Starts = (RunAction, Option<RunMessage>, Attribution);

/// What `frame` starts, by what it carries; none for a frame that starts
/// nothing the plugins are asked about.
fn started_by(frame: &ClientFrame) -> Option<Starts> {
    let said = |content: &[ClientContent]| {
        Some(RunMessage {
            text: text_of(content),
            sent_by: None,
        })
    };
    Some(match frame {
        ClientFrame::Send(SendMessage { content, labels, assignment_id, .. })
        | ClientFrame::Steer { content, labels, assignment_id, .. } => (
            RunAction::Message,
            said(content),
            Attribution { labels: labels.clone(), assignment_id: assignment_id.clone() },
        ),
        ClientFrame::EditAndSend { request } => (RunAction::Message, said(&request.content), Attribution::default()),
        ClientFrame::Resume {} => (RunAction::Resume, None, Attribution::default()),
        ClientFrame::Retry {} => (RunAction::Retry, None, Attribution::default()),
        ClientFrame::Compact { .. } => (RunAction::Compact, None, Attribution::default()),
        ClientFrame::Open { .. }
        | ClientFrame::Follow(_)
        | ClientFrame::Unfollow { .. }
        | ClientFrame::SwitchVersion { .. }
        // It became the frame of its message.
        | ClientFrame::SendSaved { .. }
        // A Regenerate's message is read from the transcript
        // (`Core::answered_again`); the others' was asked about as it came.
        | ClientFrame::Regenerate { .. }
        | ClientFrame::SteerNow { .. }
        | ClientFrame::SendQueuedMessage { .. }
        | ClientFrame::CancelPendingSteer { .. }
        | ClientFrame::DequeueMessage { .. }
        | ClientFrame::ClearMessageQueue {}
        | ClientFrame::Abort { .. }
        | ClientFrame::AbortSubagents {}
        | ClientFrame::AbortSubagent { .. }
        | ClientFrame::Clear {}
        | ClientFrame::ShellAbort { .. }
        | ClientFrame::Close {} => return None,
    })
}

/// The words of a message's content, its texts as they stand in it.
pub(super) fn text_of(content: &[ClientContent]) -> String {
    joined(content.iter().filter_map(|part| match part {
        ClientContent::Text { text } => Some(text.as_str()),
        _ => None,
    }))
}

fn joined<'a>(texts: impl Iterator<Item = &'a str>) -> String {
    texts.collect::<Vec<_>>().join("\n\n")
}

/// The frame the composer would send for a saved message's `content`: a
/// message, which waits in the queue while a turn runs, or a steer. The frame
/// carries `turn`, the page's id for the send, as the turn's or the steer's.
fn saved_frame(content: Vec<ClientContent>, turn: TurnId, delivery: SavedDelivery) -> ClientFrame {
    match delivery {
        SavedDelivery::Message | SavedDelivery::Queue => ClientFrame::Send(SendMessage {
            message_id: turn,
            content,
            comments: Vec::new(),
            labels: Labels::new(),
            assignment_id: None,
        }),
        SavedDelivery::Steer => ClientFrame::Steer {
            comments: Vec::new(),
            steer_id: BlockId::try_from(turn.into_string()).expect("a turn id is not empty"),
            content,
            labels: Labels::new(),
            assignment_id: None,
        },
    }
}

/// The whole blocks `patches` put into a transcript.
fn blocks_added(patches: &[TranscriptPatch]) -> Vec<Block> {
    patches
        .iter()
        .flat_map(|patch| match patch {
            TranscriptPatch::Add { value, .. } | TranscriptPatch::ReplaceBlock { value, .. } => {
                vec![value.clone()]
            }
            TranscriptPatch::AppendText { .. } | TranscriptPatch::Truncate { .. } => Vec::new(),
        })
        .collect()
}

/// Only an append by itself or progress of one command may be a dictionary.
/// In particular, the attachment and plugin facts added when presenting an
/// append aren't part of the stream of words.
fn output_series(frame: &ServerFrame) -> Option<Series> {
    match frame {
        ServerFrame::TranscriptPatch { node, patches, version, attachments, reply_blocks, failures: None }
            if attachments.is_empty() && reply_blocks.is_empty() =>
        {
            let [TranscriptPatch::AppendText { index, .. }] = patches.as_slice() else {
                return None;
            };
            Some(Series::Block(node.clone(), *index, version.clone()))
        }
        ServerFrame::ShellProgress { node, status } => {
            let ShellStatus::Running { command, .. } = status.as_ref() else {
                return None;
            };
            Some(Series::Command(node.clone(), command.command_id.clone()))
        }
        _ => None,
    }
}

/// A frame's JSON text. A frame that may carry many blocks, a rewrite's
/// patches, is serialized on the blocking pool, since a long one
/// would hold the core's thread; none when that pool is gone with its
/// runtime, which is shutting down.
async fn serialize(frame: ServerFrame) -> Option<String> {
    let whole = match &frame {
        ServerFrame::TranscriptPatch { patches, .. } => patches
            .iter()
            .any(|patch| matches!(patch, TranscriptPatch::Truncate { .. })),
        _ => false,
    };
    if !whole {
        return Some(to_text(&frame));
    }
    tokio::task::spawn_blocking(move || to_text(&frame))
        .await
        .ok()
}

fn to_text(frame: &ServerFrame) -> String {
    // A frame's types serialize their fields as JSON strings, numbers, arrays
    // and objects with string keys, which serde_json never refuses.
    serde_json::to_string(frame).expect("a server frame serializes to JSON")
}

/// The files of a frame's content: an upload becomes its blocks under the
/// conversation's next attachment number, and a remote file becomes its
/// reference once its device may be read.
///
/// The uploads are numbered first, in the order of the content, so a frame whose
/// upload cannot be read grants no remote file.
///
/// A send writes nothing to the device: most files are only for the model to read,
/// which it does from the blob, so a device that is slow to reach, offline or
/// stopped never holds a message. A command that needs the file fetches it
/// with `jush attachment download`.
pub struct ConversationFiles {
    /// Weak: the core owns the agent server that holds this resolver.
    core: Weak<Core>,
    conversation: ConversationId,
}

impl ConversationFiles {
    /// The resolver of the files of `core`'s conversation `conversation`.
    pub fn of(core: &Rc<Core>, conversation: ConversationId) -> Self {
        Self {
            core: Rc::downgrade(core),
            conversation,
        }
    }
}

impl ContentResolver for ConversationFiles {
    fn resolve<'a>(
        &'a self,
        files: Vec<FileReference>,
    ) -> LocalBoxFuture<'a, Result<ResolvedFiles, ContentError>> {
        Box::pin(async move {
            // A failure inside the backend has no cause of its own for the
            // user; it is shown with the lane's request ID.
            let refused = |message: String| ContentError {
                message,
                code: Some(ErrorCode::SendFailed.to_string()),
            };
            let core = self.core.upgrade().ok_or_else(|| ContentError {
                message: "The backend is shutting down".into(),
                code: Some(ErrorCode::BackendClosing.to_string()),
            })?;
            // Each file's blocks by its place, the remote files' once they
            // are granted together, and the bytes of the uploads' media.
            let mut uploads = Vec::new();
            let mut remote = Vec::new();
            for file in &files {
                match file {
                    FileReference::Upload { r#ref, file_name } => uploads.push((r#ref, file_name)),
                    FileReference::RemoteFile { device_id, path } => remote.push(RemoteFile {
                        device: device_id.clone(),
                        path: path.clone(),
                    }),
                }
            }
            let mut written = Vec::new().into_iter();
            if !uploads.is_empty() {
                // One at a time, so the numbers follow the content's order.
                let device_core = core.device_core();
                let tree = core.agent().tree(&root_of(&self.conversation));
                let webp = tree.is_some_and(|tree| tree.root().session().reads_webp());
                let mut writes = Vec::with_capacity(uploads.len());
                for (reference, file_name) in uploads {
                    writes.push(
                        device_core
                            .resolve_upload(&self.conversation, reference, file_name, webp)
                            .await
                            .map_err(refused)?,
                    );
                }
                written = writes.into_iter();
            }
            let mut media = HeldMedia::default();
            let mut resolved: Vec<Option<Vec<UserContentBlock>>> = Vec::with_capacity(files.len());
            for file in &files {
                match file {
                    FileReference::Upload { .. } => {
                        let (blocks, held) = written.next().expect("one answer per upload");
                        resolved.push(Some(blocks));
                        media.absorb(held);
                    }
                    FileReference::RemoteFile { .. } => resolved.push(None),
                }
            }
            let mut references = if remote.is_empty() {
                Vec::new().into_iter()
            } else {
                let device_shell = core.services().plugins.current().has_command(&["device", "shell"]);
                core
                    .device_core()
                    .reference_remote_files(&self.conversation, &remote, device_shell)
                    .await
                    .map_err(remote_file_refused)?
                    .into_iter()
            };
            let blocks = resolved
                .into_iter()
                .map(|blocks| blocks.unwrap_or_else(|| references.next().into_iter().collect()))
                .collect();
            Ok(ResolvedFiles { blocks, media })
        })
    }
}

/// A duration as the integer `_ms` fields of the log hold it.
fn millis(duration: std::time::Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// A frame's kind as the protocol names it, such as `send` or `steer`.
fn kind_name(kind: ClientFrameKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|name| name.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// The message a frame sends and how many files it names, for a frame that
/// sends one.
fn sent_facts(frame: &ClientFrame) -> Option<(String, usize)> {
    let (message, content) = match frame {
        ClientFrame::Send(send) => (send.message_id.to_string(), &send.content),
        ClientFrame::Steer { steer_id, content, .. } => (steer_id.to_string(), content),
        _ => return None,
    };
    let files = content
        .iter()
        .filter(|part| !matches!(part, ClientContent::Text { .. }))
        .count();
    Some((message, files))
}
