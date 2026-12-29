//! One session's task. It holds the session's one status: a conversation that
//! its first prompt still has to make, or one that exists, which it follows
//! over the conversation's agent connection as a page's lane does, or has let
//! go.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;

use agent_client_protocol_schema::v1::{
    CloseSessionResponse, ConfigOptionUpdate, ContentBlock, ContentChunk, Error,
    LoadSessionResponse, MessageId, NewSessionResponse, PromptRequest, PromptResponse, SessionId,
    SessionUpdate, SetSessionConfigOptionRequest, SetSessionConfigOptionResponse, StopReason,
    TextContent, ToolCallUpdate,
};
use jush_agent_server::{Connection, FrameRx, Outgoing};
use jush_agent_session::{SessionEvent, Status, Subscription};
use jush_backend_database::conversation_index::ConversationRecord;
use jush_backend_device_access::root_of;
use jush_backend_page_sync::Registration;
use jush_conversation_lane_protocol::{
    ClientFrame, ClientFrameKind, Follow, Followed, Refusal, RemoveOutcome, SendMessage, ServerFrame, ShellStatus,
    TranscriptPatch,
};
use jush_shared_types::{Block, BlockId, ModelSelection, NodeId, TurnId, UserContentBlock};
use jush_web_api_protocol::conversations::FirstMessageAnswer;
use jush_web_api_protocol::credential_requests::{CredentialRequest, CredentialRequestId};
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::ids::ConversationId;
use sha2::{Digest as _, Sha256};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use super::settings::Draft;
use super::updates;
use super::{Gone, Peer, RequestId, blocking, failed, invalid, notification, serialize};
use crate::conversation::{ConversationFiles, LaneAnswer, ShardDevices};
use crate::shard::Shard;

/// What the connection passes a session's task.
pub(super) enum Command {
    /// Answer the `session/new` that named the session.
    Created { id: RequestId },
    /// Replay the conversation, then answer its `session/load` of `cwd`.
    Load { id: RequestId, cwd: PathBuf },
    Prompt { id: RequestId, params: PromptRequest },
    Configure { id: RequestId, params: SetSessionConfigOptionRequest },
    /// Stop what the client's prompts wait for, then end.
    Close { id: RequestId },
    Cancel,
}

impl Command {
    /// The request a response is owed to.
    fn request(self) -> Option<RequestId> {
        match self {
            Self::Created { id }
            | Self::Load { id, .. }
            | Self::Prompt { id, .. }
            | Self::Configure { id, .. }
            | Self::Close { id } => Some(id),
            Self::Cancel => None,
        }
    }
}

/// How the conversation of a session stood as its task started.
pub(super) enum Origin {
    /// `session/new` named it, and its first prompt makes it.
    Draft(Box<Draft>),
    /// It exists.
    Made,
}

/// Why a session's task ends.
enum End {
    /// The client is gone, or the shard closes: no answer reaches anyone.
    Gone,
    /// The client closed the session.
    Closed,
    /// The conversation can no longer be followed, as `Error` says.
    Lost(Error),
}

impl From<Gone> for End {
    fn from(_: Gone) -> Self {
        Self::Gone
    }
}

/// The session's one status.
enum Conversation {
    Draft(Box<Draft>),
    /// The conversation exists; none while the session does not follow it.
    Made(Option<Box<Following>>),
}

/// How what a session holds of its conversation fell behind it.
#[derive(Clone, Copy)]
enum Behind {
    /// The transcript is to be read: it was not yet, or a follow went stale.
    Stale,
    /// The tree closed, or the client fell a full outbox behind: the session
    /// attaches again, then reads.
    Detached,
}

/// What a session holds while it follows its conversation.
struct Following {
    connection: Connection<ShardDevices>,
    frames: FrameRx,
    /// Changes as a subagent starts or ends.
    changes: watch::Receiver<u64>,
    /// Changes as the root's status does.
    status: watch::Receiver<Status>,
    /// Marked as the conversation itself changes.
    record: Registration,
    /// The root's events, which say how its turns end.
    _events: Subscription,
    /// The root's transcript, which its patches change.
    blocks: Vec<Block>,
    /// The live view of each command of the root's, by its call's id.
    commands: HashMap<String, ShellStatus>,
    behind: Option<Behind>,
}

/// What a session that follows its conversation hears next.
enum Heard {
    Frames(Outgoing),
    Record,
    Tree,
}

impl Following {
    async fn hear(&mut self) -> Heard {
        tokio::select! {
            biased;
            () = self.record.marked() => {
                self.record.take();
                Heard::Record
            }
            outgoing = self.frames.recv() => Heard::Frames(outgoing),
            changed = self.changes.changed() => match changed {
                Ok(()) => Heard::Tree,
                Err(_) => Heard::Frames(Outgoing::Closed),
            },
            changed = self.status.changed() => match changed {
                Ok(()) => Heard::Tree,
                Err(_) => Heard::Frames(Outgoing::Closed),
            },
        }
    }
}

/// What the root's events told of its turns, by the message that started
/// each.
#[derive(Default)]
struct Turns {
    current: Option<TurnId>,
    /// Why a turn failed: its request, or its closing save.
    failed: HashMap<TurnId, String>,
}

impl Turns {
    fn take(&mut self, event: &SessionEvent) {
        match event {
            SessionEvent::TranscriptChanged { patches, .. } => {
                for patch in patches {
                    if let TranscriptPatch::Add { value: Block::User(user), .. } = patch {
                        self.current = Some(user.turn_id.clone());
                    }
                }
            }
            SessionEvent::ActionFailed { report } => {
                if let Some(turn) = &self.current {
                    self.failed.insert(turn.clone(), report.message.clone());
                }
            }
            _ => {}
        }
    }
}

/// What the client was told of a block.
enum Told {
    /// So many bytes of its text.
    Text(usize),
    /// The digest of the tool call as it was last told.
    Tool([u8; 32]),
    /// A block that is told once.
    Whole,
}

/// A retry that takes back what the client was told of an answer.
#[derive(Default)]
struct Retry {
    scheduled: bool,
    /// The told text and reasoning the transcript no longer holds.
    dropped: HashSet<BlockId>,
}

/// A prompt the client waits for.
struct Prompting {
    request: RequestId,
    message: TurnId,
    stopped: bool,
}

struct Session {
    shard: Rc<Shard>,
    conversation: ConversationId,
    root: NodeId,
    id: SessionId,
    peer: Peer,
    state: Conversation,
    turns: Rc<RefCell<Turns>>,
    told: HashMap<BlockId, Told>,
    retry: Retry,
    prompts: VecDeque<Prompting>,
    /// The messages this session sent, which the client has already.
    sent: HashSet<TurnId>,
    /// The messages this session added to the shard's shown turns, under the
    /// number `shows`.
    shown: Vec<TurnId>,
    shows: u64,
    /// Cancelled once the client is gone, which the task may notice only
    /// after a wait.
    ended: CancellationToken,
    /// The model the client was last told the conversation infers with.
    model: Option<ModelSelection>,
    /// The credential requests the client was told of.
    asked: HashSet<CredentialRequestId>,
    latest: watch::Sender<Option<ConversationId>>,
}

impl Shard {
    /// Serves the session of `conversation` until the client closes it or is
    /// gone, `ended` is cancelled or the shard closes. A command that began is
    /// carried out to its end, since its frame may be with the agent; every
    /// request the task took is answered.
    pub(super) async fn serve_acp_session(
        self: Rc<Self>,
        conversation: ConversationId,
        origin: Origin,
        peer: Peer,
        latest: watch::Sender<Option<ConversationId>>,
        ended: CancellationToken,
        mut commands: mpsc::Receiver<Command>,
    ) {
        let Some(_serving) = self.use_trees() else { return };
        let mut newest = latest.subscribe();
        let mut session = Session {
            root: root_of(&conversation),
            id: SessionId::new(conversation.as_str()),
            shard: self.clone(),
            conversation,
            peer,
            state: match origin {
                Origin::Draft(draft) => Conversation::Draft(draft),
                Origin::Made => Conversation::Made(None),
            },
            turns: Rc::default(),
            told: HashMap::new(),
            retry: Retry::default(),
            prompts: VecDeque::new(),
            sent: HashSet::new(),
            shown: Vec::new(),
            shows: self.shown_turns().session(),
            ended: ended.clone(),
            model: None,
            asked: HashSet::new(),
            latest,
        };
        let end = loop {
            enum Event {
                Command(Option<Command>),
                Newest,
                Heard(Heard),
            }
            let event = tokio::select! {
                biased;
                () = self.closed() => break End::Gone,
                () = ended.cancelled() => break End::Gone,
                command = commands.recv() => Event::Command(command),
                _ = newest.changed() => Event::Newest,
                heard = async {
                    match &mut session.state {
                        Conversation::Made(Some(following)) => following.hear().await,
                        _ => std::future::pending().await,
                    }
                } => Event::Heard(heard),
            };
            let step = match event {
                Event::Command(Some(command)) => session.command(command).await,
                Event::Command(None) => Err(End::Gone),
                Event::Newest => Ok(()),
                Event::Heard(heard) => session.heard(heard).await,
            };
            if let Err(end) = step {
                break end;
            }
            session.let_go();
        };
        let refusal = match end {
            End::Gone => return,
            End::Closed => Error::session_not_found(session.id.clone()),
            End::Lost(error) => error,
        };
        commands.close();
        let owed = std::mem::take(&mut session.prompts)
            .into_iter()
            .map(|prompt| prompt.request)
            .chain(std::iter::from_fn(|| commands.try_recv().ok()).filter_map(Command::request));
        for request in owed.collect::<Vec<_>>() {
            if session.peer.respond(request, Err::<PromptResponse, _>(refusal.clone())).await.is_err() {
                break;
            }
        }
    }
}

impl Session {
    async fn command(&mut self, command: Command) -> Result<(), End> {
        match command {
            Command::Created { id } => self.created(id).await?,
            Command::Load { id, cwd } => self.load(id, cwd).await?,
            Command::Prompt { id, params } => self.prompt(id, params).await?,
            Command::Configure { id, params } => {
                let response = self.configure(params).await;
                self.peer.respond(id, response).await?;
            }
            Command::Cancel | Command::Close { .. } => self.cancel(command.request()).await?,
        }
        self.settle().await
    }

    async fn heard(&mut self, heard: Heard) -> Result<(), End> {
        match heard {
            Heard::Frames(outgoing) => self.outgoing(outgoing).await?,
            Heard::Record => self.record_changed().await?,
            Heard::Tree => {}
        }
        self.catch_up().await?;
        self.settle().await
    }

    /// Lets the conversation go when no prompt waits and the connection made
    /// or loaded another session since.
    fn let_go(&mut self) {
        if self.prompts.is_empty()
            && self.latest.borrow().as_ref() != Some(&self.conversation)
            && matches!(self.state, Conversation::Made(Some(_)))
        {
            self.state = Conversation::Made(None);
            self.unshow_all();
        }
    }

    /// Counts the turns answering `message`, which this session sends, as
    /// shown by the client.
    fn show(&mut self, message: &TurnId) {
        let shown = self.shard.shown_turns();
        self.shown.retain(|sent| shown.holds(&self.conversation, sent));
        shown.add(&self.conversation, self.shows, message, &self.ended);
        self.shown.push(message.clone());
    }

    /// No longer counts `message`, which the conversation did not take or
    /// took out of its queue.
    fn unshow(&mut self, message: &TurnId) {
        if let Some(index) = self.shown.iter().position(|shown| shown == message) {
            self.shown.swap_remove(index);
            self.shard.shown_turns().remove(&self.conversation, message);
        }
    }

    /// The client no longer follows what this session sent.
    fn unshow_all(&mut self) {
        let shown = std::mem::take(&mut self.shown);
        let judged = !self.shard.rest_pending(&self.conversation);
        self.shard.shown_turns().release(&self.conversation, &shown, judged);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.unshow_all();
    }
}

impl Session {
    fn became_latest(&self) {
        self.latest.send_replace(Some(self.conversation.clone()));
    }

    /// Answers `session/new`: the conversation is not made yet.
    async fn created(&mut self, request: RequestId) -> Result<(), End> {
        let Conversation::Draft(draft) = &self.state else {
            return Ok(());
        };
        match self.shard.draft_options(draft).await {
            Ok(options) => {
                let response = NewSessionResponse::new(self.id.clone()).config_options(options);
                self.became_latest();
                self.peer.respond(request, Ok(response)).await?;
                Ok(())
            }
            Err(error) => {
                self.peer.respond(request, Err::<NewSessionResponse, _>(error.clone())).await?;
                Err(End::Lost(error))
            }
        }
    }

    /// Replays the conversation whole, then answers its `session/load`.
    async fn load(&mut self, request: RequestId, cwd: PathBuf) -> Result<(), End> {
        let options = match &self.state {
            Conversation::Draft(draft) => match self.shard.check_draft_directory(draft, &cwd).await {
                Ok(()) => self.shard.draft_options(draft).await,
                Err(error) => Err(error),
            },
            Conversation::Made(_) => match self.loadable(&cwd).await {
                Ok(record) => {
                    // Everything is told anew, but a message of this
                    // session's that still waits its turn.
                    self.told.clear();
                    let queued = self.queued();
                    self.sent.retain(|message| queued.contains(message));
                    // What it follows by now goes once the new one listens.
                    if let Err(end) = self.follow().await {
                        if let End::Lost(error) = &end {
                            self.peer.respond(request, Err::<LoadSessionResponse, _>(error.clone())).await?;
                        }
                        return Err(end);
                    }
                    self.model = record.model.clone();
                    self.shard.config_options(record.model.as_ref()).await
                }
                Err(error) => Err(error),
            },
        };
        match options {
            Ok(options) => {
                self.became_latest();
                let response = LoadSessionResponse::new().config_options(options);
                self.peer.respond(request, Ok(response)).await?;
                self.asked.clear();
                self.record_changed().await?;
            }
            Err(error) => {
                self.peer.respond(request, Err::<LoadSessionResponse, _>(error)).await?;
            }
        }
        Ok(())
    }

    /// The conversation's record, when `session/load` of `cwd` may load it.
    async fn loadable(&self, cwd: &std::path::Path) -> Result<ConversationRecord, Error> {
        let record = self.record().await?;
        if record.archived() {
            return Err(invalid("The conversation is archived: restore it in Jush first"));
        }
        self.shard.check_directory(&record, cwd).await?;
        Ok(record)
    }

    async fn record(&self) -> Result<ConversationRecord, Error> {
        self.shard
            .services()
            .control
            .conversation(self.conversation.clone())
            .await
            .map_err(failed)?
            .ok_or_else(|| Error::session_not_found(self.id.clone()))
    }

    /// Follows the conversation from now on, and tells the client what of it
    /// it was not told.
    async fn follow(&mut self) -> Result<(), End> {
        self.retry = Retry::default();
        let following = self.attach().await.map_err(End::Lost)?;
        self.state = Conversation::Made(Some(Box::new(following)));
        self.catch_up().await
    }

    /// Opens the conversation's session as a page's lane does, which restores
    /// it, and listens to what a turn's end is read from.
    async fn attach(&mut self) -> Result<Following, Error> {
        let resolver = Rc::new(ConversationFiles::of(&self.shard, self.conversation.clone()));
        let (connection, mut frames) = self.shard.agent().connect(self.root.clone(), resolver);
        let open = ClientFrame::Open {
            draft: None,
            copies_through: None,
            follows: Vec::new(),
            understands: Vec::new(),
        };
        let LaneAnswer { refused, sent } = self
            .shard
            .lane_frame(&self.conversation, &connection, &mut frames, open)
            .await;
        for reply in refused.into_iter().chain(sent) {
            match reply {
                ServerFrame::Rejected { refusal, .. } => return Err(invalid(refusal.reason)),
                ServerFrame::Error { message, .. } => return Err(invalid(message)),
                _ => {}
            }
        }
        let tree = self
            .shard
            .agent()
            .tree(&self.root)
            .ok_or_else(|| failed("the conversation did not open"))?;
        let session = tree.root().session();
        self.turns.borrow_mut().current = session
            .transcript()
            .blocks
            .iter()
            .rev()
            .find_map(|block| match block {
                Block::User(user) => Some(user.turn_id.clone()),
                _ => None,
            });
        let turns = self.turns.clone();
        Ok(Following {
            connection,
            frames,
            changes: tree.changes(),
            status: session.status_watch(),
            record: self
                .shard
                .services()
                .sync
                .watch_conversation(self.shard.user(), self.conversation.clone()),
            _events: session.subscribe(move |event| turns.borrow_mut().take(event)),
            blocks: Vec::new(),
            commands: HashMap::new(),
            behind: Some(Behind::Stale),
        })
    }

    /// Brings what the session holds up to the conversation, when it fell
    /// behind: it attaches again if it must, reads the root's transcript whole,
    /// tells the client what of it it was not told, and follows it from there.
    async fn catch_up(&mut self) -> Result<(), End> {
        loop {
            let Conversation::Made(Some(following)) = &mut self.state else {
                return Ok(());
            };
            let Some(behind) = following.behind.take() else {
                return Ok(());
            };
            if matches!(behind, Behind::Detached) {
                let following = self.attach().await.map_err(End::Lost)?;
                self.state = Conversation::Made(Some(Box::new(following)));
                continue;
            }
            let closed = || End::Lost(failed("the conversation is closed"));
            let tree = self.shard.agent().tree(&self.root).ok_or_else(closed)?;
            let snapshot = tree
                .root()
                .session()
                .history()
                .await
                .map_err(|error| End::Lost(failed(error)))?;
            let count = snapshot.blocks.len();
            following.blocks = snapshot.blocks;
            for index in 0..count {
                self.tell(index).await?;
            }
            let follow = Follow::versioned(Followed::Transcript { node: self.root.clone() }, snapshot.version);
            let LaneAnswer { refused, sent } = self.frame(ClientFrame::Follow(follow)).await?;
            if !refused.is_empty() {
                let why = refused.iter().find_map(|frame| match frame {
                    ServerFrame::Error { message, .. } => Some(message.clone()),
                    ServerFrame::Rejected { refusal, .. } => Some(refusal.reason.clone()),
                    _ => None,
                });
                let why = why.unwrap_or_else(|| "the transcript cannot be followed".to_owned());
                return Err(End::Lost(failed(why)));
            }
            self.take(sent).await?;
        }
    }

    /// Hands `frame` to the agent as a lane's, and answers what came of it.
    async fn frame(&mut self, frame: ClientFrame) -> Result<LaneAnswer, End> {
        let Conversation::Made(Some(following)) = &mut self.state else {
            return Err(End::Lost(failed("the session does not follow its conversation")));
        };
        Ok(self
            .shard
            .lane_frame(&self.conversation, &following.connection, &mut following.frames, frame)
            .await)
    }

    async fn outgoing(&mut self, outgoing: Outgoing) -> Result<(), End> {
        match outgoing {
            Outgoing::Frames(step) => self.take(step).await?,
            Outgoing::Lagged | Outgoing::Closed => self.fall_behind(Behind::Detached),
        }
        Ok(())
    }

    fn fall_behind(&mut self, behind: Behind) {
        if let Conversation::Made(Some(following)) = &mut self.state {
            following.behind = Some(behind);
        }
    }

    /// Takes the frames of the agent's connection.
    async fn take(&mut self, frames: Vec<ServerFrame>) -> Result<(), End> {
        for frame in frames {
            match frame {
                ServerFrame::TranscriptPatch { node, patches, .. } if node == self.root => {
                    for patch in patches {
                        self.patch(patch).await?;
                    }
                }
                ServerFrame::ShellOutput { node, status } if node == self.root => {
                    let Conversation::Made(Some(following)) = &mut self.state else {
                        continue;
                    };
                    let call = status.command().tool_use_id.clone();
                    following.commands.insert(call.clone(), *status);
                    let index = following.blocks.iter().rposition(
                        |block| matches!(block, Block::ToolCall(block) if block.tool_use_id == call),
                    );
                    if let Some(index) = index {
                        self.tell(index).await?;
                    }
                }
                ServerFrame::RetryScheduled { .. } => self.retry.scheduled = true,
                ServerFrame::Stale { .. } => self.fall_behind(Behind::Stale),
                ServerFrame::Closed => self.fall_behind(Behind::Detached),
                _ => {}
            }
        }
        Ok(())
    }

    async fn patch(&mut self, patch: TranscriptPatch) -> Result<(), End> {
        let Conversation::Made(Some(following)) = &mut self.state else {
            return Ok(());
        };
        let index = |index: u32| usize::try_from(index).unwrap_or(usize::MAX);
        let changed = match patch {
            TranscriptPatch::Add { index: at, value, .. } => {
                let at = index(at);
                if at > following.blocks.len() {
                    following.behind = Some(Behind::Stale);
                    return Ok(());
                }
                // A new message starts a new turn, whose answer takes back
                // nothing.
                if matches!(value, Block::User(_)) && !self.told.contains_key(value.id()) {
                    self.retry = Retry::default();
                }
                self.retry.dropped.remove(value.id());
                following.blocks.insert(at, value);
                at
            }
            TranscriptPatch::ReplaceBlock { index: at, value } => {
                let at = index(at);
                let Some(block) = following.blocks.get_mut(at) else {
                    following.behind = Some(Behind::Stale);
                    return Ok(());
                };
                *block = value;
                at
            }
            TranscriptPatch::AppendText { index: at, delta, .. } => {
                let at = index(at);
                match following.blocks.get_mut(at) {
                    Some(Block::Text(block)) => block.text.push_str(&delta),
                    Some(Block::Thinking(block)) => block.text.push_str(&delta),
                    _ => {
                        following.behind = Some(Behind::Stale);
                        return Ok(());
                    }
                }
                at
            }
            TranscriptPatch::Truncate { length } => {
                let length = index(length).min(following.blocks.len());
                for block in following.blocks.drain(length..) {
                    if matches!(block, Block::Text(_) | Block::Thinking(_))
                        && matches!(self.told.get(block.id()), Some(Told::Text(_)))
                    {
                        self.retry.dropped.insert(block.id().clone());
                    }
                }
                return Ok(());
            }
        };
        Ok(self.tell(changed).await?)
    }

    /// Tells the client what of the block at `index` it was not told.
    async fn tell(&mut self, index: usize) -> Result<(), Gone> {
        let Conversation::Made(Some(following)) = &self.state else {
            return Ok(());
        };
        let block = &following.blocks[index];
        let id = block.id().clone();
        match block {
            Block::Text(text) => {
                if let Some(chunk) = untold(&mut self.told, &id, &text.text) {
                    self.tell_retry().await?;
                    self.peer.update(&self.id, SessionUpdate::AgentMessageChunk(chunk)).await?;
                }
            }
            Block::Thinking(thinking) => {
                if let Some(chunk) = untold(&mut self.told, &id, &thinking.text) {
                    self.tell_retry().await?;
                    self.peer.update(&self.id, SessionUpdate::AgentThoughtChunk(chunk)).await?;
                }
            }
            Block::Error(error) => {
                if self.told.insert(id.clone(), Told::Whole).is_none() {
                    let chunk = chunk(&id, ContentBlock::Text(TextContent::new(error.message.as_str())));
                    self.peer.update(&self.id, SessionUpdate::AgentMessageChunk(chunk)).await?;
                }
                self.told_end(index);
            }
            Block::Response(_) => self.told_end(index),
            Block::User(user) => {
                let own = self.sent.contains(&user.turn_id);
                if self.told.insert(id.clone(), Told::Whole).is_none() && !own {
                    let content = user.content.clone();
                    self.tell_message(&id, content).await?;
                }
            }
            Block::Steer(steer) => {
                if self.told.insert(id.clone(), Told::Whole).is_none() {
                    let content = steer.content.clone();
                    self.tell_message(&id, content).await?;
                }
            }
            Block::ToolCall(call) => {
                let blobs = self.shard.services().blobs.for_user(self.shard.user());
                let diffs = updates::diffs(&blobs, updates::files(call)).await?;
                let now = updates::tool_call(call, following.commands.get(&call.tool_use_id), diffs);
                let before = match self.told.get(&id) {
                    Some(Told::Tool(digest)) => Some(*digest),
                    _ => None,
                };
                let session = self.id.clone();
                // A call with its diffs and output may be long.
                let message = blocking(move || {
                    let digest: [u8; 32] = Sha256::digest(serialize(&now)).into();
                    if before == Some(digest) {
                        return None;
                    }
                    let update = match before {
                        Some(_) => SessionUpdate::ToolCallUpdate(ToolCallUpdate::from(now)),
                        None => SessionUpdate::ToolCall(now),
                    };
                    Some((digest, serialize(&notification(&session, update))))
                })
                .await?;
                if let Some((digest, message)) = message {
                    self.told.insert(id, Told::Tool(digest));
                    self.peer.send(message).await?;
                }
            }
            // The page hides the rest from the user too, or shows usage the
            // client has no place for.
            _ => {}
        }
        Ok(())
    }

    /// Notes that the client was told the block at `index`, which may end a
    /// turn answering a message this session sent.
    fn told_end(&self, index: usize) {
        let Conversation::Made(Some(following)) = &self.state else {
            return;
        };
        let message = following.blocks[..index].iter().rev().find_map(|block| match block {
            Block::User(user) => Some(&user.turn_id),
            _ => None,
        });
        if let Some(message) = message.filter(|message| self.shown.contains(*message)) {
            let end = following.blocks[index].id();
            self.shard.shown_turns().told(&self.conversation, message, end);
        }
    }

    /// Says that the answer starts over, when a retry took back part of it the
    /// client was told: the protocol cannot take text back.
    async fn tell_retry(&mut self) -> Result<(), Gone> {
        if !self.retry.scheduled || self.retry.dropped.is_empty() {
            return Ok(());
        }
        self.retry = Retry::default();
        let language = self.shard.language().await;
        let line = rust_i18n::t!("acp.answer_restarts", locale = language.tag()).into_owned();
        let chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(line)));
        self.peer.update(&self.id, SessionUpdate::AgentMessageChunk(chunk)).await
    }

    /// Tells the client a message of the user's that it did not send.
    async fn tell_message(&self, id: &BlockId, content: Vec<UserContentBlock>) -> Result<(), Gone> {
        let blobs = self.shard.services().blobs.for_user(self.shard.user());
        for part in updates::user_content(&blobs, &content).await? {
            self.peer.update(&self.id, SessionUpdate::UserMessageChunk(chunk(id, part))).await?;
        }
        Ok(())
    }

    /// Sends the prompt's message: with the conversation's creation when it is
    /// not made yet, else as the page's `send`, queued while a turn runs.
    async fn prompt(&mut self, request: RequestId, params: PromptRequest) -> Result<(), End> {
        let content = match self.shard.acp_content(params.prompt).await {
            Ok(content) => content,
            Err(error) => {
                self.peer.respond(request, Err::<PromptResponse, _>(error)).await?;
                return Ok(());
            }
        };
        let message = TurnId::try_from(uuid::Uuid::new_v4().to_string()).expect("a UUID is not empty");
        let send = SendMessage {
            message_id: message.clone(),
            content,
            comments: Vec::new(),
        };
        if matches!(self.state, Conversation::Draft(_)) {
            return self.first_prompt(request, send).await;
        }
        if matches!(self.state, Conversation::Made(None))
            && let Err(end) = self.follow().await
        {
            if let End::Lost(error) = &end {
                self.peer.respond(request, Err::<PromptResponse, _>(error.clone())).await?;
            }
            return Err(end);
        }
        self.sent.insert(message.clone());
        self.show(&message);
        let LaneAnswer { refused, sent } = self.frame(ClientFrame::Send(send)).await?;
        let taken = sent
            .iter()
            .any(|frame| matches!(frame, ServerFrame::SendResult { message_id, .. } if *message_id == message));
        if taken {
            self.prompts.push_back(Prompting {
                request: request.clone(),
                message,
                stopped: false,
            });
        } else {
            self.unshow(&message);
        }
        let why = refused.iter().chain(&sent).find_map(|frame| match frame {
            ServerFrame::Rejected { refusal, .. } => Some(refusal.clone()),
            ServerFrame::Error { message, code, .. } => {
                let code = code.clone().unwrap_or_else(|| ErrorCode::SendFailed.to_string());
                Some(Refusal::new(code, message.clone()))
            }
            _ => None,
        });
        self.take(sent).await?;
        if !taken {
            self.refused(request, why).await?;
        }
        self.catch_up().await
    }

    /// Makes the conversation with the message, as the page's first send does.
    async fn first_prompt(&mut self, request: RequestId, send: SendMessage) -> Result<(), End> {
        let message = send.message_id.clone();
        self.show(&message);
        let Conversation::Draft(draft) = &self.state else {
            self.unshow(&message);
            return Ok(());
        };
        let answer = match self.shard.make_draft(&self.conversation, draft, send).await {
            Ok(answer) => answer,
            Err(error) => {
                self.unshow(&message);
                self.peer.respond(request, Err::<PromptResponse, _>(error)).await?;
                return Ok(());
            }
        };
        self.state = Conversation::Made(None);
        self.model = self.record().await.ok().and_then(|record| record.model);
        self.sent.insert(message.clone());
        match answer {
            FirstMessageAnswer::Taken => self.prompts.push_back(Prompting {
                request,
                message,
                stopped: false,
            }),
            FirstMessageAnswer::Refused { refusal } => {
                self.unshow(&message);
                self.refused(request, Some(refusal)).await?
            }
        }
        self.follow().await
    }

    /// Answers a prompt whose message the conversation did not take, and logs
    /// it, as a page's lane does.
    async fn refused(&self, request: RequestId, refusal: Option<Refusal>) -> Result<(), Gone> {
        let why = match refusal {
            Some(refusal) => {
                tracing::warn!(
                    event = "message.refused",
                    conversation = %self.conversation,
                    user = %self.shard.user(),
                    frame_kind = "send",
                    code = %refusal.code,
                    cause = %refusal.reason,
                    "a send was refused"
                );
                refusal.reason
            }
            None => "The session did not answer the message".to_owned(),
        };
        self.peer.respond(request, Err::<PromptResponse, _>(failed(why))).await
    }

    /// Cancel is a notification. A refused stop answers the prompts still
    /// waiting for the work, and the close request if there is one. A close
    /// without prompts must not stop work another client sent.
    async fn cancel(&mut self, close: Option<RequestId>) -> Result<(), End> {
        let refusal = if close.is_some() && self.prompts.is_empty() {
            None
        } else {
            match self.stop_prompts().await {
                Ok(refusal) => refusal,
                Err(End::Lost(error)) if close.is_some() => Some(error),
                Err(end) => return Err(end),
            }
        };
        if close.is_some() || refusal.is_some() {
            for prompt in std::mem::take(&mut self.prompts) {
                let result = refusal.clone().map_or_else(|| Ok(PromptResponse::new(StopReason::Cancelled)), Err);
                self.peer.respond(prompt.request, result).await?;
            }
        }
        if let Some(id) = close {
            self.peer.respond(id, refusal.map_or_else(|| Ok(CloseSessionResponse::new()), Err)).await?;
            return Err(End::Closed);
        }
        Ok(())
    }

    /// A prompt still in the queue leaves it and is answered at once. The
    /// others wait for the root and its children, as on the page.
    async fn stop_prompts(&mut self) -> Result<Option<Error>, End> {
        if !matches!(self.state, Conversation::Made(Some(_))) {
            return Ok(None);
        }
        let waited = !self.prompts.is_empty();
        let queued = self.queued();
        for message_id in queued {
            let Some(at) = self.prompts.iter().position(|prompt| prompt.message == message_id) else {
                continue;
            };
            let answer = self.frame(ClientFrame::DequeueMessage { message_id: message_id.clone() }).await?;
            // The queue includes the running turn's first message until it
            // is written. Only a confirmed removal settles a prompt here.
            let removed = answer.sent.iter().any(|frame| {
                matches!(frame, ServerFrame::RemoveResult { id, outcome: RemoveOutcome::Removed, .. } if id == message_id.as_str())
            });
            self.take(answer.sent).await?;
            if !removed {
                continue;
            }
            self.unshow(&message_id);
            if let Some(prompt) = self.prompts.remove(at) {
                self.peer.respond(prompt.request, Ok(PromptResponse::new(StopReason::Cancelled))).await?;
            }
        }
        for prompt in &mut self.prompts {
            prompt.stopped = true;
        }
        let answer = self.frame(ClientFrame::Abort { save_id: None }).await?;
        self.take(answer.sent).await?;
        if waited {
            let answer = self.frame(ClientFrame::AbortSubagents {}).await?;
            let refusal = answer.refused.iter().chain(&answer.sent).find_map(|frame| match frame {
                ServerFrame::Rejected { command: ClientFrameKind::AbortSubagents, refusal, .. } => Some(failed(&refusal.reason)),
                _ => None,
            });
            self.take(answer.sent).await?;
            if refusal.is_some() {
                return Ok(refusal);
            }
        }
        self.catch_up().await?;
        Ok(None)
    }

    async fn configure(&mut self, params: SetSessionConfigOptionRequest) -> Result<SetSessionConfigOptionResponse, Error> {
        let option = &*params.config_id.0;
        let options = match &mut self.state {
            Conversation::Draft(draft) => {
                self.shard.configure_draft(draft, option, params.value).await?;
                self.shard.draft_options(draft).await?
            }
            Conversation::Made(_) => {
                let record = self.shard.set_config_option(&self.conversation, option, params.value).await?;
                self.model = record.model.clone();
                self.shard.config_options(record.model.as_ref()).await?
            }
        };
        Ok(SetSessionConfigOptionResponse::new(options))
    }

    /// Tells the client what changed of the conversation itself: its model,
    /// as another page chose it, and a credential an agent asks for.
    async fn record_changed(&mut self) -> Result<(), Gone> {
        // A conversation deleted meanwhile closes its tree, which ends the
        // session.
        let Ok(record) = self.record().await else {
            return Ok(());
        };
        if record.model != self.model {
            match self.shard.config_options(record.model.as_ref()).await {
                Ok(options) => {
                    self.model = record.model;
                    let update = SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(options));
                    self.peer.update(&self.id, update).await?;
                }
                Err(error) => tracing::warn!(event = "acp.options_unread", conversation = %self.conversation, %error, "a session's options were not read"),
            }
        }
        if record.credential_requests == 0 {
            return Ok(());
        }
        let shard = self.shard.credential_request_shard();
        match jush_backend_credential_requests::read(shard, &self.conversation).await {
            Ok(read) => {
                for request in read.requests {
                    if self.asked.insert(request.id.clone()) {
                        self.tell_asked(&request).await?;
                    }
                }
            }
            Err(error) => tracing::warn!(event = "acp.credential_requests_unread", conversation = %self.conversation, error = &error as &dyn std::error::Error, "a conversation's credential requests were not read"),
        }
        Ok(())
    }

    /// Tells the client to save the credential in the conversation, whose card
    /// takes the secret: ACP has no channel for one.
    async fn tell_asked(&self, request: &CredentialRequest) -> Result<(), Gone> {
        let link = self
            .shard
            .services()
            .public_url
            .get()
            .expect("the backend listens before it serves a request")
            .url()
            .join(&format!("chat/{}", self.conversation))
            .expect("a path joins any HTTP URL");
        let language = self.shard.language().await;
        let message = rust_i18n::t!(
            "acp.credential_request",
            locale = language.tag(),
            name = request.name,
            link = link
        );
        let chunk = ContentChunk::new(ContentBlock::Text(TextContent::new(message.into_owned())))
            .message_id(MessageId::new(request.id.as_str()));
        self.peer.update(&self.id, SessionUpdate::AgentMessageChunk(chunk)).await
    }

    /// The session's messages that still wait in the root's queue, or that its
    /// turn has yet to write.
    fn queued(&self) -> Vec<TurnId> {
        let Some(tree) = self.shard.agent().tree(&self.root) else {
            return Vec::new();
        };
        let (_, agents) = tree.agents();
        agents
            .into_iter()
            .find(|agent| agent.id == self.root)
            .map(|root| {
                root.queue
                    .into_iter()
                    .chain(root.starting)
                    .map(|message| message.id)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Answers the prompts whose turns ended, once the tree is idle or works
    /// for a later message.
    async fn settle(&mut self) -> Result<(), End> {
        if self.prompts.is_empty() {
            return Ok(());
        }
        // What the outbox holds is told before an answer: nothing is awaited
        // between finding it empty and looking at the tree.
        loop {
            self.catch_up().await?;
            let Conversation::Made(Some(following)) = &mut self.state else {
                return Ok(());
            };
            match following.frames.try_recv() {
                Some(outgoing) => self.outgoing(outgoing).await?,
                None => break,
            }
        }
        let Some(tree) = self.shard.agent().tree(&self.root) else {
            return Ok(());
        };
        let Conversation::Made(Some(following)) = &self.state else {
            return Ok(());
        };
        let idle = !tree.works()
            && !self
                .shard
                .subagents()
                .has_live_children_sync(&self.conversation);
        let queued = self.queued();
        let mut answers = Vec::new();
        let mut left = Vec::new();
        let turns = self.turns.borrow();
        let blocks = &following.blocks;
        self.prompts.retain(|prompt| {
            if queued.contains(&prompt.message) {
                return true;
            }
            let turn = turn_of(blocks, &prompt.message);
            let later_turn = turn.is_some_and(|(_, later)| later);
            if !idle && !later_turn {
                return true;
            }
            if turn.is_none() {
                left.push(prompt.message.clone());
            }
            answers.push((prompt.request.clone(), outcome(prompt, turn.map(|(turn, _)| turn), &turns)));
            false
        });
        drop(turns);
        // A message cleared from the queue, as a page may, is answered by no
        // turn.
        for message in &left {
            self.unshow(message);
        }
        for (request, answer) in answers {
            self.peer.respond(request, answer.map(PromptResponse::new)).await?;
        }
        Ok(())
    }
}

/// The blocks of the turn the message `message` started, up to the next
/// message, and whether a next one started; none when the transcript does not
/// hold the message.
fn turn_of<'a>(blocks: &'a [Block], message: &TurnId) -> Option<(&'a [Block], bool)> {
    let started = blocks
        .iter()
        .rposition(|block| matches!(block, Block::User(user) if user.turn_id == *message))?;
    let rest = &blocks[started + 1..];
    let next = rest.iter().position(|block| matches!(block, Block::User(_)));
    Some((&rest[..next.unwrap_or(rest.len())], next.is_some()))
}

/// How the prompt ended: by its turn's `blocks`, none when its message left
/// the transcript, and what the root's events told of `turns`.
fn outcome(prompt: &Prompting, blocks: Option<&[Block]>, turns: &Turns) -> Result<StopReason, Error> {
    if prompt.stopped {
        return Ok(StopReason::Cancelled);
    }
    if let Some(why) = turns.failed.get(&prompt.message) {
        return Err(failed(why));
    }
    // A message that left the transcript was stopped or taken back.
    let Some(blocks) = blocks else {
        return Ok(StopReason::Cancelled);
    };
    match jush_agent_transcript::ended_turn(blocks) {
        Some(Block::Abort(_)) => Ok(StopReason::Cancelled),
        Some(Block::Error(error)) => Err(failed(&error.message)),
        _ => Ok(StopReason::EndTurn),
    }
}

/// The chunk of `content` of the message the block `id` holds.
fn chunk(id: &BlockId, content: ContentBlock) -> ContentChunk {
    ContentChunk::new(content).message_id(MessageId::new(id.as_str()))
}

/// The text of the block `id` that the client was not told, which it is now
/// taken to be told.
fn untold(told: &mut HashMap<BlockId, Told>, id: &BlockId, text: &str) -> Option<ContentChunk> {
    let length = match told.get(id) {
        Some(Told::Text(length)) => *length,
        _ => 0,
    };
    let rest = text.get(length..).filter(|rest| !rest.is_empty())?;
    told.insert(id.clone(), Told::Text(text.len()));
    Some(chunk(id, ContentBlock::Text(TextContent::new(rest))))
}
