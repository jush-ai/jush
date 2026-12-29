//! What the plugin host asks of a plugin, and what the plugin answers. Each request names its user,
//! since a plugin process would serve every user.

use jush_device_interface::{PortError, RpcError, RpcInvocation};
use jush_device_paths::DevicePaths;
use jush_shared_types::{Labels, NodeId, SourceFacts, Timestamp, TurnId};
use jush_web_api_protocol::files::SubscriptionKind;
use jush_web_api_protocol::ids::{ConversationId, DeviceId, UserId};
use jush_web_api_protocol::work::WorkTab;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{CallingAgent, PortFailure, PortRefusal, SubagentOffer};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Request {
    /// The model ran an `rpc` leaf of the plugin's commands. The
    /// invocation's path starts at the plugin's own tree: a group the plugin
    /// placed under `jush` arrives without the `jush` before it.
    Command {
        user: UserId,
        invocation: Box<RpcInvocation>,
    },
    /// An agent of `conversation` is about to run `command`, a `jush` command
    /// or a plugin's, wherever its process runs, and the plugin, which decides
    /// on commands ([`crate::Manifest::before_command`]), allows or refuses
    /// it with [`Reply::CommandDecision`].
    ///
    /// The request carries:
    ///
    /// - `command`: the command's path as the agent writes it, such as
    ///   `acme post` or `jush browser open`.
    /// - `args`: its arguments, valid against its input.
    /// - `labels` and `assignment_id`: those of the work it is part of.
    ///
    /// A command is asked about once, before it starts, and not again when it
    /// resumes. `--help` and arguments that do not fit are not asked about.
    BeforeCommand {
        user: UserId,
        conversation: ConversationId,
        agent: CallingAgent,
        command: String,
        args: Map<String, Value>,
        labels: Labels,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assignment_id: Option<TurnId>,
    },
    /// Work is about to start in `conversation`, and the plugin, which
    /// decides on it ([`crate::Manifest::before_run`]), allows or refuses it
    /// with [`Reply::RunDecision`]: wherever it comes from, a page, the
    /// program or a plugin, before the conversation takes it.
    ///
    /// The request carries:
    ///
    /// - `action`: what starts.
    /// - `agent`: the subagent the message is for, by its id; none for one to
    ///   the main agent, and for another action.
    /// - `message`: the message that starts it, or that joins what runs; the
    ///   one answered again for a Regenerate. None for another action.
    /// - `labels` and `assignment_id`: those the message was given.
    ///
    /// A message is asked about once, as it comes: not again when it leaves
    /// the queue, by itself or as the user sends it now. Nor is what a
    /// conversation does of its own while it works, such as going on after a
    /// command's report or a subagent's message.
    BeforeRun {
        user: UserId,
        conversation: ConversationId,
        action: RunAction,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<NodeId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<RunMessage>,
        #[serde(default, skip_serializing_if = "Labels::is_empty")]
        labels: Labels,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assignment_id: Option<TurnId>,
    },
    /// An agent is about to send a provider request, and the plugin, a
    /// context source, may add a context block, which is sent as its manifest
    /// says ([`crate::Manifest::context`]).
    ///
    /// The request carries:
    ///
    /// - `agent`: the agent that asks; the main agent for a side question,
    ///   when `side` is true.
    /// - `thinking_effort`: the effort of its model, none for a model without
    ///   one.
    /// - `turn_started_at`: when its turn started, which a compaction and a
    ///   resume keep.
    /// - `turn_budget_seconds`: the time the model's catalog gives a turn, for
    ///   a model whose catalog gives one.
    /// - `seen`: the text of its own blocks the model receives, oldest first.
    /// - `facts`: what it told the page of the newest of them, if anything.
    /// - `cwd`: the agent's working directory.
    /// - `paths`: how its device writes paths (`crates/runner-shell/src/lib.rs`).
    /// - `project`: what the plugin's project search last found in the
    ///   conversation's project directory, for a plugin that declares one; none
    ///   until a search answered.
    /// - `working_directory`: what the plugin's search of the agent's working
    ///   directory last found, likewise.
    /// - `home`: what the plugin's home search last found in the home of the
    ///   conversation's primary device, likewise.
    Context {
        user: UserId,
        conversation: ConversationId,
        agent: CallingAgent,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        side: bool,
        cwd: String,
        paths: DevicePaths,
        turn: TurnId,
        turn_started_at: Timestamp,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_budget_seconds: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thinking_effort: Option<String>,
        seen: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        facts: Option<SourceFacts>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        working_directory: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        home: Option<Value>,
    },
    /// The core asks which subagents the agents of `conversation` can start,
    /// for a plugin that gives them ([`crate::Manifest::subagents`]) and the
    /// user has on: when an agent starts one or lists its profiles, and
    /// before each provider request, which tells the agent whether it can
    /// start any. The plugin answers [`Reply::Subagents`]. The first plugin
    /// that answers with an offer decides.
    Subagents {
        user: UserId,
        conversation: ConversationId,
    },
    /// An agent of `conversation` is about to read the history of `other`,
    /// another conversation of the core, and the plugin, which declares
    /// [`crate::Manifest::readable_history`] and the user has on, says with
    /// [`Reply::ReadableHistory`] whether it may. One plugin that allows it is
    /// enough. Refused, the agent reads what it reads for a conversation that
    /// does not exist. `other` may be an ID that no conversation has, so the
    /// time an answer takes does not tell which exist.
    ReadableHistory {
        user: UserId,
        conversation: ConversationId,
        other: ConversationId,
    },
    /// A `shell` call of `agent` in `conversation` named the device `name`,
    /// and the plugin, which declares [`crate::Manifest::shell_device`] and
    /// the user has on, says where it runs with [`Reply::ShellDevice`]: a
    /// device, a refusal the agent reads, or nothing, which leaves the call
    /// to the next plugin. Without an answer from any, the call is refused.
    ShellDevice {
        user: UserId,
        conversation: ConversationId,
        agent: CallingAgent,
        name: String,
    },
    /// The plugin declares a project search: it searches `directory`, the
    /// conversation's project directory, on its primary device, with the port's
    /// reads, and answers what it found and what tells of a change to it.
    ///
    /// The backend keeps the answer. It searches again when the runner says one
    /// of `watch` changed or the device comes online again, and gives what it
    /// holds to each context request
    /// (`crates/core-device-access/src/plugin_files.rs`).
    ProjectSearch {
        user: UserId,
        conversation: ConversationId,
        directory: String,
        paths: DevicePaths,
    },
    /// The plugin declares a working directory search: it searches
    /// `directory`, one an agent of the conversation works in, on the device
    /// the agent works on, which the port's reads go to, as a project search
    /// searches a project's. The backend keeps the answer the same way.
    ///
    /// `project_directory` is the repository's own directory on that device
    /// when `directory` is a linked worktree of it.
    WorkingDirectorySearch {
        user: UserId,
        conversation: ConversationId,
        directory: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_directory: Option<String>,
        paths: DevicePaths,
    },
    /// The plugin declares a home search: it searches `directory`, the home of
    /// the conversation's primary device, as a project search searches a
    /// project's, and the backend keeps the answer the same way, once per
    /// device.
    HomeSearch {
        user: UserId,
        conversation: ConversationId,
        directory: String,
        paths: DevicePaths,
    },
    /// The plugin's page state: the user's, or, with `conversation`, that
    /// conversation's.
    ///
    /// With `held`, the state as it goes along with the conversation's work
    /// ([`crate::State::held`]): what its package last reported, which
    /// the backend keeps; `Reply::Done` when it never did. No page state asks
    /// a device.
    PageState {
        user: UserId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conversation: Option<ConversationId>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        held: bool,
    },
    /// A page called a method, with parameters that are valid against the
    /// method's schema; `conversation` is the conversation a method of the
    /// conversation scope was called for, and `device` the device of it the
    /// page asked about, such as the one whose browser window called it;
    /// none for its primary device. For a method of the user's scope,
    /// `device` is a paired device of the user's, which the port's reads go
    /// to.
    PageCall {
        user: UserId,
        method: String,
        params: Map<String, Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conversation: Option<ConversationId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<DeviceId>,
    },
    /// The user removed a tab of one of the plugin's tab kinds; the backend applied the change
    /// and answered the page (`crates/core-api/src/work.rs`). `tab` is the tab as it was when
    /// it was removed. The user creates no tab of a plugin's kind: the plugin does.
    TabClosed {
        user: UserId,
        conversation: ConversationId,
        tab: WorkTab,
    },
    /// The command package the plugin's commands bind said `message` about
    /// `conversation`, from a resident on one of the conversation's devices.
    ///
    /// The package says the whole of its state the moment it changes, and
    /// again whenever a runner's connection starts: the plugin never asks a device.
    /// What a message says is for the package and its plugin to agree. The
    /// runner and the backend only carry it, and a plugin hears only the
    /// package its commands bind. `device` is the device it came from.
    PackageMessage {
        user: UserId,
        conversation: ConversationId,
        device: DeviceId,
        message: Value,
    },
    /// What the plugin's command package kept for `conversation` on a device
    /// ended without the package saying so: its resident crashed, its runner
    /// started anew or its Cloud stopped.
    PackageLost {
        user: UserId,
        conversation: ConversationId,
        device: DeviceId,
    },
    /// `conversation` was created, for a plugin that keeps something of a
    /// conversation, on or off, before it takes its first message. A fork is
    /// told as a fork.
    ///
    /// The request carries:
    ///
    /// - `options`: what the creation says to this plugin, in a form of the
    ///   plugin's own.
    /// - `started_by`: the conversation whose agent created it.
    ///
    /// A plugin that fails the request fails the creation, which then leaves
    /// no conversation.
    ConversationCreated {
        user: UserId,
        conversation: ConversationId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        options: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_by: Option<ConversationId>,
    },
    /// The user deleted `conversation`, for a plugin that keeps something of
    /// a conversation ([`crate::Manifest::conversations`]), on or off: it
    /// lets that go. A deletion an earlier backend left pending is told
    /// again when it finishes, so a plugin's answer to it is idempotent.
    ConversationDeleted {
        user: UserId,
        conversation: ConversationId,
    },
    /// The user forked `from` into `conversation`, whose history names what
    /// `from`'s did through the fork's point, for a plugin that keeps
    /// something of a conversation, on or off.
    ConversationForked {
        user: UserId,
        conversation: ConversationId,
        from: ConversationId,
    },
    /// `conversation` started (`running`) or stopped running, for a plugin
    /// that follows it ([`crate::Manifest::running`]) and the user has on. A
    /// conversation runs while any agent of its tree works on a turn or
    /// waits for its commands. Live changes can coalesce. A separate call
    /// with `saved` confirms an end on disk. Only live changes start or
    /// cancel idle timers: the next confirmation waits for this one to return.
    ///
    /// `last_turn` is the main agent's latest ended turn as the change
    /// happened, none before it ended one: a turn that ended between a start
    /// and a stop is told at the stop, however short it was.
    ///
    /// `asked_turn` is the ended turn that marked the conversation unread as
    /// it stopped: the latest one the user asked for that ended since the
    /// conversation started. It is told once, with `running` true when the
    /// conversation runs again by then. None for a turn that a plugin's
    /// message or another conversation started, for one an ACP client shows,
    /// and when the user stopped the last turn.
    ConversationRunning {
        user: UserId,
        conversation: ConversationId,
        running: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_turn: Option<crate::EndedTurn>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        asked_turn: Option<crate::EndedTurn>,
        /// Set only on the confirmation, never on the live status change.
        /// Another turn may already be running when this arrives.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        saved: Option<crate::SavedRest>,
    },
    /// `conversation` works in another directory from now on, `directory` on
    /// `device`, for a plugin that keeps something of a conversation
    /// ([`crate::Manifest::conversations`]), on or off. It is told before
    /// the conversation's pages are. `device` is none for a directory on a
    /// Cloud that was never made. `from_device` and `from_directory` are
    /// where it worked before, none where that is not known.
    ConversationMoved {
        user: UserId,
        conversation: ConversationId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<DeviceId>,
        directory: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_device: Option<DeviceId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_directory: Option<String>,
    },
    /// A message from whoever runs the core, the server or a program, to the
    /// plugin, which answers [`Reply::Result`]: the reverse of
    /// [`crate::PortMessage::Starter`]. What it says is for the two to agree.
    Starter {
        user: UserId,
        message: Value,
    },
    /// The user's core opened, for a plugin that asks to hear it
    /// ([`crate::Manifest::opened`]) and the user has on: once each time it
    /// opens. The request is stopped as the core closes, so the plugin may
    /// keep answering it for work it does while the core runs, such as a
    /// timer.
    Opened {
        user: UserId,
    },
    /// The facts of the reply blocks `ids` of the plugin's `tag`, which a
    /// reply's data carries for the page's component to draw each with
    /// before anything loads, such as a widget's frame and name. It reaches
    /// the plugin on or off, as a block keeps its room while its plugin is
    /// off; the plugin answers [`Reply::ReplyBlocks`]. A block's facts never
    /// change: the backend sends them once and keeps none.
    ReplyBlocks {
        user: UserId,
        tag: String,
        ids: Vec<String>,
    },
    /// The HTML document of the reply block `id` of the plugin's `tag`, for
    /// a tag its manifest says has one; the plugin answers
    /// [`Reply::ReplyBlockDocument`].
    ReplyBlockDocument {
        user: UserId,
        tag: String,
        id: String,
        /// The conversation a program shows on a page of its own: the plugin
        /// answers none for a block that is not the conversation's, and the
        /// document holds what it loads, as the program's server serves
        /// none of the plugin's files. Absent on Jush's own pages.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conversation: Option<ConversationId>,
    },
    /// The block a Markdown document's fenced block `jush-<tag>` draws as,
    /// from `source`, what the fence holds, for a tag its manifest says takes
    /// one; the plugin answers [`Reply::SourceBlock`]. The plugin keeps
    /// nothing of it: the backend holds the document while the page shows it.
    SourceBlock {
        user: UserId,
        tag: String,
        source: String,
    },
}

/// What is about to start in a conversation ([`Request::BeforeRun`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunAction {
    /// A message to one of its agents, new, edited or sent again.
    Message,
    /// A stopped or interrupted turn goes on.
    Resume,
    /// A failed turn is tried again.
    Retry,
    /// Its context is compacted.
    Compact,
    /// A side question, or another in one that is open.
    SideQuestion,
}

/// The message that is about to start work ([`Request::BeforeRun`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunMessage {
    /// What it says, without its files; empty for a message of files alone.
    pub text: String,
    /// The plugin that sends it; none for one of the user's or the
    /// program's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_by: Option<String>,
}

/// Where a `shell` call that names a device runs ([`Reply::ShellDevice`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
pub enum ShellDevice {
    /// On `device`, a device by its id, starting in `directory` there. For
    /// none it starts where the agent works on its own device, in the
    /// conversation's directory on the conversation's, and in the home of
    /// any other. A device without a runner is brought as any work brings
    /// it.
    Device {
        device: DeviceId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        directory: Option<String>,
    },
    /// Nowhere: `refuse` is what the agent reads as the call's failure.
    Refuse { refuse: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Reply {
    /// A command's exit status.
    Exit { code: u8 },
    /// Whether work starts in a conversation: why not, which whoever starts
    /// it reads; none to allow it.
    RunDecision {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refusal: Option<String>,
    },
    /// Whether an agent's command runs: why not, which the agent reads as the
    /// command's failure; none to allow it.
    CommandDecision {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refusal: Option<String>,
    },
    /// A context request's new block; none to add nothing. `facts` are what
    /// the page is told of it, in a form of the plugin's own, which the model
    /// never sees; a page has those of the plugin's newest block for each
    /// agent.
    Context {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        facts: Option<SourceFacts>,
    },
    /// The subagents of a conversation; none to leave them to the next
    /// plugin, and to the user's settings after the last.
    Subagents {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offer: Option<SubagentOffer>,
    },
    /// Whether an agent may read another conversation's history.
    ReadableHistory { readable: bool },
    /// Where a `shell` call that names a device runs; none to leave it to
    /// the next plugin.
    ShellDevice {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answer: Option<ShellDevice>,
    },
    /// The page state, valid against its scope's declared schema.
    State { state: Value },
    /// A page call's result, valid against the method's result schema.
    Result { result: Value },
    /// A request that answers nothing, such as a `tab_closed` or a `topic`.
    Done,
    /// A search's result, and the files and folders whose
    /// change changes it.
    Search {
        found: Value,
        watch: Vec<WatchSubject>,
    },
    /// The facts of the reply blocks asked for by their ids, each null for a
    /// block the user does not have; an id left out is answered as null.
    ReplyBlocks { facts: Map<String, Value> },
    /// A reply block's document; none for a block the user does not have.
    ReplyBlockDocument {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        document: Option<String>,
    },
    /// The block a source draws as; none for a source the plugin cannot
    /// draw, which the document shows as its code.
    SourceBlock {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        block: Option<SourceBlock>,
    },
}

/// What a search watches on the device's file watch, whose change makes the
/// core search again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WatchSubject {
    pub kind: SubscriptionKind,
    pub path: String,
    /// For a folder, the end of the names of the entries that count, such as
    /// `.yaml`; none for every entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suffix: Option<String>,
}

/// A block drawn from a source: its facts, as a reply block's would be, and
/// its HTML document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceBlock {
    pub facts: Value,
    pub document: String,
}

/// Why a plugin gave up on a request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, thiserror::Error, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum PluginError {
    /// The request does not fit, such as a command's arguments its input
    /// refuses.
    #[error("{message}")]
    Usage { message: String },
    /// The plugin refuses a page call: `reason` is a snake_case word, such
    /// as `tab_not_found`, which the page sees with the message.
    #[error("{message}")]
    Refused { reason: String, message: String },
    /// A port operation was refused, and the plugin passes the refusal on:
    /// the caller sees the refusal's own answer.
    #[error("{refusal}")]
    Port { refusal: PortRefusal },
    /// The plugin failed.
    #[error("{message}")]
    Failed { message: String },
    /// The request is over: cancelled, or its caller went away.
    #[error("{message}")]
    Ended { message: String },
}

impl PluginError {
    pub fn refused(reason: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Refused {
            reason: reason.into(),
            message: message.into(),
        }
    }

    pub fn failed(message: impl ToString) -> Self {
        Self::Failed {
            message: message.to_string(),
        }
    }

    /// The answer to a request for something the plugin's manifest does
    /// not declare, such as `"a page state"`, which the plugin host never
    /// sends.
    pub fn undeclared(what: &str) -> Self {
        Self::failed(format!("the plugin declares no {what}"))
    }
}

impl From<RpcError> for PluginError {
    fn from(error: RpcError) -> Self {
        match error {
            RpcError::Usage(message) => Self::Usage { message },
            RpcError::Failed(message) => Self::Failed { message },
            RpcError::Port(error) => error.into(),
        }
    }
}

impl From<PortError> for PluginError {
    fn from(error: PortError) -> Self {
        match error {
            PortError::Ended(message) => Self::Ended { message },
            error => Self::failed(error),
        }
    }
}

impl From<PortFailure> for PluginError {
    fn from(failure: PortFailure) -> Self {
        match failure {
            PortFailure::Port(error) => error.into(),
            PortFailure::Refused(refusal) => Self::Port { refusal },
        }
    }
}

impl From<PluginError> for RpcError {
    fn from(error: PluginError) -> Self {
        match error {
            PluginError::Usage { message } => Self::Usage(message),
            PluginError::Ended { message } => Self::Port(PortError::Ended(message)),
            error => Self::Failed(error.to_string()),
        }
    }
}
