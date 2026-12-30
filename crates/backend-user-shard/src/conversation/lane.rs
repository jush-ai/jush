//! The conversation lane: a conversation's lane of the page connection, which
//! the user's shard serves once it opened.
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
//! - `conversation_archived`: the frame was sent while the conversation is
//!   archived.
//! - `model_not_selected`: an `open` of a conversation that has no model yet.
//! - `provider_not_found`: an `open` of a conversation whose provider the user
//!   may no longer use.
//! - `frame_delivery_failed`: storage failed to prepare the frame.
//!
//! A message that is not JSON closes the lane.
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
//! Beside the agents' frames, the lane sends what the backend keeps of the
//! conversation itself (`ConversationFrame`) as it changes, never as the
//! answer to an `open`: its metadata, whole, or, to a page that holds it and
//! understands `metadata_changed`, as the fields that changed
//! (`metadata_changes`); its saved messages, its workflows and its shares,
//! each whole, with the entity tag of its route's answer; its
//! draft when newer than the revision the page last held; and the description
//! of an attachment an agent uploaded since the page's `open`, as a reply may
//! name it before it exists. The page reads each by its route, then follows it
//! by the `open` and `follow` frames, naming the tag it holds; the lane
//! reads the value and sends it when its tag differs, and at each change.
//! A value the page does not follow is not sent. Only a lane of the
//! conversation hears of them; the sidebar's channel sends the conversation's
//! entry alone.
//!
//! # A conversation's first message
//!
//! The request that creates a conversation may carry its first message
//! (`admit_first_message`). A connection of its own then takes the frames a
//! page's lane would send, an `open` and the `send`, through the same
//! handling, so the message is admitted as any `send` is: its title, its files
//! resolved in the conversation, its id checked against the messages already
//! taken. The request answers from what the connection's outbox holds, and the
//! connection goes; the page's lane opens afterwards, and the page reads the
//! reply so far with the root's latest page.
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
//!   it names, as the list holds it or as an edit changed it, and the message
//!   leaves the list as the session takes it. One the list no longer holds is
//!   answered with a `rejected` frame (`saved_not_found`), unless an edit
//!   changed it: the edit holds the whole message, which goes as it is.

use std::rc::{Rc, Weak};

use axum::extract::ws::close_code;
use jush_agent_server::{ContentError, ContentResolver, FileReference, Outgoing, ResolvedFiles, RestoreError};
use jush_agent_store::StoreError;
use jush_agent_store::media::HeldMedia;
use jush_backend_database::StorageError;
use jush_backend_database::conversation_index::ConversationRecord;
use jush_backend_page_sync::Part;
use jush_backend_database::conversation_attachments::{AttachmentCursor, uploaded_after};
use jush_conversation_lane_protocol::ConversationAttachment;
use jush_conversation_lane_protocol::{
    SteerOutcome, Follow, Followed,
    ClientContent, ClientFrame, ClientFrameKind, EditOutcome, FrameError, Refusal,
    RemoveOutcome, SavedDelivery, SendMessage, ServerFrame, ShellStatus, TranscriptPatch, Understood, Version, decode_client_frame,
};
use jush_device_interface::RpcPort;
use jush_shared_gates::{GateLease, Purpose};
use jush_shared_types::{Block, BlockId, TurnId, UserContentBlock};
use jush_web_api_protocol::conversations::{ConversationFrame, ConversationMetadata, ConversationShares, FirstMessageAnswer};
use jush_web_api_protocol::drafts::{ATTACHMENT_MARK, ConversationDraft, DraftFile};
use jush_web_api_protocol::saved::{SavedListing, SavedMessage};
use jush_web_api_protocol::workflows::ConversationWorkflowList;
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::ids::{ConversationId, ProviderId};
use futures_util::future::LocalBoxFuture;
use tokio::sync::{mpsc, oneshot};

use super::attachment_facts::StreamedText;
use super::metadata_changes;
use super::failure_facts;
use crate::sync::etag_of;
use crate::shard::lane::Series;
use crate::shard::{Lane, LaneClose, LaneEnd, LaneMessage, LaneReader, Shard};
use jush_backend_device_access::remote_files::{RemoteFile, RemoteFileRefusal};
use jush_backend_device_access::root_of;
use jush_backend_device_access::DeviceShard;

/// The close code of a lane whose page fell a full outbox behind; the page
/// reconnects and adopts the running tree.
const LAGGED: u16 = 4001;

/// An unavailable store can be tried again. A refused open cannot.
#[derive(Debug, thiserror::Error)]
enum OpenFailure {
    #[error(transparent)]
    Database(#[from] StorageError),
    #[error(transparent)]
    Agent(#[from] RestoreError),
    #[error("{0}")]
    Refused(String),
}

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

/// What came of a frame handed over by [`Shard::lane_frame`].
pub(crate) struct LaneAnswer {
    /// What the backend refused the frame with, before the session saw it;
    /// empty once it was delivered.
    pub(crate) refused: Vec<ServerFrame>,
    /// What the connection's outbox holds, the session's answer among it.
    pub(crate) sent: Vec<ServerFrame>,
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
    /// The latest attachment and device copy.
    last_attachment: AttachmentCursor,
    saved: Option<SavedListing>,
    workflows: Option<ConversationWorkflowList>,
    shares: Option<ConversationShares>,
    draft: Option<ConversationDraft>,
    uploaded: Vec<ConversationAttachment>,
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
    copies_through: Option<u64>,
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
            ClientFrame::Open { draft, copies_through, follows, understands } => {
                let (own, rest) = follows.into_iter().partition(|follow| is_own(&follow.value));
                let own = Self {
                    opening: Some(draft.unwrap_or(0)),
                    copies_through,
                    changes: Some(understands.contains(&Understood::MetadataChanged)),
                    follow: own,
                    unfollow: Vec::new(),
                };
                (Some(own), Some(ClientFrame::Open { draft, copies_through, follows: rest, understands }))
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

/// Whether the lane follows `value` itself: the agents' connection follows
/// the agents and the transcripts.
fn is_own(value: &Followed) -> bool {
    matches!(value, Followed::Metadata | Followed::Saved | Followed::Workflows | Followed::Shares)
}

/// What a lane follows of the conversation itself, each value with the
/// entity tag the page holds of it, which is what a value is told against: a
/// value whose tag differs is sent whole, with its tag, or the metadata as
/// its changed fields. A value none is not followed.
#[derive(Default)]
struct Shown {
    metadata: Option<String>,
    /// The digests of the metadata at the tag `metadata`, once the lane knows
    /// it: it sent it, or the page's tag was the metadata's now. None for a
    /// page that takes only the whole metadata.
    metadata_digests: Option<metadata_changes::Digests>,
    /// Whether the page understands `metadata_changed`, which carries only the
    /// fields of the metadata that changed.
    understands_changes: bool,
    saved: Option<String>,
    workflows: Option<String>,
    shares: Option<String>,
    /// A first open needs only missing paths. Later updates also send uploads.
    attachments: Option<FollowingAttachments>,
    /// The revision of the draft the page holds; none before its open.
    draft: Option<u64>,
}

#[derive(Clone, Copy)]
enum FollowingAttachments {
    Copies(u64),
    All(AttachmentCursor),
}

impl Shown {
    /// Whether the page follows anything of the conversation itself.
    fn follows_any(&self) -> bool {
        self.draft.is_some()
            || [&self.metadata, &self.saved, &self.workflows, &self.shares]
                .into_iter()
                .any(Option::is_some)
    }

    fn slot(&mut self, value: &Followed) -> Option<&mut Option<String>> {
        match value {
            Followed::Metadata => Some(&mut self.metadata),
            Followed::Saved => Some(&mut self.saved),
            Followed::Workflows => Some(&mut self.workflows),
            Followed::Shares => Some(&mut self.shares),
            Followed::Agents | Followed::Transcript { .. } => None,
        }
    }

    fn apply(&mut self, own: OwnFollows) {
        if let Some(draft) = own.opening {
            self.draft = Some(draft);
            self.attachments = own.copies_through.map(FollowingAttachments::Copies);
        }
        if let Some(changes) = own.changes {
            self.understands_changes = changes;
        }
        for Follow { value, holds } in own.follow {
            let tag = match holds {
                jush_conversation_lane_protocol::Held::Tag { tag } => tag,
                // A version names no whole value: the page holds none of it.
                jush_conversation_lane_protocol::Held::Version { .. } => String::new(),
            };
            if value == Followed::Metadata {
                self.metadata_digests = None;
            }
            if let Some(slot) = self.slot(&value) {
                *slot = Some(tag);
            }
        }
        for value in own.unfollow {
            if value == Followed::Metadata {
                self.metadata_digests = None;
            }
            if let Some(slot) = self.slot(&value) {
                *slot = None;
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

impl Shard {
    /// Serves a lane of `conversation` until either end closes it or the shard
    /// closes.
    ///
    /// - A frame the lane has handed to the agent is handled to its end, even
    ///   when the shard closes meanwhile. The page's next message waits until
    ///   then in the lane's credit.
    /// - The lane ends with its connection, which ends with the session it
    ///   opened with.
    pub async fn serve_conversation_lane(
        self: Rc<Self>,
        conversation: ConversationRecord,
        mut page: Lane,
        mut stream: LaneReader,
    ) {
        let Some(_lane) = self.use_trees() else { return };
        let id = conversation.id;
        let watch = self
            .services()
            .sync
            .watch_conversation(self.user(), id.clone());
        let resolver = Rc::new(ConversationFiles {
            shard: Rc::downgrade(&self),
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
                let (shard, id, connection, to_page) = (&self, &id, &connection, &to_page);
                let is_json = handling
                    .insert(Box::pin(async move { shard.handle_message(id, connection, &text, to_page).await }))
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
                            shown.apply(own);
                            showing = Some(Showing {
                                read: self.read_current(&id, &shown),
                                shown: heard,
                            });
                        }
                    },
                    // The marks coalesce while a read is under way: the next
                    // read finds all that changed meanwhile.
                    () = watch.marked(), if showing.is_none() => {
                        watch.take();
                        showing = Some(Showing { read: self.read_current(&id, &shown), shown: None });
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
        // The shard's close ends both halves wherever they wait, a send to a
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

    /// Restores the conversation's tree with no page attached, as an `open` does.
    ///
    /// It runs under the conversation's file gate and its settings order, with the
    /// model its record holds, and only when the backend would deliver an `open`.
    /// A tree that is live already is left as it is.
    pub(crate) async fn restore_tree(&self, conversation: &ConversationId) -> Result<(), String> {
        self.open_tree(conversation).await.map_err(|error| error.to_string())
    }

    /// Retry only the open, releasing the file and settings gates between
    /// attempts. Never retry the action that needed the tree.
    pub(crate) async fn restore_for_work(
        &self, conversation: &ConversationId, operation: &'static str,
    ) -> Result<(), String> {
        self.retry_handoff(operation, conversation, || async {
            match self.open_tree(conversation).await {
                Err(error @ OpenFailure::Database(_))
                | Err(error @ OpenFailure::Agent(RestoreError::Read(StoreError::Failed(_))
                    | RestoreError::Continue(StoreError::Failed(_)))) => Err(error),
                result => Ok(result.map_err(|error| error.to_string())),
            }
        }).await.unwrap_or_else(|| Err("the backend is shutting down".to_owned()))
    }

    async fn open_tree(&self, conversation: &ConversationId) -> Result<(), OpenFailure> {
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
    /// restore on the shard so canceling `port` never drops an open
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
        let shard = self.this();
        let conversation = conversation.clone();
        self.tasks().spawn_local(async move {
            let _opening = opening;
            let result = shard.restore_tree_under_gate(&conversation, files).await;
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
    ) -> Result<(), OpenFailure> {
        let slot = self.conversations().slot(conversation);
        let _settings = slot.settings.acquire().await;
        match self
            .prepare_frame(
                conversation,
                &ClientFrame::Open { draft: None, copies_through: None, follows: Vec::new(), understands: Vec::new() },
            )
            .await?
        {
            Prepared::Deliver => {}
            Prepared::Refused(code, message) => return Err(OpenFailure::Refused(format!("{code}: {message}"))),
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
            tracing::debug!(event = "conversation.read_without_tree", %conversation, reason, "a conversation is read without its tree");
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
            shard: Rc::downgrade(self),
            conversation: conversation.clone(),
        });
        let (connection, mut frames) = self.agent().connect(root_of(conversation), resolver);
        let message_id = message.message_id.clone();
        let steps = [ClientFrame::Open { draft: None, copies_through: None, follows: Vec::new(), understands: Vec::new() }, ClientFrame::Send(message)];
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
    /// first message or an ACP session's (`acp`), sends its frames by this.
    pub(crate) async fn lane_frame(
        &self,
        conversation: &ConversationId,
        connection: &jush_agent_server::Connection<super::ShardDevices>,
        frames: &mut jush_agent_server::FrameRx,
        frame: ClientFrame,
    ) -> LaneAnswer {
        let refused = match self.handle_frame(conversation, connection, frame).await {
            Handled::Replies(replies) | Handled::Opened { replies } | Handled::OpenRefused { replies } => replies,
        };
        let mut sent = Vec::new();
        while let Some(Outgoing::Frames(step)) = frames.try_recv() {
            sent.extend(step);
        }
        LaneAnswer { refused, sent }
    }

    /// Whether the backend would deliver the user's Resume of the
    /// conversation; it refuses it, for example, for an archived
    /// conversation.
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
    /// - one sent while the conversation is archived;
    /// - an `open` of a conversation without a model or whose provider the user
    ///   may not use;
    /// - a frame storage failed to prepare.
    ///
    /// A refused edit answers its `edit_result`, and a refused removal its
    /// `remove_result`.
    ///
    /// False when the message is not JSON, which closes the lane.
    async fn handle_message(
        &self,
        conversation: &ConversationId,
        connection: &jush_agent_server::Connection<super::ShardDevices>,
        text: &str,
        to_page: &mpsc::Sender<ToPage>,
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
        let replies = match self.handle_frame(conversation, connection, frame).await {
            Handled::Replies(replies) | Handled::Opened { replies } => replies,
            Handled::OpenRefused { mut replies } => {
                replies.push(ServerFrame::Opened { confirms_stops: false, supports_shell_service: false });
                replies
            }
        };
        if !replies.is_empty() {
            let _ = to_page.send(ToPage::Replies(replies)).await;
        }
        true
    }

    /// Handles `frame` to its end: an `open` once the page was shown the
    /// conversation (`Handled::Opened`), any other at once.
    async fn handle_frame(
        &self,
        conversation: &ConversationId,
        connection: &jush_agent_server::Connection<super::ShardDevices>,
        frame: ClientFrame,
    ) -> Handled {
        let started = std::time::Instant::now();
        // A message saved for later goes as the frame the composer would send, as
        // the turn the page named, one at a time. It leaves the list once the
        // session takes it, and stays when the session refuses it.
        //
        // One a send already took as that turn answers as that send did: the
        // session holds it, so nothing is sent again. An edited one another
        // page deleted or sent meanwhile goes as the user changed it, with
        // nothing to take off the list.
        let (frame, saved, from_list, _sending) = match frame {
            ClientFrame::SendSaved { id, turn_id, delivery, content } => {
                let control = &self.services().control;
                let list = match control.saved_sharers(conversation.clone()).await {
                    Ok(sharers) => sharers.key,
                    Err(error) => return Handled::Replies(vec![send_failed(error.to_string())]),
                };
                let sending = self.saved_lists.acquire(list).await;
                match control.saved_message(conversation.clone(), id.clone()).await {
                    Ok(Some(message)) => {
                        let content = content.unwrap_or_else(|| saved_content(message));
                        (
                            saved_frame(content, turn_id.clone(), delivery),
                            Some((id, turn_id)),
                            true,
                            Some(sending),
                        )
                    }
                    Ok(None) => match control.sent_as(conversation.clone(), id).await {
                        Ok(Some(turn)) if turn == turn_id => {
                            let at = self.agent().tree(&root_of(conversation)).map(|tree| tree.agents_version());
                            return Handled::Replies(sent_again(turn_id, delivery, at));
                        }
                        Ok(_) => match content {
                            Some(content) => (saved_frame(content, turn_id, delivery), None, true, Some(sending)),
                            None => return Handled::Replies(vec![saved_gone()]),
                        },
                        Err(error) => return Handled::Replies(vec![send_failed(error.to_string())]),
                    },
                    Err(error) => {
                        return Handled::Replies(vec![send_failed(error.to_string())]);
                    }
                }
            }
            frame => (frame, None, false, None),
        };
        // The frame is handled under the conversation's file gate, which a
        // transition holding the conversation makes it wait for, never refuse
        // (`crates/backend-cloud/src/uses.rs`). Its uploads go to no device
        // (`crates/backend-device-access/src/uploads.rs`).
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
        let followed = match &frame {
            ClientFrame::Open { follows, .. } => follows.clone(),
            _ => Vec::new(),
        };
        let handled = match self.prepare_frame(conversation, &frame).await {
            Ok(Prepared::Deliver) => {
                if opening {
                    connection.handle_as(frame, command).await;
                    drop((files, settings));
                    return Handled::Opened { replies: Vec::new() };
                }
                // A conversation's first message says what its user chose to
                // start with, as a change of its model does.
                let first = sent.is_some()
                    && self
                        .agent()
                        .tree(&root_of(conversation))
                        .is_some_and(|tree| !tree.root().session().has_messages());
                let taken = connection.handle_as(frame, command).await;
                if taken && first {
                    self.remember_first_model(conversation).await;
                }
                if let (true, Some((message, attachments))) = (taken, sent) {
                    // The plugins' directories reach the devices it may use
                    // while the model reads the message.
                    (self as &dyn DeviceShard).check_installed_everywhere();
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
                if let (true, Some((id, turn))) = (taken, saved) {
                    self.take_saved(conversation, id, turn).await;
                }
                Handled::Replies(Vec::new())
            }
            Ok(Prepared::Refused(code, message)) => {
                let replies = vec![refused_frame(frame, command, code, message)];
                // A conversation whose tree cannot open, as one with no model
                // yet, is still shown, and follows its changes.
                if opening {
                    // The tree does not take the open, so the connection
                    // follows what the page follows of it by frames of their
                    // own: what it holds of a tree that is not live is
                    // stale.
                    for follow in followed {
                        connection.handle(ClientFrame::Follow(follow)).await;
                    }
                    Handled::OpenRefused { replies }
                } else {
                    Handled::Replies(replies)
                }
            }
            Err(error) => {
                tracing::error!(event = "frame.prepare_failed", %conversation, frame_kind = kind_name(command), error = &error as &dyn std::error::Error, "a frame was not prepared");
                // A send's failure inside the backend is told as one, with
                // the request ID beside it.
                let code = match command {
                    ClientFrameKind::Send | ClientFrameKind::SendSaved => ErrorCode::SendFailed,
                    _ => ErrorCode::FrameDeliveryFailed,
                };
                Handled::Replies(vec![refused_frame(frame, command, code, error.to_string())])
            }
        };
        handled
    }

    /// What the backend does before the agent sees `frame`:
    ///
    /// - The conversation must not be archived, except to close it or to stop
    ///   what runs.
    /// - An `open` needs the model the conversation's record holds, of a provider
    ///   of the user's scope.
    /// - A `send` is activity in the conversation.
    /// - A `resume` carries the reason the model reads.
    async fn prepare_frame(
        &self,
        conversation: &ConversationId,
        frame: &ClientFrame,
    ) -> Result<Prepared, StorageError> {
        // A stop asks nothing of the record, so it waits for no read of it: an
        // archived conversation runs nothing.
        if matches!(
            frame,
            ClientFrame::Abort { .. }
                | ClientFrame::AbortSubagents {}
                | ClientFrame::AbortSubagent { .. }
                | ClientFrame::ShellAbort { .. }
        ) {
            return Ok(Prepared::Deliver);
        }
        let services = self.services();
        let record = services.control.conversation(conversation.clone()).await?;
        let Some(record) = record.filter(|record| record.owner == *self.user()) else {
            return Ok(Prepared::Refused(
                ErrorCode::ConversationNotFound,
                "No such conversation".into(),
            ));
        };
        // Following and unfollowing change nothing of the conversation, and an
        // archived one is followed to hear of its restoring.
        let following = matches!(frame, ClientFrame::Follow(_) | ClientFrame::Unfollow { .. });
        if record.archived() && !following && !matches!(frame, ClientFrame::Close {}) {
            return Ok(Prepared::Refused(
                ErrorCode::ConversationArchived,
                "Restore the conversation before writing to it".into(),
            ));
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
            ClientFrame::Send(SendMessage { content, .. }) => {
                let is_subagent = record.subagent.is_some();
                if !is_subagent {
                    self.title_first_message(&record, content).await?;
                }
                services
                    .control
                    .touch_conversation(record.id.clone())
                    .await?;
                if is_subagent {
                    self.mark(Part::Metadata(record.id));
                } else {
                    self.mark(Part::Conversation(record.id));
                }
            }
            _ => {}
        }
        Ok(Prepared::Deliver)
    }

    /// Remembers the model the conversation's first message was sent with. A
    /// failure leaves the choice remembered before; it is logged, since the
    /// send it follows has happened and has its own answer.
    async fn remember_first_model(&self, conversation: &ConversationId) {
        let remembered = match self.services().control.conversation(conversation.clone()).await {
            Ok(Some(record)) => self.remember_model_of(&record).await,
            Ok(None) => Ok(()),
            Err(error) => Err(error),
        };
        if let Err(error) = remembered {
            tracing::warn!(
                event = "starting_model.unremembered",
                %conversation,
                error = &error as &dyn std::error::Error,
                "a first message's model was not remembered"
            );
        }
    }

    /// Takes the saved message `id`, which the session took, off the
    /// conversation's list. One removed meanwhile is gone already. A
    /// failure leaves it listed though sent; it is logged, since the send
    /// it follows has happened and has its own answer.
    async fn take_saved(&self, conversation: &ConversationId, id: String, turn: TurnId) {
        match self.services().control.take_saved(conversation.clone(), id, turn).await {
            Ok(true) => match self.services().control.saved_sharers(conversation.clone()).await {
                Ok(sharers) => {
                    for sharer in sharers.conversations {
                        self.mark(Part::Metadata(sharer));
                    }
                    if sharers.project {
                        self.mark(Part::Projects);
                    }
                }
                Err(_) => self.mark(Part::Metadata(conversation.clone())),
            },
            Ok(false) => {}
            Err(error) => tracing::error!(
                event = "saved_message.stuck",
                %conversation,
                error = &error as &dyn std::error::Error,
                "a sent message saved for later stayed on its list"
            ),
        }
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
                    .named(&services.conversations, self.plugins(), conversation, &node, &patches, &added)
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

    /// Reads what a page that holds `shown` follows of the conversation
    /// itself: its metadata and each list, its draft when newer than the
    /// page's, and uploads since the page's open. On open, catch up only
    /// copies: the transcript already brings the numbers its blocks name.
    ///
    /// None when the page follows nothing, the conversation is gone, or a read
    /// failed, which is logged: the next change reads it again.
    fn read_current<'a>(
        &'a self,
        conversation: &'a ConversationId,
        shown: &Shown,
    ) -> LocalBoxFuture<'a, Option<Current>> {
        let follows = shown.follows_any();
        let (metadata, saved) = (shown.metadata.is_some(), shown.saved.is_some());
        let (workflows, shares) = (shown.workflows.is_some(), shown.shares.is_some());
        let (held_draft, following) = (shown.draft, shown.attachments);
        let read = async move {
            let services = self.services();
            let Some(record) = services
                .control
                .conversation(conversation.clone())
                .await?
                .filter(|record| record.owner == *self.user())
            else {
                return Ok(None);
            };
            let draft_revision = record.draft_revision;
            // The metadata costs far more than the one fact of it that every
            // lane needs, so it is built only for a page that follows it.
            let facts = self.summary_facts(conversation).await;
            let last_attachment = facts.last_attachment;
            let metadata = match metadata {
                true => Some(self.metadata_from(record, facts).await?),
                false => None,
            };
            let saved = match saved {
                true => Some(services.control.saved_listing(conversation.clone()).await?),
                false => None,
            };
            let workflows = match workflows {
                true => Some(self.conversation_workflows(conversation).await),
                false => None,
            };
            let shares = match shares {
                true => Some(self.conversation_shares(conversation).await?),
                false => None,
            };
            let draft = match held_draft {
                Some(held) if draft_revision > held => Some(services.control.draft(conversation.clone()).await?),
                _ => None,
            };
            let held_attachment = following.map(|follow| match follow {
                FollowingAttachments::Copies(copy) => AttachmentCursor { number: last_attachment.number, copy },
                FollowingAttachments::All(cursor) => cursor,
            });
            let uploaded = match held_attachment {
                Some(held) if last_attachment != held => services
                    .conversations
                    .read(conversation, move |connection| uploaded_after(connection, held))
                    .await?
                    .unwrap_or_default(),
                _ => Vec::new(),
            };
            Ok::<_, StorageError>(Some(Current { metadata, last_attachment, saved, workflows, shares, draft, uploaded }))
        };
        Box::pin(async move {
            if !follows {
                return None;
            }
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
    let Current { metadata, last_attachment, saved, workflows, shares, draft, uploaded } = current;
    let mut frames = Vec::new();
    shown.attachments = Some(FollowingAttachments::All(last_attachment));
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
    if let (Some(held), Some(saved)) = (&mut shown.saved, saved) {
        let etag = etag_of(&saved);
        if *held != etag {
            held.clone_from(&etag);
            frames.push(ConversationFrame::Saved { saved, etag });
        }
    }
    if let (Some(held), Some(workflows)) = (&mut shown.workflows, workflows) {
        let etag = etag_of(&workflows);
        if *held != etag {
            held.clone_from(&etag);
            frames.push(ConversationFrame::Workflows { workflows, etag });
        }
    }
    if let (Some(held), Some(shares)) = (&mut shown.shares, shares) {
        let etag = etag_of(&shares);
        if *held != etag {
            held.clone_from(&etag);
            frames.push(ConversationFrame::Shares { shares, etag });
        }
    }
    if let Some(draft) = draft {
        shown.draft = Some(draft.revision);
        frames.push(ConversationFrame::Draft { draft });
    }
    if !uploaded.is_empty() {
        frames.push(ConversationFrame::Attachments {
            attachments: uploaded,
            copies_through: last_attachment.copy,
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
/// - an `error` frame for any other.
fn refused_frame(frame: ClientFrame, command: ClientFrameKind, code: ErrorCode, message: String) -> ServerFrame {
    if matches!(command, ClientFrameKind::Send | ClientFrameKind::SendSaved) {
        // A send is refused as itself, so the page marks its message not
        // delivered with the cause.
        return ServerFrame::Rejected {
            command,
            refusal: Refusal::new(code, message),
            request_id: None,
        };
    }
    match frame {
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

/// The answer to a `send_saved` whose message the list no longer holds.
fn saved_gone() -> ServerFrame {
    ServerFrame::Rejected {
        command: ClientFrameKind::SendSaved,
        refusal: Refusal::new(ErrorCode::SavedNotFound, "No such message saved for later"),
        request_id: None,
    }
}

/// The answer to a `send_saved` the backend failed on inside, such as a
/// storage failure of the list, which has no cause of its own for the user.
fn send_failed(message: String) -> ServerFrame {
    ServerFrame::Rejected {
        command: ClientFrameKind::SendSaved,
        refusal: Refusal::new(ErrorCode::SendFailed, message),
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

/// The content a saved message sends: its text split at the marks where its
/// files stand, as the page joins a message's content, without the blank space
/// at its ends.
fn saved_content(message: SavedMessage) -> Vec<ClientContent> {
    let mut files = message.files.into_iter().map(|file| match file {
        DraftFile::Upload {
            r#ref, file_name, ..
        } => ClientContent::Upload {
            r#ref: r#ref.into_string(),
            file_name,
        },
        DraftFile::RemoteFile { device_id, path } => ClientContent::RemoteFile { device_id, path },
    });
    let parts: Vec<&str> = message.text.split(ATTACHMENT_MARK).collect();
    let last = parts.len() - 1;
    let mut content = Vec::new();
    for (index, part) in parts.into_iter().enumerate() {
        let part = if index == 0 { part.trim_start() } else { part };
        let part = if index == last { part.trim_end() } else { part };
        if !part.trim().is_empty() {
            content.push(ClientContent::Text {
                text: part.to_owned(),
            });
        }
        if index < last {
            content.extend(files.next());
        }
    }
    // Files without a mark follow the text.
    content.extend(files);
    content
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
        }),
        SavedDelivery::Steer => ClientFrame::Steer {
            comments: Vec::new(),
            steer_id: BlockId::try_from(turn.into_string()).expect("a turn id is not empty"),
            content,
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
/// would hold the shard's thread; none when that pool is gone with its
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
/// which it does from the blob, so a device that is slow to reach, offline or a
/// stopped Cloud never holds a message. A command that needs the file fetches it
/// with `jush attachment download`.
pub(crate) struct ConversationFiles {
    /// Weak: the shard owns the agent server that holds this resolver.
    shard: Weak<Shard>,
    conversation: ConversationId,
}

impl ConversationFiles {
    /// The resolver of the files of `shard`'s conversation `conversation`.
    pub(crate) fn of(shard: &Rc<Shard>, conversation: ConversationId) -> Self {
        Self {
            shard: Rc::downgrade(shard),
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
            let shard = self.shard.upgrade().ok_or_else(|| ContentError {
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
                let device_shard = shard.device_shard();
                let tree = shard.agent().tree(&root_of(&self.conversation));
                let webp = tree.is_some_and(|tree| tree.root().session().reads_webp());
                let mut writes = Vec::with_capacity(uploads.len());
                for (reference, file_name) in uploads {
                    writes.push(
                        device_shard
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
                shard
                    .device_shard()
                    .reference_remote_files(&self.conversation, &remote)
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
