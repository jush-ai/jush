//! One agent's session: a cloneable handle over the session's state.
//!
//! One worker task changes the state by running one action at a time, while
//! commands from the connection change it between the worker's awaits. The
//! worker, the persister, the tasks that watch the commands that report to the
//! session and every command change the state only through
//! [`SessionShared::update`].
//!
//! The closure it takes is synchronous and ends before any await. Each
//! change's events reach the listeners after the state is released.
//! The core compares each waiting collection only after mutable access.
//! Streaming more text doesn't walk the queues or copy waiting input.
//!
//! ```text
//!   connection
//!      |  actions, steers, abort          ^  SessionEvent, once a change
//!      v                                  |  is complete
//!   AgentSession (worker, persister) -----'
//!      |
//!      +--> SessionRuntime (the node: prompts, context, tools, admission)
//!      +--> ProviderRuntime (one request at a time)
//!      '--> SessionStore (checkpoint saves, blobs)
//! ```
//!
//! The session knows no product and no plugin. Its node's [`SessionRuntime`]
//! answers what it needs, and a tool never reaches into the session.
//!
//! A session runs a tool only through the tool-call contract it defines
//! (`ToolInvocation`, `ToolOutcome`, `ToolEffect`, `ToolFailure`), which the
//! tools implement.
//!
//! # Status and queue
//!
//! The phase, the visible queue and whether the session has settled are derived
//! from one status and the waiting actions; no second flag records them.
//!
//! - Idle means the action's last save returned and no other action
//!   started. A failed save leaves changes in the session. Only the save
//!   order can say whether the store has caught up.
//! - A send is never refused for being busy: it waits in the queue, and its
//!   message id makes a repeated send harmless.
//! - `retry`, `resume` and `compact` need an idle session.
//! - While an edit is prepared, the session refuses sends, agent messages and
//!   command reports, and a model switch waits for it, so the edit never
//!   discards one. A steer waits for the edit's turn, as it waits for any.
//! - A steer is never refused while the session is open: one no model's turn
//!   takes opens the next turn.
//!
//! # Taking input
//!
//! `core::mail` commits an ordinary agent message in the checkpoint queue
//! before publishing it to the session. Rejecting it leaves nothing for
//! another turn to take. An assignment append, report, requested reply
//! or product notice keeps its own recovery rules.
//!
//! The worker asks `turn::opening` to send, continue, retry, resume, or
//! edit. Only the turn module can enter its request loop. A new action
//! must account for work already in the history, not just what the loop
//! takes from the queue. The loop names the boundary it reached.
//! `core::intake` requires assignment admission for a member's requested
//! reply, checks the address again after admission, takes input in one
//! state change and saves what must survive before the model sees it.
//! Closing a turn can also record input, but starts no request. Stop needn't
//! wait for that save.
//!
//! A timer identifies a failure. An owned turn must recover the original
//! opening from its checkpoint and obtain admission before rewriting it.
//! Saving mail while admission is pending does not start a new turn.
//!
//! # Cancellation
//!
//! A turn races provider streams, tools, backoff sleeps and admission waits
//! against its cancellation token and drops them. Stop needn't wait for a
//! reply check after withdrawal. A hold that can still record a reply
//! checks its address at the stop. An unchecked reply waits even if an
//! older failed turn could take it without running an action. Only its
//! own admitted opening goes ahead of the queue on recovery. No
//! cancellation races a store save. The stopping page gets the result
//! before the closing save. A separate check follows that stop, not the
//! session's latest change or its next idle phase.
//!
//! Work that must outlive its waiter is owned by a task of the session, never
//! by the waiting future.

/// Logs one line in the session's span, which holds its conversation, node
/// and user, unless the session is a copy that only summarizes: its work is
/// its session's, and a line of its own would say it twice. The first
/// argument is the core, the second the level.
macro_rules! session_log {
    ($core:expr, $level:ident, $($line:tt)+) => {
        if !$core.one_request {
            tracing::$level!(parent: &$core.span, $($line)+);
        }
    };
}

mod ahead;
mod breakdown;
mod bus;
mod cancel;
mod compaction;
mod core;
mod editing;
mod input;
mod media;
mod persist;
mod reports;
mod retry;
mod runtime;
mod turn;
mod window;
mod worker;

/// What a session's tests compare its requests with (feature `testing`).
#[cfg(feature = "testing")]
pub mod testing {
    pub use crate::compaction::COMPACTION_SUMMARY_INSTRUCTION;
}

use tracing::Instrument as _;
use std::{
    cell::RefCell,
    collections::HashSet,
    future::Future,
    pin::Pin,
    rc::{Rc, Weak},
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use jush_agent_store::{
    Checkpoint, CheckpointUpdate, ExecutionInput, Kind, RunningCommand, SessionStore, StoreError, media::HeldMedia,
};
use jush_agent_transcript::{
    Earlier, ForkEnd, IdSource, TranscriptLog, last_answer, last_failure, nothing_to_clear,
};
use jush_conversation_lane_protocol::{AbortResult, AgentCode, Refusal, RequestOutput, TranscriptPatch, Version};
use jush_provider_common::{Ahead, ProviderFailure, ProviderRuntime, RequestLimits};
use jush_shared_gates::SerialGate;
use jush_shared_types::{Attribution, Labels, MessageComment,
    SentBy, Block, BlockId, Clock, ContextUsage, ErrorBlock, ModelSelection, NodeId, PendingCall,
    PendingSteer, PictureCopy, ProviderErrorDiagnostics, QueuedMessage, SessionPhase, ShellToolView, ShellViewStatus,
    TextBlock, Timestamp, ToolResultContentBlock, ToolView, TurnId, UserContentBlock,
};
use schemars::JsonSchema;
use serde::Serialize;
use tokio::sync::{Notify, oneshot, watch};
use tokio_util::task::AbortOnDropHandle;

pub use compaction::{CompactionConfig, compaction_refusal, token_threshold};
pub use editing::ForkError;
pub use input::Notice;
pub use jush_agent_transcript::AskedEnd;
pub use persist::StopSave;
pub use editing::{
    Edit, EditCheck, EditComment, EditContent, EditError, EditSubmission, ForkSeed, accepted, edit_digest, fork_seed, regenerate_digest,
};
pub use retry::RetryPolicy;
pub use window::{LatestPage, latest_page};
pub use runtime::{
    Arrival, Arrived, CallCommand, CommandLook, ContextMeta, InputDecision, InputOwner, InputPolicy, NewContext, PromptLayer, RunningWork, SeenContext, SessionRuntime, StartedCommand, SystemPrompt, TurnAdmission, TurnSource,
    StepOutcomes, ToolEffect, ToolFailure, ToolInvocation, ToolOutcome,
};

use self::{
    bus::EventBus,
    cancel::TurnCancel,
    core::{AbortStep, ActionKind, CoreParts, ProviderSlot, Resume, SessionCore},
    input::InputQueue,
    reports::Watched,
};

/// How long a command that is not a service prints nothing before it
/// wakes its node, once (`crates/agent-session/src/reports.rs`).
pub const SILENCE_LIMIT: Duration = Duration::from_secs(600);

/// How a session saves, retries and compacts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionConfig {
    /// How long after the first unsaved change a save starts.
    pub persist_interval: Duration,
    /// How long a command that is not a service prints nothing before
    /// it wakes its node, once (`crates/agent-session/src/reports.rs`).
    pub silence: Duration,
    pub retry: RetryPolicy,
    pub compaction: CompactionConfig,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            persist_interval: Duration::from_secs(1),
            silence: SILENCE_LIMIT,
            retry: RetryPolicy::default(),
            compaction: CompactionConfig::default(),
        }
    }
}

/// What a session is built with besides its state: its node's runtime, its
/// checkpoint store, and where identities and times come from.
pub struct SessionDeps {
    pub runtime: Rc<dyn SessionRuntime>,
    pub store: Rc<dyn SessionStore>,
    pub ids: Rc<dyn IdSource>,
    pub clock: Arc<dyn Clock>,
    pub config: SessionConfig,
}

/// A new session's state.
pub struct SessionInit {
    pub id: NodeId,
    pub model: ModelSelection,
    pub runtime: Box<dyn ProviderRuntime>,
}

/// What a restored session hands back for its node to decide on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Continuation {
    /// The checkpoint says a turn was running: the process died in it, or
    /// dispose stopped it.
    pub interrupted: bool,
    /// The owner may already have committed an opening from the checkpoint.
    pub first_input: Option<ExecutionInput>,
    /// The messages queued in the checkpoint, in order.
    pub queued: Vec<QueuedMessage>,
    /// The same commands that matched the interrupted calls. The node
    /// takes them up before the session starts watching them.
    pub running: Vec<RunningCommand>,
}

/// A change of the model selection, with the runtime it needs when its
/// model belongs to another provider.
pub struct ModelSwitch {
    pub model: Box<ModelSelection>,
    /// A new runtime when the model belongs to another provider than the
    /// selection before it.
    pub runtime: Option<Box<dyn ProviderRuntime>>,
}

impl std::fmt::Debug for ModelSwitch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModelSwitch")
            .field("model", &self.model)
            .field("runtime", &self.runtime.is_some())
            .finish()
    }
}

impl ModelSwitch {
    /// Closes the runtime of a switch that no session took.
    pub async fn discard(self) {
        if let Some(mut runtime) = self.runtime {
            runtime.close().await;
        }
    }
}

/// The transcript at one moment, with its version: its blocks from the
/// position `start` on.
#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptSnapshot {
    pub start: usize,
    pub blocks: Vec<Block>,
    pub version: Version,
    /// The versions at each place that holds more than one.
    pub versions: std::collections::BTreeMap<usize, jush_conversation_lane_protocol::Versions>,
}

/// How an action ended when it did not fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionEnd {
    Completed,
    /// It was stopped; one that had written into the transcript recorded
    /// the stop.
    Aborted,
    /// It left the queue without running: dequeued, cleared, stopped or
    /// turned into a steer.
    Dropped,
    /// Dispose kept it queued in the final checkpoint.
    Detached,
    /// A message whose id the session already knew.
    Duplicate,
}

pub(crate) type ActionResult = Result<ActionEnd, Box<ErrorReport>>;

type ActionReply = oneshot::Sender<ActionResult>;

/// Identifies one running action across a wait. A retry takes over the
/// original turn ID after the rewind, but keeps its own cancellation.
pub struct ActiveTurn(Rc<TurnCancel>);

impl PartialEq for ActiveTurn {
    fn eq(&self, other: &Self) -> bool { Rc::ptr_eq(&self.0, &other.0) }
}

/// Resolves when an admitted action ends. Dropping it does nothing.
pub struct ActionHandle(oneshot::Receiver<ActionResult>);

impl ActionHandle {
    fn channel() -> (ActionReply, Self) {
        let (reply, receiver) = oneshot::channel();
        (reply, Self(receiver))
    }

    fn ended(end: ActionEnd) -> Self {
        let (reply, handle) = Self::channel();
        // The receiver is in hand, so the send cannot fail.
        let _ = reply.send(Ok(end));
        handle
    }
}

impl Future for ActionHandle {
    type Output = ActionResult;

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<ActionResult> {
        // A reply dropped unanswered belongs to a session that went away.
        Pin::new(&mut self.0)
            .poll(context)
            .map(|answer| answer.unwrap_or(Ok(ActionEnd::Detached)))
    }
}

/// Why a session refused an action or a change.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AdmissionError {
    #[error("The agent session is closed")]
    Closed,
    #[error("A message edit is being prepared")]
    Editing,
}

impl AdmissionError {
    /// The refusal as the page words it.
    pub fn refusal(&self) -> Refusal {
        let code = match self {
            Self::Closed => AgentCode::SessionClosed,
            Self::Editing => AgentCode::EditInProgress,
        };
        Refusal::new(code, self.to_string())
    }
}

/// Why a steer was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SteerError {
    #[error("The session is closed")]
    Closed,
    /// Its id names another block of the conversation, as a tool call's.
    #[error("The steer's id belongs to another block of the conversation")]
    Conflict,
}

impl SteerError {
    /// The refusal as the page words it.
    pub fn refusal(&self) -> Refusal {
        let code = match self {
            Self::Closed => AgentCode::SessionClosed,
            Self::Conflict => AgentCode::FrameFailed,
        };
        Refusal::new(code, self.to_string())
    }
}

/// The coordinator's exclusive turn for the conversation receiving work.
pub type InputPermit = jush_shared_gates::KeyedPermit<NodeId>;

/// Whether an admitted agent message woke the session (or queued into a
/// running turn) or was held in the transcript of a failed turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentMessageDelivery {
    /// Queued into a running turn or opened a new continuation turn.
    Woke,
    /// Written into the last failed turn, whose failure has not passed yet.
    HeldByFailure,
}

/// What a failed turn that took input while it waited does once its failure
/// has passed ([`AgentSession::failure_passed`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TakenInput {
    /// The turn goes on with it.
    GoesOn,
    /// It stays for what arrives next, as for a turn that failed long before
    /// its conversation opened.
    Stays,
}

/// Why an agent message was refused (`crates/agent-session/src/input.rs`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AgentMessageError {
    #[error("Agent message recipient does not match this session")]
    Recipient,
    #[error("Agent message id already belongs to different content")]
    DifferentContent,
    #[error("Agent message id conflicts with another input")]
    Conflict,
    #[error("The agent message is invalid: {0}")]
    Invalid(String),
    #[error("The agent session is closed")]
    Closed,
    #[error("A message edit is being prepared")]
    Editing,
    /// The session could not check or save the message.
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// Why a checkpoint could not be restored.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RestoreError {
    #[error("The checkpoint's waiting input is invalid: {0}")]
    Input(String),
    #[error("The checkpoint's edit receipts repeat operation {0}")]
    Edits(String),
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// A failure as clients see it: the frame an `error` event becomes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorReport {
    pub message: String,
    pub code: Option<String>,
    pub diagnostics: Option<ProviderErrorDiagnostics>,
}

impl From<&ProviderFailure> for ErrorReport {
    fn from(failure: &ProviderFailure) -> Self {
        Self {
            message: failure.message.clone(),
            code: failure.code.as_ref().map(|code| code.as_str().to_owned()),
            diagnostics: failure.diagnostics.as_deref().cloned(),
        }
    }
}

impl From<StoreError> for ErrorReport {
    fn from(error: StoreError) -> Self {
        Self::agent(AgentCode::SaveFailed, error.to_string())
    }
}

impl ErrorReport {
    /// A failure of the agent's own, which `code` names to the page and
    /// `message` says in English.
    pub fn agent(code: AgentCode, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: Some(code.to_string()),
            diagnostics: None,
        }
    }
}

/// A change of a session, reported once it is complete.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionEvent {
    /// One batch of patches, with the version of the transcript after it.
    TranscriptChanged {
        patches: Vec<TranscriptPatch>,
        version: Version,
    },
    PhaseChanged {
        phase: SessionPhase,
    },
    QueueChanged {
        queue: Vec<QueuedMessage>,
    },
    /// The estimate of the next request after a response, a compaction
    /// pass or an action.
    ContextUsageChanged {
        usage: ContextUsage,
    },
    /// The human steers waiting for a boundary changed.
    PendingSteersChanged {
        pending_steers: Vec<PendingSteer>,
    },
    /// The message the running turn started with, which it has not written
    /// yet, changed: none once its `user` block is written or the turn ends.
    StartingChanged {
        starting: Option<QueuedMessage>,
    },
    /// The calls the model is writing changed.
    PendingCallsChanged {
        pending_calls: Vec<PendingCall>,
    },
    /// The node began to wait for the model's answer, with how long it has
    /// waited, or its wait ended.
    WaitingChanged {
        waited_ms: Option<u64>,
    },
    /// The output of the turn's latest request changed: it started, it
    /// streamed more, it ended, or the turn ended, which leaves none.
    ///
    /// A hold of the turn's end never holds it (`bus`): the response's own
    /// count goes out when the response ends.
    OutputChanged {
        output: Option<RequestOutput>,
    },
    /// A transient provider failure is retried after `delay_ms`.
    RetryScheduled {
        attempt: u32,
        delay_ms: u64,
        code: Option<String>,
        diagnostics: Option<ProviderErrorDiagnostics>,
    },
    /// A failed turn or a failed save.
    Error {
        report: ErrorReport,
    },
    /// An action failed for good, after its checkpoint was saved.
    ActionFailed {
        report: ErrorReport,
    },
    /// When the session compacts while idle changed: an answered request
    /// set it, or none when it fails a condition, and a compaction ends it.
    IdleCompactionDue {
        due: Option<IdleCompactionDue>,
    },
}

/// When a session compacts while idle, shortly before its prompt cache
/// expires, with the lifetime of that cache and the tokens the request
/// carried, input and cache alike, which the product compares with the
/// user's minimums.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdleCompactionDue {
    pub at: Timestamp,
    pub lifetime: std::time::Duration,
    pub carried: u64,
}

impl IdleCompactionDue {
    /// When the cache expires: the rest of its lifetime after `at`. A
    /// compaction after it would read the whole history uncached.
    pub fn expires_at(&self) -> Timestamp {
        let before = self.lifetime * compaction::IDLE_COMPACTION_SHARE.0 / compaction::IDLE_COMPACTION_SHARE.1;
        let rest = i64::try_from((self.lifetime - before).as_millis()).unwrap_or(i64::MAX);
        Timestamp::from_millisecond(self.at.as_millisecond().saturating_add(rest)).unwrap_or(self.at)
    }
}

/// Why an action's body ended early.
pub(crate) enum TurnError {
    /// The action was stopped: by the user, or by dispose.
    Cancelled,
    /// The action failed: a provider's run, a save it waited for, or what it
    /// was asked to do, such as a retry without an input turn.
    Failed(Box<ErrorReport>),
}

impl TurnError {
    /// The action cannot do what it was asked, for `code`.
    pub(crate) fn refused(code: AgentCode, message: impl Into<String>) -> Self {
        Self::Failed(Box::new(ErrorReport::agent(code, message)))
    }
}

impl From<StoreError> for TurnError {
    fn from(error: StoreError) -> Self {
        Self::Failed(Box::new(error.into()))
    }
}

/// The event that can resume an idle root. A timer can identify a
/// failure, never choose an assignment or turn a resume into a wake.
pub enum AutomaticResume<'a> {
    AtRetry(&'a BlockId),
    AfterRestart(&'a str),
}

/// Whether the session will do anything more by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settle {
    /// An action runs or waits.
    Busy,
    Settled,
    /// Disposed: nothing will ever run again.
    Closed,
}

/// What the tree watches a session for: whether it acts, and what could
/// make it act later.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    pub settle: Settle,
    /// An agent message or a command report waits for a boundary.
    pub input: bool,
    /// The session still watches a command, including a service, for its
    /// end report. The command may have exited before the result is readable.
    pub commands: bool,
    /// One of those commands is not a service: its end is what the session
    /// waits for, where one that runs until stopped is not waited for.
    pub awaited: bool,
    /// A turn runs that nothing has stopped. One that ended or was stopped
    /// still saves its end for a moment, during which the session acts and
    /// may begin the next.
    pub turn_goes_on: bool,
}

/// What a session is doing, not the phase that `phase` frames carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Execution {
    Idle,
    ProviderStreaming,
    ToolExecuting,
    Compacting,
    /// The action ended and its checkpoint is being saved.
    Finalizing,
    /// Idle while commands it started, or its children, still run.
    Waiting,
}

impl Execution {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::ProviderStreaming => "provider_streaming",
            Self::ToolExecuting => "tool_executing",
            Self::Compacting => "compacting",
            Self::Finalizing => "finalizing",
            Self::Waiting => "waiting",
        }
    }
}

/// Ends a listener's subscription when dropped.
pub struct Subscription {
    session: Weak<SessionShared>,
    id: u64,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(session) = self.session.upgrade() {
            session.bus.unsubscribe(self.id);
        }
    }
}

pub(crate) struct SessionShared {
    core: RefCell<SessionCore>,
    bus: EventBus,
    /// The one order of saves, history rewrites and edit commits: a save that
    /// started finishes before the next one starts.
    persist_gate: SerialGate,
    status: watch::Sender<Status>,
    /// What ends a shell call's window early: the user's send now
    /// (`crates/agent-tools/src/lib.rs`).
    send_now: watch::Sender<bool>,
    /// How many inputs arrived, which move a shell call's command to the
    /// background once it has run a while (`crates/agent-tools/src/lib.rs`).
    arrivals: watch::Sender<u64>,
    /// Wakes the worker when an action starts.
    work: Rc<Notify>,
    /// Wakes the persister when a change makes a save due.
    persist_wake: Rc<Notify>,
    /// Tells a waiting fork that the runtime is back in its slot.
    runtime_returned: Notify,
    runtime: Rc<dyn SessionRuntime>,
    store: Rc<dyn SessionStore>,
    ids: Rc<dyn IdSource>,
    config: SessionConfig,
    /// What the session's tasks and lines log in (`SessionRuntime::log_span`).
    span: tracing::Span,
    worker: RefCell<Option<AbortOnDropHandle<()>>>,
    persister: RefCell<Option<AbortOnDropHandle<()>>>,
}

impl SessionShared {
    /// Changes the state in one synchronous step, then does what the change
    /// asked for: wakes the worker or the persister, publishes the
    /// session's status, and delivers the change's events.
    fn update<R>(&self, change: impl FnOnce(&mut SessionCore) -> R) -> R {
        let (result, effects, send_now, arrivals) = {
            let mut core = self.core.borrow_mut();
            let result = change(&mut core);
            (result, core.take_effects(), core.send_now_pending(), core.arrivals())
        };
        self.send_now.send_if_modified(|published| {
            let changed = *published != send_now;
            *published = send_now;
            changed
        });
        self.arrivals.send_if_modified(|published| {
            let changed = *published != arrivals;
            *published = arrivals;
            changed
        });
        if effects.wake_worker {
            self.work.notify_one();
        }
        if effects.save {
            self.persist_wake.notify_one();
        }
        self.status.send_if_modified(|status| {
            let changed = *status != effects.status;
            *status = effects.status;
            changed
        });
        self.bus.deliver(effects.events);
        result
    }

    fn read<R>(&self, look: impl FnOnce(&SessionCore) -> R) -> R {
        look(&self.core.borrow())
    }

    fn emit(&self, event: SessionEvent) {
        self.update(|core| core.outbox.push(event));
    }

    /// Holds the events of the changes from now on until `release_events`.
    ///
    /// A response that requested no tool may have ended the turn. That end
    /// reaches clients as one change: the response's last text with the phase
    /// that goes idle after the closing save.
    fn hold_events(&self) {
        self.bus.hold();
    }

    /// Delivers the events held, then each change's as it completes.
    fn release_events(&self) {
        self.bus.release();
    }

    /// Puts a run's runtime back in its slot.
    fn return_runtime(&self, runtime: Box<dyn ProviderRuntime>) {
        self.update(|core| core.provider = ProviderSlot::Held(runtime));
        self.runtime_returned.notify_waiters();
    }
}

/// The immediate answer to Stop, and a save to check only if it stopped something.
pub struct Stopped {
    pub result: AbortResult,
    pub save: Option<StopSave>,
}

impl Stopped {
    /// A member that changed turns while Stop waited had no target either.
    pub fn nothing(can_abort_again: bool) -> Self {
        Self { result: AbortResult { target: None, can_abort_again, given_back: None }, save: None }
    }
}

/// A handle over one agent's session; clones share it.
#[derive(Clone)]
pub struct AgentSession {
    shared: Rc<SessionShared>,
}

/// A session that is not kept alive by whoever holds it, such as a question
/// still out about one of its blocks.
#[derive(Clone)]
pub struct WeakSession(std::rc::Weak<SessionShared>);

impl WeakSession {
    pub fn upgrade(&self) -> Option<AgentSession> {
        self.0.upgrade().map(|shared| AgentSession { shared })
    }
}

impl AgentSession {
    pub fn downgrade(&self) -> WeakSession {
        WeakSession(Rc::downgrade(&self.shared))
    }

    /// Keeps `files` with the complete text `id` as which of its code spans
    /// name files on the conversation's device
    /// (`crates/agent-server/src/node/reply_files.rs`): once, and only while
    /// the window holds the text.
    pub fn keep_code_files(&self, id: &BlockId, files: Vec<jush_shared_types::CodeFile>) {
        self.shared.update(|core| core.keep_code_files(id, files));
    }

    /// The texts of the window with a picture whose copy is still being made,
    /// as a node that stopped in the middle of copying finds them when it
    /// starts. Only those texts are copied out of the window.
    pub fn unsettled_pictures(&self) -> Vec<TextBlock> {
        self.shared.read(|core| {
            core.transcript
                .blocks()
                .iter()
                .filter_map(|block| match block {
                    Block::Text(text)
                        if text.pictures.iter().flatten().any(|picture| picture.copy == PictureCopy::Copying) =>
                    {
                        Some(text.clone())
                    }
                    _ => None,
                })
                .collect()
        })
    }

    /// Settles the picture the text `id` names by `target`, whose copy was
    /// being made, as `copy`.
    pub fn settle_picture(&self, id: &BlockId, target: &str, copy: PictureCopy) {
        self.shared.update(|core| core.settle_picture(id, target, copy));
    }

    /// A new session with an empty transcript; its node's first checkpoint is
    /// already in the store.
    pub fn create(init: SessionInit, deps: SessionDeps) -> Self {
        let transcript = TranscriptLog::new(Vec::new(), deps.ids.clone(), deps.clock.clone());
        let parts = CoreParts {
            id: init.id,
            model: init.model,
            provider: init.runtime,
            transcript,
            media: HeldMedia::default(),
            tools: deps.runtime.tools(),
            inputs: InputQueue::default(),
            watched: Watched::default(),
            edits: Vec::new(),
            account: None,
            turn_speed: None,
            progress: None,
            one_request: false,
            request_turn: None,
            ids: deps.ids.clone(),
            clock: deps.clock.clone(),
            runtime: deps.runtime.clone(),
        };
        Self::start(SessionCore::new(parts), deps)
    }

    /// A session from its checkpoint.
    ///
    /// A tool call still marked executing completes as interrupted and never
    /// runs again. A command the call registered reports to the node even
    /// if it has already left `running`, the commands still to take up.
    ///
    /// The restored session:
    ///
    /// - is idle;
    /// - watches its commands again at [`Self::wake`];
    /// - hands back its commands, queue and whether a turn was interrupted.
    ///
    /// Waiting input arrives only once the restored hold is in place, before
    /// any watch starts:
    ///
    /// - A root's interrupted turn ends with its interruption record, which
    ///   holds what arrives as any failed root's turn does.
    /// - An owner can hold a session until it checks its work or the next
    ///   action starts.
    ///
    /// The session holds the checkpoint's window. Of a checkpoint that holds
    /// its whole path, such as a Fork's seed, it holds the blocks from its last
    /// `compaction_boundary` or `clear` on. It reads what it keeps of the
    /// blocks before from the store.
    pub async fn restore(
        checkpoint: Checkpoint,
        id: NodeId,
        runtime: Box<dyn ProviderRuntime>,
        deps: SessionDeps,
        running: Vec<RunningCommand>,
    ) -> Result<(Self, Continuation), RestoreError> {
        let Checkpoint {
            state,
            start,
            transcript,
            versions,
        } = checkpoint;
        check_restored_input(&id, &transcript, &state.agent_inputs)?;
        for input in &state.agent_inputs {
            if start > 0 && deps.store.position(&input.message.id).await?.is_some() {
                return Err(RestoreError::Input(format!("agent message {} is not unique", input.message.id)));
            }
        }
        let earlier = match start {
            0 => Earlier::default(),
            start => Earlier::read(&*deps.store, start).await?,
        };
        let mut operations = HashSet::new();
        if let Some(receipt) = state
            .edits
            .iter()
            .find(|receipt| !operations.insert(receipt.operation_id.as_str()))
        {
            return Err(RestoreError::Edits(receipt.operation_id.to_string()));
        }
        let mut transcript = TranscriptLog::new(transcript, deps.ids.clone(), deps.clock.clone())
            .with_versions(versions)
            .starting_at(start, earlier);
        // Every row it holds is stored.
        transcript.release_before(transcript.replay_start());
        let interrupted_calls = transcript.pending_tool_calls();
        let watched = Watched::restored(&state.watches, &interrupted_calls);
        for call in interrupted_calls {
            let command = call.command.as_ref();
            core::log_interrupted(&deps.runtime.log_span(), &id, None, &call, &core::CallEnd::Crashed, command);
            let text = core::interrupted_text(&core::CallEnd::Crashed, command);
            let view = call.command.map(|command| {
                ToolView::Shell(ShellToolView::named(command, ShellViewStatus::Running))
            });
            transcript.complete_tool_call(
                &call.tool_use_id,
                vec![ToolResultContentBlock::Text { text }],
                true,
                view,
            );
        }
        let interrupted = state.phase != SessionPhase::Idle;
        let current = deps.runtime.current_model(&state.model).await;
        let parts = CoreParts {
            id,
            model: state.model,
            provider: runtime,
            transcript,
            media: HeldMedia::default(),
            tools: deps.runtime.tools(),
            inputs: InputQueue::restored(state.agent_inputs, state.reports, state.next_turn_reports),
            watched,
            edits: state.edits,
            account: state.account,
            turn_speed: state.turn_speed,
            progress: state.progress,
            one_request: false,
            request_turn: None,
            ids: deps.ids.clone(),
            clock: deps.clock.clone(),
            runtime: deps.runtime.clone(),
        };
        let continuation = Continuation { interrupted, first_input: None, queued: state.queue, running };
        let user_recovers = deps.runtime.user_recovers_turns();
        let session = Self::start(SessionCore::new(parts), deps);
        // The rows the store holds are current; the completed calls mark
        // theirs, and an interruption record its own, for the next save. The
        // model takes the facts its entry states now, as before a request.
        session.shared.update(|core| {
            core.adopt_facts(&[current]);
            if !user_recovers {
                core.hold();
            } else if interrupted {
                core.record_interruption();
            }
            core.note_restored_failure();
            core.commit();
        });
        Ok((session, continuation))
    }

    fn start(core: SessionCore, deps: SessionDeps) -> Self {
        let span = core.span.clone();
        let status = core.published_status();
        let send_now = core.send_now_pending();
        let arrivals = core.arrivals();
        let shared = Rc::new(SessionShared {
            core: RefCell::new(core),
            bus: EventBus::default(),
            persist_gate: SerialGate::new(),
            status: watch::Sender::new(status),
            send_now: watch::Sender::new(send_now),
            arrivals: watch::Sender::new(arrivals),
            work: Rc::new(Notify::new()),
            persist_wake: Rc::new(Notify::new()),
            runtime_returned: Notify::new(),
            runtime: deps.runtime,
            store: deps.store,
            ids: deps.ids,
            config: deps.config,
            span: span.clone(),
            worker: RefCell::new(None),
            persister: RefCell::new(None),
        });
        // The session's work logs in its own span, never in the request that
        // happened to start it, which ended long before most of the work.
        let worker = tokio::task::spawn_local(
            worker::run(Rc::downgrade(&shared), shared.work.clone()).instrument(span.clone()),
        );
        let persister = tokio::task::spawn_local(
            persist::run(
                Rc::downgrade(&shared),
                shared.persist_wake.clone(),
                deps.config.persist_interval,
            )
            .instrument(span),
        );
        *shared.worker.borrow_mut() = Some(AbortOnDropHandle::new(worker));
        *shared.persister.borrow_mut() = Some(AbortOnDropHandle::new(persister));
        Self { shared }
    }

    /// A new node's first checkpoint: its state row, with no blocks.
    pub fn first_checkpoint(&self) -> CheckpointUpdate {
        self.shared.read(|core| CheckpointUpdate {
            state: core.checkpoint_state(),
            withdrawn_schedules: Vec::new(),
            changed_blocks: Vec::new(),
            block_count: 0,
            moved_from: None,
            version: false,
        })
    }

    pub fn id(&self) -> NodeId {
        self.shared.read(|core| core.id.clone())
    }

    pub fn phase(&self) -> SessionPhase {
        self.shared.read(SessionCore::phase)
    }

    /// How long the node has waited for the model's answer, while it
    /// waits.
    pub fn waited_ms(&self) -> Option<u64> {
        self.shared.read(SessionCore::waited_ms)
    }

    /// The output of the turn's latest request, while a turn runs.
    pub fn request_output(&self) -> Option<RequestOutput> {
        self.shared.read(SessionCore::request_output)
    }

    /// Waits until no action runs or waits.
    pub async fn settled(&self) {
        let mut status = self.shared.status.subscribe();
        // The sender lives in the session this handle keeps alive.
        let _ = status
            .wait_for(|status| status.settle != Settle::Busy)
            .await;
    }

    /// The model selection current now.
    pub fn model(&self) -> ModelSelection {
        self.shared.read(|core| core.model.clone())
    }

    /// What the vendor of the model current now takes in one request.
    pub fn request_limits(&self) -> RequestLimits {
        self.shared.read(|core| core.request_limits())
    }

    /// Whether a picture may enter the transcript as WebP, for the model
    /// current now.
    pub fn reads_webp(&self) -> bool {
        self.shared.read(|core| core.request_limits().reads_webp(&core.model.model))
    }

    /// The transcript's version, without copying its blocks.
    pub fn transcript_version(&self) -> Version {
        self.shared.read(|core| core.transcript.version())
    }

    /// Whether a message of the user's was ever written into the transcript.
    pub fn has_messages(&self) -> bool {
        self.shared.read(|core| {
            // Blocks a compaction let go of followed a message.
            core.transcript.start() > 0
                || core.transcript.blocks().iter().any(|block| matches!(block, Block::User(_)))
        })
    }

    /// The blocks the session holds at one moment, its window, with its
    /// version: the whole transcript while no compaction let go of the
    /// blocks before it.
    pub fn transcript(&self) -> TranscriptSnapshot {
        self.shared.read(|core| TranscriptSnapshot {
            start: core.transcript.start(),
            blocks: core.transcript.blocks().to_vec(),
            version: core.transcript.version(),
            versions: core.transcript.versions().clone(),
        })
    }

    /// The whole transcript at one moment, the blocks before the window
    /// read from the store: for a reading of the whole history, which holds
    /// it no longer than it needs it.
    pub async fn history(&self) -> Result<TranscriptSnapshot, StoreError> {
        let snapshot = |core: &SessionCore, earlier: jush_agent_store::Rows| {
            let mut blocks = earlier.blocks;
            blocks.extend_from_slice(core.transcript.blocks());
            let mut versions = earlier.versions;
            versions.extend(core.transcript.versions().iter().map(|(at, held)| (*at, *held)));
            TranscriptSnapshot {
                start: 0,
                blocks,
                version: core.transcript.version(),
                versions,
            }
        };
        if self.shared.read(|core| core.transcript.start()) == 0 {
            return Ok(self.shared.read(|core| snapshot(core, Default::default())));
        }
        let _turn = self.shared.persist_gate.acquire().await;
        let start = self.shared.read(|core| core.transcript.start());
        let earlier = self.shared.store.blocks(0..start).await?;
        Ok(self.shared.read(|core| snapshot(core, earlier)))
    }

    /// Reads the session's window: the blocks it holds, by their
    /// positions on the path, and what it keeps of those before.
    pub fn with_window<R>(&self, look: impl FnOnce(&TranscriptLog) -> R) -> R {
        self.shared.read(|core| look(&core.transcript))
    }

    /// The session's latest `count` blocks, a page at most, in their light
    /// form, read from the window as it is now, with the version the window
    /// is at.
    pub fn latest_page(&self, count: usize) -> LatestPage {
        window::latest(&self.shared, count)
    }

    /// The plugin whose message is the latest the user or a plugin sent this
    /// agent, as the message names it.
    ///
    /// Every turn it starts or that continues from it works for that message,
    /// until the user writes again, in a message or a steer. None when the
    /// user's own is the latest, or neither came.
    pub fn plugin_input(&self) -> Option<SentBy> {
        self.shared.read(|core| core.transcript.user_input().flatten())
    }

    pub fn queued_messages(&self) -> Vec<QueuedMessage> {
        self.shared.read(SessionCore::queued_messages)
    }

    /// The steers accepted and not yet written.
    pub fn pending_steers(&self) -> Vec<PendingSteer> {
        self.shared.read(SessionCore::pending_steers)
    }

    /// The message the running turn started with, until its `user` block is
    /// written.
    pub fn starting(&self) -> Option<QueuedMessage> {
        self.shared.read(|core| core.starting().cloned())
    }

    /// The calls the model is writing.
    pub fn pending_calls(&self) -> Vec<PendingCall> {
        self.shared.read(SessionCore::pending_calls)
    }

    /// The last `text` block, the answer a child closes with: its id, which
    /// its completion names, and its text, the result.
    pub fn last_answer(&self) -> Option<(BlockId, String)> {
        self.shared.read(|core| {
            last_answer(core.transcript.blocks(), 0).map(|text| (text.id.clone(), text.text.clone()))
        })
    }

    /// The last `error` block, the record of the failure a failed child
    /// closes with, which its completion names.
    pub fn last_failure(&self) -> Option<BlockId> {
        self.shared
            .read(|core| last_failure(core.transcript.blocks()).map(|error| error.id.clone()))
    }

    /// Takes the terminal block the last execution wrote since the previous
    /// rest. This identifies what to look up, not evidence of a saved answer.
    pub fn take_execution_end(&self) -> Option<BlockId> {
        self.shared.update(|core| core.execution_end.take())
    }

    /// The latest ended turn as it ended: the block that ended it, how, and
    /// the Markdown of its last text that is not blank.
    pub fn ended_turn_result(&self) -> Option<EndedTurn> {
        self.shared.read(|core| {
            let (end, answer) = jush_agent_transcript::ended_turn_answer(core.transcript.blocks())?;
            let (outcome, error) = match end {
                Block::Response(_) => (TurnOutcome::Answered, None),
                Block::Error(error) => (TurnOutcome::Failed, Some(error.clone())),
                _ => (TurnOutcome::Stopped, None),
            };
            Some(EndedTurn {
                id: end.id().clone(),
                at: end.created_at(),
                outcome,
                answer: answer.map(|text| text.text.clone()),
                error,
            })
        })
    }

    /// Where the turn `turn` stands while the session alone tells it: its
    /// message queued, or its action running until its closing save has
    /// committed. For the id of a message that joins a turn, the message
    /// waiting for a boundary, or the turn that read it running. None
    /// otherwise: the store then holds the turn as it stands.
    pub fn live_turn(&self, turn: &TurnId) -> Option<LiveTurn> {
        let message = BlockId::try_from(turn.as_str()).expect("a turn id is not empty");
        self.shared.read(|core| {
            if core.queued_messages().iter().any(|queued| queued.id == *turn) {
                return Some(LiveTurn::Queued);
            }
            if core.runs_turn(turn) {
                return Some(LiveTurn::Running);
            }
            match core.transcript.find(&message) {
                Some(Block::AgentMessage(joined)) => core.runs_turn(&joined.turn_id).then_some(LiveTurn::Running),
                Some(_) => None,
                None => core.awaiting_input(&message).then_some(LiveTurn::Queued),
            }
        })
    }

    /// The turn that runs, until its closing save has committed.
    pub fn unfinished_turn(&self) -> Option<TurnId> {
        self.shared.read(|core| core.unfinished_turn().cloned())
    }

    /// Takes the turns the user is to hear of that ended with an answer or an
    /// error since the last take, as they ended, in order.
    ///
    /// That is a turn the user's own message or steer started or joined, or
    /// the message of a schedule whose runs mark the conversation unread; not
    /// one another schedule's or another conversation's message started. One a
    /// command's end or a subagent's message woke is as the turn before it was
    /// ([`jush_agent_store::work_of`]). Each turn is judged as its
    /// inputs and its end arrive, so a compaction or a retry since changes
    /// nothing.
    pub fn take_turn_ends_asked_by_user(&self) -> Vec<AskedEnd> {
        self.shared.update(|core| core.transcript.take_asked_ends())
    }

    /// The record of the last turn when it failed: the `error` block that
    /// left it unfinished.
    pub fn failed_turn(&self) -> Option<ErrorBlock> {
        self.shared.read(|core| core.transcript.turn_failure().cloned())
    }

    /// The block of the call `tool_use_id`, which a message its command
    /// sends comes from; none when the transcript does not hold it.
    pub fn call_block(&self, tool_use_id: &str) -> Option<BlockId> {
        self.shared.read(|core| {
            core.transcript.blocks().iter().rev().find_map(|block| match block {
                Block::ToolCall(call) if call.tool_use_id == tool_use_id => Some(call.id.clone()),
                _ => None,
            })
        })
    }

    /// Holds the bytes the backend read of the media a frame's content
    /// references, for the send, steer or edit that follows it; what nothing
    /// references by the next request is let go.
    pub fn hold_media(&self, media: HeldMedia) {
        self.shared.update(|core| core.media.absorb(media));
    }

    /// Submits a message the user wrote.
    pub fn send(
        &self,
        content: Vec<UserContentBlock>,
        id: TurnId,
    ) -> Result<ActionHandle, AdmissionError> {
        self.send_message(QueuedMessage {
            assignment_id: Some(id.clone()),
            id,
            content,
            comments: Vec::new(),
            sent_by: None,
            labels: Labels::new(),
        })
    }

    /// Submits a message, which may be a plugin's.
    pub fn send_message(&self, mut message: QueuedMessage) -> Result<ActionHandle, AdmissionError> {
        let author = message.sent_by.take().into();
        self.shared.update(|core| core.admit_send(message, author))
    }

    /// Submits the owner's required opening. The owner verifies this
    /// exact input again when the turn starts, including after recovery.
    pub fn send_opening(&self, message: QueuedMessage) -> Result<ActionHandle, AdmissionError> {
        self.shared.update(|core| core.admit_send(message, core::Author::Owner))
    }

    /// Rewinds the last input turn and runs it again.
    pub fn retry(&self) -> Result<ActionHandle, AdmissionError> {
        self.shared.update(|core| core.admit(ActionKind::Retry))
    }

    /// Unwinds the unfinished turn to its resume point and continues it.
    ///
    /// `reason`, when given, is what the model reads before it goes on: Jush's
    /// own for a resume of its own, such as a subagent's after a backend
    /// restart.
    pub fn resume(&self, reason: Option<&str>) -> Result<ActionHandle, AdmissionError> {
        self.shared.update(|core| core.admit(ActionKind::Resume(Resume::User(reason.map(str::to_owned)))))
    }

    /// Check and enqueue in one step. Admission to the assignment comes
    /// later, under the action's lease and before any change to history.
    pub fn resume_automatically(&self, event: AutomaticResume<'_>) -> Result<bool, AdmissionError> {
        self.shared.update(|core| {
            if core.phase() != SessionPhase::Idle { return Ok(false) }
            let Some(failure) = core.transcript.turn_failure() else { return Ok(false) };
            let resume = match event {
                AutomaticResume::AtRetry(id) if id == &failure.id => Resume::AtRetry(id.clone()),
                AutomaticResume::AfterRestart(reason) if failure.code.as_deref() == Some(jush_agent_store::INTERRUPTED_CODE) => {
                    Resume::AfterRestart(reason.to_owned())
                }
                _ => return Ok(false),
            };
            drop(core.admit(ActionKind::Resume(resume))?);
            Ok(true)
        })
    }

    /// The estimate of the next request with the window in use. It reads
    /// the media of the blocks the estimate weighs when the session holds
    /// nothing for them, as after a restore.
    pub async fn context_usage(&self) -> Result<ContextUsage, ErrorReport> {
        // Outside an action nothing stops the read.
        let unstoppable = TurnCancel::new();
        compaction::context_usage(&self.shared, &unstoppable)
            .await
            .map_err(|error| match error {
                TurnError::Failed(report) => *report,
                TurnError::Cancelled => unreachable!("a token nothing cancels"),
            })
    }

    /// The usage as [`context_usage`](Self::context_usage) says it, without
    /// reading a blob.
    ///
    /// None while a block the estimate weighs references a medium the session
    /// holds nothing for, as a restored session can. The estimate is read when
    /// the window in use is known, with nothing awaited after it, so it is the
    /// session's estimate at the moment this returns.
    pub async fn held_context_usage(&self) -> Option<ContextUsage> {
        compaction::held_context_usage(&self.shared).await
    }

    /// The estimated tokens of the session's next request, without reading a
    /// blob or computing the context card's breakdown rows.
    ///
    /// None while a model switch is pending or a weighed block references a
    /// medium the session holds nothing for.
    pub async fn held_context_tokens(&self) -> Option<u64> {
        compaction::held_context_tokens(&self.shared).await
    }

    /// Why the user's `compact` would be refused now, or none when it is taken.
    ///
    /// It is refused below half the window in use, unless the unfinished turn
    /// failed for its size. A usage that cannot be read refuses it with the
    /// read's failure.
    pub async fn compaction_refusal(&self) -> Option<Refusal> {
        let size_refused = self
            .shared
            .read(|core| compaction::size_refused(&core.transcript));
        match self.context_usage().await {
            Ok(usage) => compaction_refusal(&usage, size_refused),
            Err(report) => Some(Refusal::new(AgentCode::FrameFailed, report.message)),
        }
    }

    /// Runs one compaction pass.
    pub fn compact(&self) -> Result<ActionHandle, AdmissionError> {
        self.shared.update(|core| core.admit(ActionKind::Compact { idle: false }))
    }

    /// Clears the model's context: the model reads what comes after as a new
    /// conversation.
    pub fn clear(&self) -> Result<ActionHandle, AdmissionError> {
        self.shared.update(|core| core.admit(ActionKind::Clear))
    }

    /// Whether the user has nothing to clear: nothing but context was
    /// written since the last clear, or nothing at all.
    pub fn nothing_to_clear(&self) -> bool {
        self.shared.read(|core| nothing_to_clear(core.transcript.blocks()))
    }

    /// Runs one compaction pass while the session is idle, before its prompt
    /// cache expires; a pass that fails writes nothing. Returns false, and
    /// runs nothing, when the session is not idle.
    pub fn compact_idle(&self) -> bool {
        self.shared.update(SessionCore::admit_idle_compaction)
    }

    pub fn dequeue_message(&self, id: &TurnId) -> bool {
        self.shared.update(|core| core.dequeue(id))
    }

    /// Sends a queued message now: while a turn runs, the turn ends at
    /// once and the message runs next; otherwise it moves to the front of
    /// the queue. False when no queued message has the id.
    pub fn send_queued_message(&self, id: &TurnId) -> bool {
        self.shared.update(|core| core.send_queued_now(id))
    }

    pub fn clear_message_queue(&self) -> usize {
        self.shared.update(SessionCore::clear_queue)
    }

    /// Adds input to the running turn at its next boundary, or starts a turn
    /// with it when no turn takes it.
    pub fn steer(&self, content: Vec<UserContentBlock>, id: BlockId) -> Result<(), SteerError> {
        self.steer_with_attribution(content, Vec::new(), Attribution::default(), id)
    }

    /// A steer as a page or a program sends it: with comments on the
    /// reply's words, which the model reads before its content, its labels,
    /// and the assignment it continues when it opens a turn of its own.
    pub fn steer_with_attribution(
        &self,
        content: Vec<UserContentBlock>,
        comments: Vec<MessageComment>,
        attribution: Attribution,
        id: BlockId,
    ) -> Result<(), SteerError> {
        let id = TurnId::try_from(id.into_string()).expect("a block id is not empty");
        self.steer_message(QueuedMessage {
            id, content, comments, sent_by: None,
            labels: attribution.labels, assignment_id: attribution.assignment_id,
        })
    }

    /// [`steer_with_attribution`](Self::steer_with_attribution) with a message,
    /// which may be a schedule's run's. Its id becomes its `steer` block's.
    pub fn steer_message(&self, message: QueuedMessage) -> Result<(), SteerError> {
        self.steer_ordered(message, None)
    }

    /// Does not let a new steer overtake an earlier queued message from
    /// the same plugin with the same value of its ordering fact.
    pub fn steer_ordered(&self, message: QueuedMessage, order_by: Option<&str>) -> Result<(), SteerError> {
        self.shared.update(|core| core.steer(message, order_by))
    }

    /// Withdraws a pending steer; an id that is not pending changes nothing.
    pub fn cancel_pending_steer(&self, id: &BlockId) -> bool {
        self.shared.update(|core| core.cancel_steer(id))
    }

    /// Withdraws every pending steer.
    pub fn clear_pending_steers(&self) {
        self.shared.update(SessionCore::clear_steers);
    }

    /// Delivers a pending steer now: the running round is cut short
    /// without stopping anything, and the turn goes on with the steer. A
    /// steer that is no longer pending changes nothing.
    pub fn steer_now(&self, id: &BlockId) -> bool {
        self.shared.update(|core| core.steer_now(id))
    }

    /// An interrupted turn can take waiting input before its first model
    /// request. Check the member's address before releasing the checkpoint.
    pub async fn restore_inbox(&self) -> Result<(), String> {
        if self.shared.read(SessionCore::needs_inbox_check) {
            let policy = self.shared.runtime.input_policy().await?;
            self.shared.update(|core| core.restore_inbox(&policy))?;
        }
        Ok(())
    }

    /// Restore a committed opening before replaying later queued messages.
    /// An uncommitted reply still yields to the user's next message.
    pub fn restore_opening(&self, first: &TurnId) {
        self.shared.update(|core| core.restore_opening(first));
    }

    /// Retire unconsumed replies when the assignment changes. A saved
    /// transcript block is never withdrawn.
    pub fn retain_replies(&self, policy: &InputPolicy) -> Result<(), String> {
        self.shared.update(|core| core.retain_replies(policy))
    }

    /// What the session knows of an edit request before its uploads are
    /// resolved, so that a repeated request writes no file.
    pub fn check_edit(
        &self,
        operation: &jush_shared_types::OperationId,
        digest: &str,
        version: &Version,
        target: &BlockId,
    ) -> Result<EditCheck, EditError> {
        self.shared
            .read(|core| core.check_edit(operation, digest, version, target))
    }

    /// Replaces a user message and everything after it; returns at durable
    /// acceptance, and the replacement's turn runs on. An operation
    /// accepted before returns its receipt again.
    ///
    /// An edit of the running turn's message stops the turn first, and is
    /// made against the transcript the stop left, whose change since the
    /// page's view is all after the message it replaces.
    pub async fn edit_and_send(
        &self,
        mut submission: EditSubmission,
    ) -> Result<jush_agent_store::EditReceipt, EditError> {
        if let Some(cancel) = self.shared.update(|core| core.stop_for_edit(&submission.target)) {
            cancel.recorded().await;
            // The stopped turn's closing save ends before an edit is admitted.
            self.settled().await;
            // A message that came meanwhile and ran is kept: the edit made
            // against what the page showed is stale.
            if !self.shared.read(|core| core.is_last_message(&submission.target)) {
                return Err(EditError::Stale);
            }
            submission.version = self.shared.read(|core| core.transcript.version());
        }
        match self.shared.update(|core| core.admit_edit(submission))? {
            EditCheck::Accepted(receipt) => Ok(receipt),
            EditCheck::InFlight(acceptance) => accepted(acceptance).await,
            EditCheck::Proceed => unreachable!("an admitted edit is in flight"),
        }
    }

    /// Makes the `to`th version at the block `target`'s place current,
    /// admitted as an edit is against the transcript `version` the page
    /// showed; returns once the switch is published, or why nothing changed.
    pub async fn switch_version(
        &self,
        target: BlockId,
        to: u32,
        version: &Version,
    ) -> Result<(), Refusal> {
        let handle = self
            .shared
            .update(|core| core.admit_switch(target, to, version))
            .map_err(|error| error.refusal())?;
        match handle.await {
            Ok(_) => Ok(()),
            Err(report) => Err(Refusal {
                code: report.code.clone().unwrap_or_else(|| AgentCode::FrameFailed.to_string()),
                params: Default::default(),
                reason: report.message.clone(),
            }),
        }
    }

    /// Whether the session took a message or a steer under `id` already,
    /// which input sent again under it does not repeat.
    pub fn took(&self, id: &BlockId) -> bool {
        self.shared.read(|core| core.took(id))
    }

    pub fn knows_turn(&self, id: &TurnId) -> bool {
        self.shared.read(|core| core.knows_turn(id))
    }

    /// Whether the tool call `id` is on the transcript's current path.
    pub fn holds_call(&self, id: &BlockId) -> bool {
        self.shared.read(|core| core.transcript.holds_call(id))
    }

    /// The position of the block `id` on the current path, held or before
    /// the window; none when the path holds none.
    pub async fn position(&self, id: &BlockId) -> Result<Option<usize>, StoreError> {
        window::position(&self.shared, id).await
    }

    /// Whether the input `id` waits to be taken into a turn.
    pub fn waits(&self, id: &BlockId) -> bool {
        self.shared.read(|core| core.transcript.position(id).is_none() && core.inputs().contains(id.as_str()))
    }

    /// The node's checkpoint store, where the blocks before the window
    /// are read.
    pub fn store(&self) -> Rc<dyn SessionStore> {
        self.shared.store.clone()
    }

    /// Whether the block `id` is on the transcript's current path: held,
    /// or before the window as the store finds it.
    pub async fn holds(&self, id: &BlockId) -> Result<bool, StoreError> {
        Ok(window::position(&self.shared, id).await?.is_some())
    }

    /// Whether the block `id` is on the current path after its last `clear`,
    /// in what the model reads or what a compaction since summarized; any
    /// block on a path with no clear is.
    pub async fn holds_since_clear(&self, id: &BlockId) -> Result<bool, StoreError> {
        let Some(position) = window::position(&self.shared, id).await? else {
            return Ok(false);
        };
        let (held, end) = self.shared.read(|core| {
            let transcript = &core.transcript;
            let held = transcript
                .blocks()
                .iter()
                .rposition(|block| matches!(block, Block::Clear(_)))
                .map(|index| transcript.start() + index);
            (held, transcript.len())
        });
        let clear = match held {
            Some(clear) => Some(clear),
            None => self.shared.store.last_of(Kind::Clear, end).await?,
        };
        Ok(clear.is_none_or(|clear| position > clear))
    }

    /// The `user` block of the message that started the turn `turn`, when
    /// the window holds it.
    pub fn turn_message(&self, turn: &TurnId) -> Option<BlockId> {
        self.shared.read(|core| {
            core.transcript.blocks().iter().find_map(|block| match block {
                Block::User(user) if &user.turn_id == turn => Some(user.id.clone()),
                _ => None,
            })
        })
    }

    /// The latest call still executing: the one a command it runs, such as
    /// `jush agent`, acts for, so a child it starts belongs to that call's
    /// branch.
    pub fn executing_call(&self) -> Option<BlockId> {
        self.shared.read(|core| {
            core.transcript.blocks().iter().rev().find_map(|block| match block {
                Block::ToolCall(call) if call.status == jush_shared_types::ToolCallStatus::Executing => {
                    Some(call.id.clone())
                }
                _ => None,
            })
        })
    }

    /// A Fork's seed from this live session, ending where `end` says.
    ///
    /// The seed is captured in one step, with the model a switch the session
    /// accepted would use. The blocks before the window are named as the
    /// store's rows, which the destination's store copies or starts from, under the session's
    /// save order, so no rewrite before the window comes between the capture
    /// and the naming.
    pub async fn prepare_fork(&self, end: ForkEnd<'_>) -> Result<ForkSeed, ForkError> {
        let capture = |core: &SessionCore| {
            let state = jush_agent_store::CheckpointState {
                model: core.latest_selection().clone(),
                ..core.checkpoint_state()
            };
            (core.transcript.start(), core.transcript.blocks().to_vec(), state)
        };
        let _turn = match self.shared.read(|core| core.transcript.start()) {
            0 => None,
            _ => Some(self.shared.persist_gate.acquire().await),
        };
        let (start, window, state) = self.shared.read(capture);
        fork_seed(&*self.shared.store, start, &window, state, end).await
    }

    /// Resumes the watches and opens a continuation for waiting input.
    /// Only after the node took up the commands and said which ones end
    /// with earlier work: a watch must not race to adopt the same job.
    pub fn wake(&self) {
        reports::resume_watches(&self.shared);
        self.shared.update(SessionCore::wake);
    }

    /// Keeps waiting input from opening a continuation until the next action
    /// starts, as a restored interrupted session does.
    ///
    /// A closing child admits what its own children deliver, keeps it in its
    /// final checkpoint, and runs nothing more.
    pub fn hold(&self) {
        self.shared.update(SessionCore::hold);
    }

    /// Says that the node's work ended, and `commands`, which its calls left
    /// running, end with it: their ends wait for the node's next turn and open
    /// none (`crates/agent-session/src/reports.rs`).
    pub fn end_with_work(&self, commands: Vec<jush_shared_types::CommandId>) {
        self.shared.update(|core| core.end_with_work(commands));
    }

    /// The commands that end with work of the node that has ended.
    pub fn ending_commands(&self) -> Vec<jush_shared_types::CommandId> {
        self.shared.read(|core| core.watched.ending())
    }

    /// Commands the session still watches or whose report can wake it.
    pub fn pending_commands(&self) -> Vec<jush_shared_types::CommandId> {
        self.shared.read(|core| {
            let mut commands = core.watched.commands();
            commands.extend(core.inputs().report_commands().cloned());
            commands
        })
    }

    /// Says that the failure of the failed turn whose record is `failure` has
    /// passed: a request could succeed again, so input that arrives from now on
    /// opens a turn, and the turn goes on with what it took as `taken` says.
    /// Without any, its Resume stays the user's. Answers whether it goes on.
    pub fn failure_passed(&self, failure: &BlockId, taken: TakenInput) -> bool {
        self.shared.update(|core| core.failure_passed(failure, taken))
    }

    /// Whether the last turn failed before the session was restored and took
    /// nothing since, so what it holds may be of any age.
    pub fn failed_before_restore(&self) -> bool {
        self.shared.read(SessionCore::failed_before_restore)
    }

    /// Lets waiting input open a continuation again after
    /// [`hold`](Self::hold), and opens one when nothing runs.
    pub fn release(&self) {
        self.shared.update(SessionCore::release);
    }

    /// A member's Stop must still refer to this turn after the coordinator
    /// has waited for the assignment and closed its return address.
    pub fn active_turn(&self) -> Option<ActiveTurn> {
        self.shared.read(|core| core.active_turn().cloned().map(ActiveTurn))
    }

    /// Stops one thing: the running action, which has recorded the stop
    /// when this returns; else the first waiting action. Whether another
    /// `abort` would stop more is read when the stop is recorded.
    pub async fn abort(&self) -> AbortResult {
        self.abort_with_save().await.result
    }

    /// Answers at the same point as `abort`. Checking the save later can't
    /// stop the next action or mistake that action's changes for this stop.
    pub async fn abort_with_save(&self) -> Stopped {
        let (target, can_abort_again, given_back, position) = match self.shared.update(SessionCore::abort_step) {
            AbortStep::Running { target, cancel } => {
                let (again, position) = cancel.recorded().await;
                (target, again, cancel.take_given_back(), position)
            }
            AbortStep::Removed(target) => {
                let position = self.shared.core.borrow_mut().persist.stopped();
                (target, self.shared.read(SessionCore::can_abort_again), None, position)
            }
            AbortStep::Nothing => return Stopped::nothing(false),
        };
        Stopped {
            result: AbortResult { target: Some(target), can_abort_again, given_back },
            save: Some(StopSave { session: self.shared.clone(), position }),
        }
    }

    /// Stops the running action and returns once it recorded the stop.
    ///
    /// What waits to run stays, and runs once admission lets it. `hold` names
    /// the hold, as the stopped calls' results say it
    /// (`crates/agent-session/src/core.rs`), such as "the Cloud is being
    /// reset".
    pub async fn stop_running(&self, hold: &str) {
        let hold: Rc<str> = hold.into();
        if let Some(cancel) = self.shared.update(|core| core.stop_running(hold)) {
            cancel.recorded().await;
        }
    }

    /// Records a model switch, which lands at the next provider request.
    ///
    /// A switch that arrives while an edit is being prepared waits for the
    /// edit. A runtime the switch replaces is closed once it serves no run. A
    /// session that is closing gives the switch back.
    pub fn update_model(&self, switch: ModelSwitch) -> Result<(), ModelSwitch> {
        self.shared.update(|core| core.record_switch(switch))
    }

    /// Readies ahead what the session's next request needs, now that it is
    /// known but for its input (`crates/provider-claude-code/src/prepared.rs`).
    ///
    /// It is called when a page opened the conversation, or the user chose
    /// another model, effort or account for it. From then on each action's end
    /// readies it again. It is done once the session is idle; a subagent's
    /// session is never asked.
    pub fn prepare_ahead(&self, ahead: Ahead) {
        self.shared.update(|core| core.ask_ahead(ahead));
    }

    /// The selection the next request lands with, or the one a switch that
    /// waits for an edit names.
    pub fn latest_model(&self) -> ModelSelection {
        self.shared.read(|core| core.latest_selection().clone())
    }

    /// Whether `model` needs a runtime of its own: it belongs to another
    /// provider than the selection the next request would use.
    pub fn needs_runtime_for(&self, model: &ModelSelection) -> bool {
        self.shared
            .read(|core| core.latest_selection().provider_id != model.provider_id)
    }

    /// A runtime fork of the session's current runtime, when that runtime
    /// serves the provider entry `provider_id`.
    ///
    /// The fork has the same provider and model configuration and none of its
    /// execution state. It is none when the runtime serves another entry or
    /// another model (whose cached wire facts differ). A run in progress holds
    /// the runtime, so the fork waits until it is back.
    pub async fn fork_runtime_for(
        &self,
        provider_id: &str,
        model_id: &str,
    ) -> Result<Option<Box<dyn ProviderRuntime>>, AdmissionError> {
        loop {
            let returned = self.shared.runtime_returned.notified();
            tokio::pin!(returned);
            returned.as_mut().enable();
            let fork = self.shared.read(|core| {
                if core.disposing {
                    return Some(Err(AdmissionError::Closed));
                }
                // The runtime serves the selection the last request landed.
                if core.model.provider_id != provider_id || core.model.model.id != model_id {
                    return Some(Ok(None));
                }
                core.provider.held().map(|runtime| Ok(Some(runtime.fresh())))
            });
            if let Some(fork) = fork {
                return fork;
            }
            returned.await;
        }
    }

    /// Saves now, after the saves ahead in the session's order. A caller
    /// behind the final save can't write to a later session's database.
    pub async fn flush(&self) -> Result<(), StoreError> {
        persist::request(&self.shared, None).await
    }

    /// Tries to save until this session closes or `stop` ends the retries.
    /// Keep a handle to the save order between attempts, not a permit:
    /// another save can succeed in that interval. An idle unload mustn't
    /// then cancel the caller before it can act on that success.
    pub async fn flush_until(
        &self, stop: impl Future<Output = ()>, failed: impl Fn(&StoreError),
    ) -> Option<()> {
        let _writer = self.shared.persist_gate.clone();
        tokio::select! {
            biased;
            () = self.closed() => None,
            saved = jush_shared_gates::retry_handoff(stop, || self.flush(), failed) => saved,
        }
    }

    /// Whether an idle tree can let go of this session now. The save
    /// order's other handles include writes that already took the dirty
    /// rows, queued callers, and callers waiting to retry.
    pub fn prepare_unload(&self) -> bool {
        if self.shared.persist_gate.is_shared() { return false }
        if self.shared.update(SessionCore::checkpoint_due) {
            self.shared.persist_wake.notify_one();
            return false;
        }
        true
    }

    async fn closed(&self) {
        let mut status = self.status_watch();
        let _ = status.wait_for(|status| status.settle == Settle::Closed).await;
    }

    /// Stops the session for good, at once and without waiting: it refuses
    /// new actions, its running one is cancelled as by a shutdown, and a fork
    /// waiting for its runtime learns it is closing. A close stops what it
    /// owns this way before it waits for anything;
    /// `dispose` then saves the final checkpoint.
    pub fn stop(&self) {
        self.shared.update(SessionCore::begin_dispose);
        self.shared.runtime_returned.notify_waiters();
    }

    /// Disposes the session: stops it ([`AgentSession::stop`]), keeps the
    /// queue, the waiting input and the commands that report to it, saves the
    /// final checkpoint and closes the provider runtimes.
    ///
    /// The error is a final checkpoint that could not be saved.
    pub async fn dispose(&self) -> Result<(), StoreError> {
        self.stop();
        self.closed().await;
        let saved = {
            let _turn = self.shared.persist_gate.acquire().await;
            // The persister is between saves. Only the caller that takes
            // it can write the final checkpoint and close the runtimes.
            if self.shared.persister.borrow_mut().take().is_none() {
                return Ok(());
            }
            persist::write_if_dirty(&self.shared).await
        };
        let runtimes = self.shared.update(SessionCore::take_runtimes);
        for mut runtime in runtimes {
            runtime.close().await;
        }
        self.shared.runtime.dispose().await;
        saved
    }

    /// Calls `listener` with every event from now on, step after step
    /// (`bus`), until the subscription is dropped.
    pub fn subscribe(&self, mut listener: impl FnMut(&SessionEvent) + 'static) -> Subscription {
        self.subscribe_steps(move |step| step.iter().for_each(&mut listener))
    }

    /// Calls `listener` with the events of each step, one change of the
    /// session, which a client applies together (`bus`).
    pub fn subscribe_steps(&self, listener: impl FnMut(&[SessionEvent]) + 'static) -> Subscription {
        let id = self.shared.bus.subscribe(Box::new(listener));
        Subscription {
            session: Rc::downgrade(&self.shared),
            id,
        }
    }

    /// Resolves once every change made before the call reached the listeners;
    /// at once unless the end of a turn holds them (`bus`).
    pub async fn delivered(&self) {
        self.shared.bus.delivered().await;
    }

    /// An admission saved in the queue can still need a wake after a
    /// restart. Keep the sender's obligation until the session takes its
    /// inputs and saves again, or closes for recovery to take over.
    pub async fn inputs_taken(&self) {
        let mut status = self.status_watch();
        let _ = status.wait_for(|s| !s.input || s.settle == Settle::Closed).await;
    }

    pub fn status_watch(&self) -> watch::Receiver<Status> {
        self.shared.status.subscribe()
    }

    pub fn status(&self) -> Status {
        *self.shared.status.borrow()
    }

    /// The commands the session's calls left running whose end it waits for,
    /// each until its end's report is in (`crates/agent-session/src/reports.rs`).
    pub fn awaited_commands(&self) -> Vec<jush_shared_types::CommandId> {
        self.shared.read(|core| core.watched.awaited())
    }

    /// What the session is doing now, as a supervisor observes it.
    pub fn execution(&self) -> Execution {
        self.shared.read(SessionCore::execution)
    }

    /// Whether the block at `index` is assistant text.
    pub fn is_text_at(&self, index: usize) -> bool {
        self.shared
            .read(|core| matches!(core.transcript.get(index), Some(Block::Text(_))))
    }
}

/// The session's own checks of a checkpoint's waiting input: each agent
/// message is addressed to this node, and its id is unique and not yet in
/// the transcript.
fn check_restored_input(
    node: &NodeId,
    blocks: &[Block],
    agent_inputs: &[jush_agent_store::PendingAgentInput],
) -> Result<(), RestoreError> {
    let mut ids = HashSet::new();
    for input in agent_inputs {
        let message = &input.message;
        if !input::valid_purpose(message, &input.purpose) {
            return Err(RestoreError::Input(format!("agent message {} has inconsistent delivery", message.id)));
        }
        if &message.recipient_id != node {
            return Err(RestoreError::Input(format!(
                "agent message {} is addressed to {}",
                message.id, message.recipient_id
            )));
        }
        if !ids.insert(message.id.as_str()) || blocks.iter().any(|block| block.id() == &message.id)
        {
            return Err(RestoreError::Input(format!(
                "agent message {} is not unique",
                message.id
            )));
        }
    }
    Ok(())
}

/// How a turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnOutcome {
    /// With an answer.
    Answered,
    /// With an error.
    Failed,
    /// The user stopped it.
    Stopped,
}

/// Where a turn stands while a session alone tells it
/// ([`AgentSession::live_turn`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveTurn {
    /// Its message waits in the queue.
    Queued,
    /// Its action runs, or ended and its closing save has not committed.
    Running,
}

/// A turn that ended, as [`Session::ended_turn_result`] reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndedTurn {
    /// The block that ended it, and when.
    pub id: BlockId,
    pub at: Timestamp,
    pub outcome: TurnOutcome,
    /// The Markdown of its last text that is not blank.
    pub answer: Option<String>,
    /// What a failed turn failed with; none for any other.
    pub error: Option<ErrorBlock>,
}
