//! A session's `agy` process, which a run reads (`run.rs`) and the runtime
//! keeps between its turns.
//!
//! A new process holds the request's history before it answers the request's
//! input, the user messages the transcript ends with (`history.rs`):
//!
//! - with no history, as in a conversation's first turn, the process makes
//!   the session itself;
//! - with history, a first process makes an empty session with Jush's agent
//!   and ends, the provider writes the history into its database—replaying
//!   recorded `antigravity:` steps kept on Jush's transcript blocks verbatim
//!   (`record.rs`) and synthesizing only blocks without them (`history.rs`)—
//!   and the turn's process loads it.
//!
//! After each successful run (`Next::Called` or `Next::Answered`), the
//! process queries `agy`'s database on the Subscriptions machine for newly
//! written rows of `steps` (`ConfigDir::query_sqlite`) and emits them as
//! `ProviderEvent::Entries` on the transcript blocks that produced them.
//!
//! Where `agy` keeps the sessions ([`Sessions::Kept`]), none of this holds
//! but the reads: a new process opens the session `kept.rs` names, each run
//! leaves anchors on the blocks instead of steps, and `agy` compacts by
//! itself. The rest of this comment holds for both.
//!
//! Otherwise `agy` never answers from a summary of its own: a history at or
//! over the limit at which it compacts by itself is refused as too long, which
//! the agent answers by compacting and asking again. The provider refuses a
//! history it estimates over the limit before writing it into a session, and
//! a run whose `agy` compacted the session: a `usage_update` that comes
//! before the model said anything of its request, with tokens over the limit
//! or with a compaction among the transcript's new lines. The run's failure
//! closes the process, so no later one loads the summarized session.
//!
//! Each run reads the lines `agy` added to the session's transcript since the
//! last read (`transcript.jsonl`, only the new bytes), for the tokens of each
//! model request, which ACP reports only summed over a turn.
//!
//! The process answers the input in one prompt, `session/prompt`. The model's
//! text and reasoning arrive as `session/update`s, and a call of a tool over
//! the MCP channel (`tools.rs`). A call ends the run and keeps the process:
//! its turn waits for the call's result, which the next run delivers. The
//! prompt's answer ends the turn.
//!
//! The agent exposes only `search_web` when web search is enabled for the
//! request (plus the few tools no setting removes, which ask nothing and reach
//! no file, measured). Calls of `agy`'s own tools arrive as `session/update`s,
//! reported as vendor steps—`search_web` as a search step with sources read
//! from `agy`'s session database on completion. Before a call `agy` does not
//! allow by itself, `agy` asks Jush, which allows Jush's own MCP server and,
//! when enabled, `search_web`. A denial ends the turn with no answer, which
//! fails the run.
//!
//! `agy` gives the model no image of an MCP tool's result over 10,240 bytes,
//! only the path of a file it saved the image to, which the model cannot
//! read. A prompt carries an image of any size, and one sent while a call
//! runs joins the turn, which the model reads after the call (measured). So
//! a result with images reaches the model in two parts, the images first:
//!
//! ```text
//! session/prompt   [the images of the tool result above, in its order]
//!                  + the image
//!                  agy answers the turn's prompt: the new one took it over
//! MCP result       ... [image 1: shown to you, not to the user; ...]
//! model            reads the result, then the image, in one request
//! ```
//!
//! The result waits for that answer: given before `agy` took the prompt, the
//! model answers it without the images first (measured).
//!
//! The user messages the transcript gained after the result in the same
//! turn, such as a steer, a command's report or a context block, go in that
//! prompt too, after the images: the model reads them after the result,
//! where the transcript has them. A process replaced for them would load a
//! history written from the transcript, which Google's cache does not hold.
//!
//! A kept process goes on with a later request only where it continues what
//! the process received, with the same system prompt: new user messages
//! after a turn's end, or the result of the call it holds, with any user
//! messages after it, in the call's turn. A turn that a Stop ended gives the
//! held call's result in the next turn, which a new process answers, so that
//! no call the model made before the Stop runs after it. Why a kept process
//! does not go on is logged as it is replaced.
//!
//! A new process can come in the middle of a turn, such as after a changed
//! system prompt or an exit during a call. The transcript then ends with the
//! call's result and holds no message to send, and `agy` works only on a
//! prompt: the process loads the whole history and gets [`GO_ON`], which no
//! transcript block holds.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use futures_util::FutureExt as _;
use futures_util::future::{LocalBoxFuture, Shared as SharedFuture};
use jush_device_interface::{Process, ProcessEnd};
use jush_provider_common::openai_request::reasoning_effort;
use jush_provider_common::quota::ProbeAsk;
use jush_provider_common::{
    ErrorCode, InferenceItem, InferenceRequest, Medium, OpaqueStep, PromptCache, ProviderEvent,
    ProviderFailure, ResultPart, ToolCall, UserPart, encode_body,
};
use jush_provider_subscription_cli::{
    CliStarter, CliWork, ConfigDir, HeldProcess, KeptProcess, Placed, Placement, SqliteValue,
    Unanswered, exit_message, tool_result,
};
use jush_shared_types::{OpaqueStatus, OpaqueView, SearchAction, SearchSource, Timestamp, text_tokens};
use rmcp::model::CallToolResult;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::acp::{self, Line, Output, Refusal};
use crate::failure::{self, Reported};
use crate::history::{self, FillStats};
use crate::kept::{self, Opening, Reason, Thread};
use crate::models;
use crate::record::{self, Recorder};
use crate::start::{self, BRAIN, CONVERSATIONS, MADE};
use crate::tools::{self, Channel, ChannelEvent};
use crate::{CLI, Shared, WEB_SEARCH};

/// How long the process that makes a session may take to end once its input
/// closed: `agy` ends in milliseconds, and one that does not must not hold
/// the run for good.
const MAKER_END: Duration = Duration::from_secs(10);

/// What a new process is asked when the transcript ends with no user message.
const GO_ON: &str = "Go on.";

/// A session's process.
pub(crate) struct Live {
    held: HeldProcess,
    exit: SharedFuture<LocalBoxFuture<'static, ProcessEnd>>,
    output: Output,
    channel: Channel,
    /// `agy`'s id of the session.
    session: String,
    /// The conversation's session the process serves, which the logs name.
    node: String,
    system_prompt: String,
    /// Whether this process exposes `agy`'s built-in `search_web` tool.
    web_search: bool,
    /// The model the session runs now, at its level, as `agy` names it.
    model: Option<String>,
    /// The user messages the process received, in order.
    sent: Vec<Vec<UserPart>>,
    /// The call whose result the next run delivers.
    held_call: Option<ToolCall>,
    /// The prompt in flight.
    prompting: Option<Prompting>,
    /// The prompt that a prompt with a result's images or the messages after
    /// it took the turn over from, whose answer comes once `agy` took the new
    /// one, and the result, which the channel delivers then.
    replaced: Option<(u64, String, CallToolResult)>,
    next_id: u64,
    /// The tokens the session holds after its latest model request, as `agy`
    /// reports them.
    context: Option<u64>,
    /// Whether the piece being streamed is reasoning.
    thinking: bool,
    /// The latest piece of text, when it words a failure as `agy` does: the
    /// model's text when anything follows it, else what the turn's last step
    /// says when the turn ends (`failure.rs`).
    warning: Option<String>,
    /// What the run is told next, before anything the process says: what
    /// followed a held piece of text, given as the model's first.
    after: Option<Next>,
    /// Whether Jush denied a call of the prompt in flight.
    denied: bool,
    /// The name, status and search query of each of `agy`'s own calls of the
    /// prompt in flight, by their ids, which an update of a call need not
    /// repeat.
    steps: HashMap<String, TrackedStep>,
    /// What `agy` reported of the latest turn when it ended.
    turn: Option<TurnUsage>,
    /// Whether the model said anything of its request since the process was
    /// last given input or ran a call of its own: a `usage_update` before it
    /// may be a compaction's.
    answering: bool,
    /// The tokens of a `usage_update` that came before the model said
    /// anything, which the run checks for a compaction.
    unanswered_usage: Option<u64>,
    /// What each run leaves on Jush's blocks for a later process.
    trail: Trail,
    /// True after opening a session filled with recorded steps until the first
    /// model request produces output or finishes cleanly, so a rejection of
    /// recorded steps can fall back once to synthesized steps.
    unproven_recorded: bool,
    /// How far the session's transcript was read.
    transcript: Transcript,
    /// Whether the session is deleted with the process: a fork made for one
    /// question.
    discard: bool,
    /// How many texts of the user's side the load of the session replayed.
    held_texts: usize,
}

/// What a process's runs leave on the blocks, for a later process to open
/// the conversation with.
enum Trail {
    /// The new rows of `agy`'s `steps` table, written back into a database.
    Steps(Recorder),
    /// Where the blocks stand in the session, which `agy` keeps.
    Anchors(Thread),
}

/// The session a turn's process opens.
enum Source {
    /// The process's own, for a conversation's first turn.
    New,
    /// The id, database and step count of a session filled with the history,
    /// and whether it holds recorded steps.
    Written(String, Bytes, u64, bool),
    /// One `agy` keeps, never [`Opening::Refuse`]; `conversation` is whose it
    /// is, when a later process may open it.
    Kept {
        opening: Opening,
        conversation: Option<String>,
        agent: String,
    },
}

impl Source {
    fn open(&self) -> acp::Open<'_> {
        match self {
            Self::New => acp::Open::New,
            Self::Written(id, ..) => acp::Open::Load(id),
            Self::Kept { opening, .. } => match opening {
                Opening::Continue { session, .. } => acp::Open::Load(session),
                Opening::Fork { session, at, .. } => acp::Open::Fork {
                    session,
                    at: at.as_deref(),
                },
                Opening::New | Opening::Refuse(_) => acp::Open::New,
            },
        }
    }

    fn started(&self) -> start::Session<'_> {
        match self {
            Self::New => start::Session::New,
            Self::Written(id, database, ..) => start::Session::Written(id, database.clone()),
            Self::Kept { conversation, .. } => start::Session::Kept(conversation.as_deref()),
        }
    }
}

/// State kept per in-flight call of `agy`'s own tools across ACP updates.
#[derive(Clone)]
struct TrackedStep {
    name: String,
    status: OpaqueStatus,
    raw_query: Option<String>,
    domain: Option<String>,
}

/// Why [`Live::open_session`] failed: distinguishes `session/load` refusing a
/// recorded database from placement, authentication or MCP startup failures.
enum OpenError {
    LoadRefused(ProviderFailure),
    Other(ProviderFailure),
}

impl OpenError {
    fn into_failure(self) -> ProviderFailure {
        match self {
            Self::LoadRefused(failure) | Self::Other(failure) => failure,
        }
    }
}

/// How far a session's transcript was read: the bytes read, and the last step
/// whose line was taken.
#[derive(Default)]
struct Transcript {
    offset: u64,
    /// None until a line was taken: the steps of the history it was loaded
    /// with are below `first`.
    last: Option<u64>,
    first: u64,
}

/// A step's line of the session's transcript, as the run reads it.
#[derive(Debug, serde::Deserialize)]
pub(crate) struct StepLine {
    step_index: u64,
    #[serde(rename = "type")]
    kind: String,
    input_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

impl StepLine {
    /// Whether it is the model's response to a request, which carries the
    /// request's tokens.
    pub(crate) fn is_response(&self) -> bool {
        self.kind == "PLANNER_RESPONSE"
    }

    /// Whether it is `agy`'s own compaction of the session.
    pub(crate) fn is_compaction(&self) -> bool {
        self.kind == "CHECKPOINT"
    }

    /// The request's tokens: uncached input, cache read and output, the
    /// thinking with it; none for a line that names no input.
    pub(crate) fn usage(&self) -> Option<jush_shared_types::TokenUsage> {
        Some(jush_shared_types::TokenUsage {
            input_tokens: self.input_tokens?,
            output_tokens: self.output_tokens.unwrap_or(0),
            cache_read_tokens: self.cache_read_tokens.unwrap_or(0),
            cache_write_tokens: 0,
        })
    }
}

/// The tokens of a turn, summed over its model requests, as `agy` reports
/// them when it ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TurnUsage {
    pub(crate) input: u64,
    pub(crate) cache_read: u64,
    pub(crate) cache_write: u64,
    /// Thinking included (measured).
    pub(crate) output: u64,
}

impl TurnUsage {
    /// What a `session/prompt` answer reports, if anything.
    fn of(result: &Value) -> Option<Self> {
        let usage = result.get("usage")?;
        let count = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
        Some(Self {
            input: count("inputTokens"),
            cache_read: count("cachedReadTokens"),
            cache_write: count("cachedWriteTokens"),
            output: count("outputTokens"),
        })
    }
}

/// What a run reads of the process next.
pub(crate) enum Next {
    /// A piece of the model's text.
    Text(String),
    /// A piece of the model's reasoning; `opens` when it starts a block.
    Reasoning { opens: bool, text: String },
    /// The model called a tool, whose result the next run delivers.
    Called(ToolCall),
    /// A call of `agy`'s own tool started or changed.
    Step(OpaqueStep),
    /// The turn ended with the model's answer.
    Answered,
    /// The turn failed; the process is to be closed.
    Failed(ProviderFailure),
    /// The run was given up.
    Cancelled,
}

impl Live {
    /// Starts a process for `request` and gives it the request's input.
    ///
    /// When `use_recorded` is true and history carries recorded `antigravity:`
    /// steps, a `session/load` refusal falls back once to synthesized steps.
    pub(crate) async fn start(
        shared: &Arc<Shared>,
        placement: &dyn Placement,
        request: &InferenceRequest,
        use_recorded: bool,
    ) -> Result<Self, ProviderFailure> {
        let work = shared.auth.work().await.map_err(|failure| failure.failure())?;
        let input = input_start(&request.items);
        if input == 0 {
            let mut live = Self::open_session(shared, placement, request, work, input, Source::New)
                .await
                .map_err(OpenError::into_failure)?;
            live.prompt(shared, request, input).await?;
            return Ok(live);
        }
        let (session, filled, stats) =
            make_session(shared, placement, work.clone(), request, input, use_recorded).await?;
        let (mut live, stats, fallback) = match Self::open_session(
            shared,
            placement,
            request,
            work.clone(),
            input,
            Source::Written(session, filled, stats.total, stats.recorded > 0),
        )
        .await
        {
            Ok(live) => (live, stats, !use_recorded),
            Err(OpenError::LoadRefused(error)) if stats.recorded > 0 => {
                tracing::warn!(
                    event = "antigravity.recorded_history_refused",
                    node = %request.session_id,
                    recorded_steps = stats.recorded,
                    error = %error.message,
                    "agy refused session/load on recorded steps; retrying with synthesized steps"
                );
                let (session, filled, fallback_stats) =
                    make_session(shared, placement, work.clone(), request, input, false).await?;
                let live = Self::open_session(
                    shared,
                    placement,
                    request,
                    work,
                    input,
                    Source::Written(session, filled, fallback_stats.total, false),
                )
                .await
                .map_err(OpenError::into_failure)?;
                (live, fallback_stats, true)
            }
            Err(error) => return Err(error.into_failure()),
        };
        if matches!(request.prompt_cache, PromptCache::Session { .. }) {
            tracing::info!(
                event = "antigravity.session_opened",
                node = %request.session_id,
                recorded_steps = stats.recorded,
                synthesized_steps = stats.synthesized,
                fallback,
                "a process opened its session's history built from Jush's transcript blocks"
            );
        }
        live.prompt(shared, request, input).await?;
        Ok(live)
    }

    /// Starts a process for `request` on the session `agy` keeps of its
    /// history (`kept.rs`), and gives it what the session was not given. A
    /// `copy` asks one question in a fork, which goes with its process.
    pub(crate) async fn start_kept(
        shared: &Arc<Shared>,
        placement: &dyn Placement,
        request: &InferenceRequest,
        copy: bool,
    ) -> Result<Self, ProviderFailure> {
        let work = shared.auth.work().await.map_err(|failure| failure.failure())?;
        let web_search = shared.searches.with_web(request.web_search).web;
        let agent = start::kept_agent_hash(&request.system_prompt, web_search);
        let conversation = goes_on(request)
            .then(|| placement.conversation().map(str::to_owned))
            .flatten();
        let mut opening = kept::opening(request, &agent, copy, None);
        let (mut live, way, from) = loop {
            if let Opening::Refuse(reason) = opening {
                tracing::warn!(event = "antigravity.history_unheld", node = %request.session_id, ?reason, "no session of agy holds the conversation's history");
                return Err(reason.failure());
            }
            let source = Source::Kept {
                opening: opening.clone(),
                conversation: conversation.clone(),
                agent: agent.clone(),
            };
            let live = Self::open_kept(shared, placement, request, work.clone(), source).await?;
            let Opening::Continue { session, .. } = &opening else {
                break match opening {
                    Opening::Fork { from, .. } => (live, "fork", from),
                    _ => (live, "new", 0),
                };
            };
            match kept::opening(request, &agent, copy, Some(live.held_texts)) {
                Opening::Continue { session: same, from, .. } if same == *session => {
                    break (live, "continue", from);
                }
                // The session went on without the blocks, or is not to be
                // written: another process opens what holds them.
                another => {
                    live.close().await;
                    opening = another;
                }
            }
        };
        live.discard = copy;
        tracing::info!(
            event = "antigravity.session_opened",
            node = %request.session_id,
            session = %live.session,
            way,
            copy,
            "a process opened the conversation's session, which agy keeps"
        );
        live.sent = user_messages(&request.items[..from])
            .map(|content| content.into_owned())
            .collect();
        live.prompt(shared, request, from).await?;
        Ok(live)
    }

    /// Opens the session of `source`, one `agy` keeps, and marks it as its
    /// conversation's.
    async fn open_kept(
        shared: &Arc<Shared>,
        placement: &dyn Placement,
        request: &InferenceRequest,
        work: CliWork,
        source: Source,
    ) -> Result<Self, ProviderFailure> {
        let marks = matches!(&source, Source::Kept { conversation: Some(_), .. });
        let live = Self::open_session(shared, placement, request, work, 0, source)
            .await
            .map_err(OpenError::into_failure)?;
        if marks {
            let mark = format!("{MADE}/{}", live.session);
            let marked = own_dir(&live.held)?.output("touch", &[&mark]).await;
            if let Err(error) = marked {
                live.close().await;
                return Err(ProviderFailure::no_answer(format!("Antigravity's session could not be marked: {error}")));
            }
        }
        Ok(live)
    }

    /// Starts the turn's process with the session `source` names, and waits
    /// for its MCP tools to be listed.
    async fn open_session(
        shared: &Arc<Shared>,
        placement: &dyn Placement,
        request: &InferenceRequest,
        work: CliWork,
        input: usize,
        source: Source,
    ) -> Result<Self, OpenError> {
        let source = Arc::new(source);
        let (first, unproven_recorded) = match &*source {
            Source::Written(_, _, steps, recorded) => (*steps, *recorded),
            Source::New | Source::Kept { .. } => (0, false),
        };
        let system_prompt = request.system_prompt.clone();
        let web_search = shared.searches.with_web(request.web_search).web;
        let started = source.clone();
        let start: CliStarter =
            Arc::new(move |site| start::turn(site, &system_prompt, web_search, started.started()));
        let Placed {
            process,
            companion,
            config,
            site,
            ..
        } = placement
            .start(work, start, &|_| {})
            .await
            .map_err(|error| OpenError::Other(ProviderFailure::no_answer(error.0)))?;
        let Process {
            output,
            control,
            exit,
        } = process;
        let exit = exit.shared();
        let held = HeldProcess::of(control, exit.clone(), Some(config));
        let companion = companion.ok_or_else(|| {
            OpenError::Other(ProviderFailure::no_answer(
                "Antigravity's MCP channel was not started",
            ))
        })?;
        let mut live = Self {
            held,
            exit,
            output: Output::new(output),
            channel: Channel::start(companion, request.tools.clone()),
            session: String::new(),
            node: request.session_id.clone(),
            system_prompt: request.system_prompt.clone(),
            web_search,
            model: None,
            sent: Vec::new(),
            held_call: None,
            prompting: None,
            replaced: None,
            next_id: acp::FIRST_FREE,
            context: None,
            thinking: false,
            warning: None,
            after: None,
            denied: false,
            steps: HashMap::new(),
            turn: None,
            answering: false,
            unanswered_usage: None,
            trail: Trail::Steps(Recorder::new(first)),
            unproven_recorded,
            transcript: Transcript {
                first,
                ..Transcript::default()
            },
            held_texts: 0,
            discard: false,
        };
        let mut held_texts = 0;
        let open = source.open();
        let opened = acp::open(
            live.held.control(),
            &mut live.output,
            &start::workspace(&site),
            open,
            &mut |update| held_texts += usize::from(kept::is_sent_text(update)),
        )
        .await;
        if let (Source::Kept { .. }, Ok(Err(refusal))) = (&*source, &opened)
            && refusal.lacks_session()
        {
            return Err(OpenError::Other(Reason::Gone.failure()));
        }
        let opened = answered(shared, opened).await.map_err(|error| {
            if matches!(open, acp::Open::Load(_)) && error.code != Some(ErrorCode::AuthExpired) {
                OpenError::LoadRefused(error)
            } else {
                OpenError::Other(error)
            }
        })?;
        live.held_texts = held_texts;
        live.session = match open {
            acp::Open::Load(id) => id.to_owned(),
            acp::Open::New | acp::Open::Fork { .. } => session_id(&opened).map_err(OpenError::Other)?,
        };
        if let Source::Kept { opening, agent, .. } = &*source {
            let texts = match opening {
                Opening::Fork { texts, .. } => *texts,
                _ => held_texts,
            };
            live.trail = Trail::Anchors(Thread::new(
                live.session.clone(),
                live.node.clone(),
                agent.clone(),
                texts,
            ));
        }
        // What `agy` wrote of the history it loaded is not the run's.
        live.transcript.offset = live.transcript_size().await.unwrap_or(0);
        live.sent = user_messages(&request.items[..input])
            .map(|content| content.into_owned())
            .collect();
        // The prompt waits for `agy` to have Jush's tools, which it asks for
        // once the session is made: a turn takes the tools it has as it starts.
        let exited = tokio::select! {
            listed = live.channel.listed() => {
                listed.map_err(|error| OpenError::Other(failure(error)))?;
                false
            }
            _ = live.exit.clone() => true,
        };
        if exited {
            // What `agy` wrote last says why it ended.
            while live.output.line().await.is_some() {}
            return Err(OpenError::Other(live.ended().await));
        }
        Ok(live)
    }

    /// Whether this process opened with recorded steps and has not yet
    /// succeeded on its first model request.
    pub(crate) fn unproven_recorded(&self) -> bool {
        self.unproven_recorded
    }

    /// Marks the loaded recorded history as accepted by the model.
    pub(crate) fn confirm_recorded(&mut self) {
        self.unproven_recorded = false;
    }

    /// Whether the process can go on with `request`, and if not, why: it
    /// goes on while it runs, with the same system prompt and web-search
    /// setting, the transcript continues what it received, and the request
    /// gives it its input, the result of the call it holds, with any user
    /// messages after it in the call's turn, or new user messages after its
    /// turn's end.
    pub(crate) fn serves(
        &self,
        request: &InferenceRequest,
        web_search: bool,
    ) -> Result<(), &'static str> {
        let messages: Vec<std::borrow::Cow<'_, [UserPart]>> =
            user_messages(&request.items).collect();
        let continues = messages.len() >= self.sent.len()
            && messages
                .iter()
                .zip(&self.sent)
                .all(|(message, sent)| message.as_ref() == sent.as_slice());
        let gains = match &self.held_call {
            Some(call) => result_of(&request.items, &call.tool_use_id).is_some(),
            None => {
                self.prompting.is_none()
                    && messages.len() > self.sent.len()
                    && input_start(&request.items) < request.items.len()
            }
        };
        let another_turn = self.held_call.is_some()
            && messages.len() > self.sent.len()
            && self
                .prompting
                .as_ref()
                .is_some_and(|prompt| prompt.turn_id != request.turn_id);
        if self.exit.clone().now_or_never().is_some() {
            Err("exited")
        } else if self.system_prompt != request.system_prompt {
            Err("system_prompt")
        } else if self.web_search != web_search
            && (self.held_call.is_none() || input_start(&request.items) < request.items.len())
        {
            Err("web_search")
        } else if !continues {
            Err("messages")
        } else if another_turn {
            Err("another_turn")
        } else if !gains {
            Err("no_input")
        } else {
            Ok(())
        }
    }

    /// Gives the process `request`'s input: the held call's result, with the
    /// user messages after it, or the new user messages as the next prompt.
    pub(crate) async fn give(
        &mut self,
        shared: &Arc<Shared>,
        request: &InferenceRequest,
    ) -> Result<(), ProviderFailure> {
        self.channel.offer(request.tools.clone());
        self.answering = false;
        match self.held_call.take() {
            Some(call) => {
                let (output, is_error) = result_of(&request.items, &call.tool_use_id)
                    .ok_or_else(|| failure(format!("The result of the call {} is missing", call.tool_use_id)))?;
                let (output, images) = images_apart(output);
                let result = tool_result(&output, is_error);
                let (indices, messages, message_blocks) = self.unsent(request);
                let had_result_images = !images.is_empty();
                match &mut self.trail {
                    Trail::Steps(recorder) => recorder.begin_run(
                        &request.turn_id,
                        indices,
                        Some(call.tool_use_id.clone()),
                        had_result_images,
                    ),
                    Trail::Anchors(thread) => {
                        let result = record::tool_block_item(request, &call.tool_use_id);
                        thread.begin_run(&request.turn_id, result.into_iter().chain(indices).collect());
                    }
                }
                if !had_result_images && messages.is_empty() {
                    self.channel.deliver(vec![(call.tool_use_id, result)]);
                    return Ok(());
                }
                let prompt = self
                    .prompting
                    .take()
                    .ok_or_else(|| failure("A call's result came with no prompt in flight".to_owned()))?;
                let id = self.id();
                let blocks: Vec<Value> = images.into_iter().chain(message_blocks).collect();
                if let Trail::Anchors(thread) = &mut self.trail {
                    thread.prompted(&blocks, false);
                }
                self.write(acp::prompt(id, &self.session, blocks)).await?;
                self.sent.extend(messages);
                self.replaced = Some((prompt.id, call.tool_use_id, result));
                self.prompting = Some(Prompting {
                    id,
                    sent_at: shared.clock.now(),
                    ..prompt
                });
                Ok(())
            }
            None => self.prompt(shared, request, request.items.len()).await,
        }
    }

    /// Sends the new user messages of `request` as a prompt, or [`GO_ON`]
    /// where it has none, in the model and at the level the request asks for.
    ///
    /// A session `agy` keeps is first given the results among the items at
    /// `from` and after, of calls that ended with no process to take them.
    async fn prompt(
        &mut self,
        shared: &Arc<Shared>,
        request: &InferenceRequest,
        from: usize,
    ) -> Result<(), ProviderFailure> {
        let model = agy_model(request);
        if self.model.as_ref() != Some(&model) {
            let id = self.id();
            self.ask(shared, id, acp::set_model(id, &self.session, &model)).await?;
            self.model = Some(model);
        }
        let (indices, messages, mut blocks) = self.unsent(request);
        let mut given = Vec::new();
        if matches!(self.trail, Trail::Anchors(_)) {
            let (results, mut late) = late_results(&request.items, from);
            given = results;
            late.append(&mut blocks);
            blocks = late;
        }
        if blocks.is_empty() {
            blocks = prompt_blocks(&[UserPart::Text(GO_ON.to_owned())]);
        }
        match &mut self.trail {
            Trail::Steps(recorder) => recorder.begin_run(&request.turn_id, indices, None, false),
            Trail::Anchors(thread) => {
                given.extend(indices);
                thread.begin_run(&request.turn_id, given);
                thread.prompted(&blocks, true);
            }
        }
        let id = self.id();
        let line = acp::prompt(id, &self.session, blocks);
        self.write(line).await?;
        self.sent.extend(messages);
        self.prompting = Some(Prompting {
            id,
            model_id: request.model_id.clone(),
            turn_id: request.turn_id.clone(),
            sent_at: shared.clock.now(),
        });
        self.thinking = false;
        self.warning = None;
        self.denied = false;
        self.steps.clear();
        self.turn = None;
        Ok(())
    }

    /// The user messages of `request` the process has not received, their item
    /// indices, and their content as a prompt's.
    fn unsent(&self, request: &InferenceRequest) -> (Vec<usize>, Vec<Vec<UserPart>>, Vec<Value>) {
        let mut indices = Vec::new();
        let mut messages = Vec::new();
        for (index, content) in indexed_user_messages(&request.items).skip(self.sent.len()) {
            indices.push(index);
            messages.push(content.into_owned());
        }
        let blocks = messages.iter().flat_map(|content| prompt_blocks(content)).collect();
        (indices, messages, blocks)
    }

    /// Notes an output event the run yields so `record_run` maps
    /// `EntriesOf::Output` positions to the exact blocks the agent writes.
    pub(crate) fn observe(&mut self, event: &ProviderEvent) {
        match &mut self.trail {
            Trail::Steps(recorder) => recorder.observe(event),
            Trail::Anchors(thread) => thread.observe(event),
        }
    }

    /// The anchors of what the run just gave the session `agy` keeps; none for
    /// a session written from the blocks.
    pub(crate) fn given(&mut self, request: &InferenceRequest) -> Vec<ProviderEvent> {
        match &mut self.trail {
            Trail::Anchors(thread) if goes_on(request) => thread.given(),
            Trail::Steps(_) | Trail::Anchors(_) => Vec::new(),
        }
    }

    /// What the run that ended leaves on its blocks: its anchor, or the newly
    /// written rows of `agy`'s `steps` table, queried on the Subscriptions
    /// machine, as `ProviderEvent::Entries` for the blocks that produced them.
    pub(crate) async fn record_run(
        &mut self,
        request: &InferenceRequest,
        called_tool_use_id: Option<&str>,
    ) -> Vec<ProviderEvent> {
        if !goes_on(request) {
            return Vec::new();
        }
        let recorder = match &mut self.trail {
            Trail::Anchors(thread) => return thread.ended(called_tool_use_id.is_some()).into_iter().collect(),
            Trail::Steps(recorder) => recorder,
        };
        if recorder.is_broken() {
            return Vec::new();
        }
        let Ok(dir) = own_dir(&self.held) else {
            recorder.disable();
            return Vec::new();
        };
        let name = format!("{CONVERSATIONS}/{}.db", self.session);
        let from = recorder.query_from();
        let rows = match dir
            .query_sqlite(
                &name,
                "SELECT idx, step_type, status, step_payload FROM steps WHERE idx >= ?1 ORDER BY idx",
                &[SqliteValue::Integer(i64::try_from(from).unwrap_or(0))],
            )
            .await
            .and_then(record::decode_rows)
        {
            Ok(rows) => rows,
            Err(error) => {
                recorder.disable();
                tracing::warn!(
                    event = "antigravity.steps_unread",
                    node = %self.node,
                    from,
                    %error,
                    "a session's new steps were not read from agy's database; recording paused for this process"
                );
                return Vec::new();
            }
        };
        recorder.collect(rows, request, called_tool_use_id)
    }

    /// What the process does next for the run.
    pub(crate) async fn next(&mut self, shared: &Arc<Shared>, cancel: &CancellationToken) -> Next {
        match self.after.take() {
            Some(next) => next,
            None => match self.event(shared, cancel).await {
                Next::Text(text) => Next::Text(text),
                // `agy` words a failure as the turn's last piece of text, so
                // one held when anything else follows was the model's.
                next => match self.warning.take() {
                    Some(held) => {
                        self.after = Some(next);
                        Next::Text(held)
                    }
                    None => next,
                },
            },
        }
    }

    /// The next event of the process for the run.
    async fn event(&mut self, shared: &Arc<Shared>, cancel: &CancellationToken) -> Next {
        loop {
            let line = tokio::select! {
                biased;
                () = cancel.cancelled() => return Next::Cancelled,
                event = self.channel.next() => match event {
                    ChannelEvent::Opened(call) => {
                        self.held_call = Some(call.clone());
                        return Next::Called(call);
                    }
                    ChannelEvent::Ended(reason) => return Next::Failed(failure(reason)),
                },
                line = self.output.line() => line,
            };
            let Some(line) = line else {
                return Next::Failed(self.ended().await);
            };
            match line {
                Line::Notification { method, params } if method == "session/update" => {
                    if let Some(mut next) = self.update(&params) {
                        if let Next::Step(ref mut step) = next
                            && step.status == OpaqueStatus::Completed
                            && let OpaqueView::Search {
                                ref mut action,
                                ref mut sources,
                            } = step.view
                            && let Some(call_id) = step.call_id.as_deref()
                        {
                            match cancel
                                .run_until_cancelled(self.search_web_sources(call_id))
                                .await
                            {
                                None => return Next::Cancelled,
                                Some((fallback_query, found_sources)) => {
                                    *sources = found_sources;
                                    let missing_query = self
                                        .steps
                                        .get(call_id)
                                        .is_none_or(|tracked| tracked.raw_query.is_none());
                                    if let SearchAction::Web { queries } = action
                                        && (queries.is_empty() || missing_query)
                                        && let Some(query) = fallback_query
                                    {
                                        *queries = vec![query];
                                    }
                                }
                            }
                        }
                        return next;
                    }
                    if let Some(used) = self.unanswered_usage.take() {
                        if matches!(self.trail, Trail::Steps(_))
                            && let Some(prompt) = &self.prompting
                            && self.compacted(used, &prompt.model_id).await
                        {
                            let limit = models::agy_limit(&prompt.model_id);
                            tracing::warn!(
                                event = "antigravity.compaction_refused",
                                node = %self.node,
                                model = %prompt.model_id,
                                tokens = used,
                                limit,
                                "agy compacted the conversation by itself; the run refuses it as too long"
                            );
                            return Next::Failed(over_limit(used, limit));
                        }
                        self.context = Some(used);
                    }
                }
                Line::Notification { .. } => {}
                Line::Request { id, method, params } => {
                    let line = if method == "session/request_permission" {
                        let call = &params["toolCall"];
                        let allow = own_call(call) || (self.web_search && is_web_search_call(call));
                        let (line, allowed) = acp::permission(id, &params, allow);
                        self.denied |= !allowed;
                        line
                    } else {
                        acp::refuse(id)
                    };
                    if let Err(failure) = self.write(line).await {
                        return Next::Failed(failure);
                    }
                }
                Line::Answer { id, answer } => {
                    if self.replaced.as_ref().is_some_and(|(replaced, ..)| id == Value::from(*replaced)) {
                        if let Some((_, tool_use_id, result)) = self.replaced.take() {
                            if let Err(refusal) = &answer {
                                tracing::warn!(event = "antigravity.replaced_prompt_refused", node = %self.node, refusal = %refusal.message, "the prompt a result's images or the messages after it took the turn over from was refused");
                            }
                            self.channel.deliver(vec![(tool_use_id, result)]);
                        }
                        continue;
                    }
                    if let Some(prompt) = self.prompting.take_if(|prompt| id == Value::from(prompt.id)) {
                        return self.answered(shared, &prompt, answer).await;
                    }
                }
            }
        }
    }

    /// What an update of the session says to the run, if anything.
    fn update(&mut self, params: &Value) -> Option<Next> {
        let update = params.get("update")?;
        if let Trail::Anchors(thread) = &mut self.trail {
            thread.update(update);
        }
        let text = || {
            update
                .get("content")
                .and_then(|content| content.get("text"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        match update.get("sessionUpdate")?.as_str()? {
            "agent_message_chunk" => {
                let text = text()?;
                self.thinking = false;
                self.answering = true;
                if failure::warns(&text) {
                    return self.warning.replace(text).map(Next::Text);
                }
                Some(Next::Text(match self.warning.take() {
                    Some(held) => held + &text,
                    None => text,
                }))
            }
            "agent_thought_chunk" => {
                let text = text()?;
                self.answering = true;
                let opens = !std::mem::replace(&mut self.thinking, true);
                Some(Next::Reasoning { opens, text })
            }
            "usage_update" => {
                let used = update.get("used").and_then(Value::as_u64);
                // `agy` reports the tokens of the request that summarizes the
                // session as soon as it wrote the summary, before the model
                // says anything of the request it compacted for (measured).
                match used {
                    Some(used) if !self.answering && self.prompting.is_some() => {
                        self.unanswered_usage = Some(used);
                    }
                    _ => self.context = used.or(self.context),
                }
                None
            }
            "tool_call" | "tool_call_update" => {
                let step = self.step(update)?;
                self.thinking = false;
                // A call of `agy`'s own that ended starts the model's next
                // request.
                self.answering = step.status == OpaqueStatus::Running;
                Some(Next::Step(step))
            }
            // `agy`'s title of the session and the settings it offers.
            _ => None,
        }
    }

    /// The step a call update of `agy`'s own tool says; none for a call of
    /// Jush's MCP server, which the channel brings.
    fn step(&mut self, update: &Value) -> Option<OpaqueStep> {
        if own_call(update) {
            return None;
        }
        let id = update.get("toolCallId")?.as_str()?.to_owned();
        let known = self.steps.get(&id).cloned();
        let name = match update.get("name").and_then(Value::as_str) {
            Some(name) => name.to_owned(),
            None => known.as_ref()?.name.clone(),
        };
        // An update names only what changed, so one without a status keeps
        // the step's.
        let status = match update.get("status").and_then(Value::as_str) {
            Some("completed") => OpaqueStatus::Completed,
            Some("failed") => OpaqueStatus::Failed,
            Some(_) => OpaqueStatus::Running,
            None => known.as_ref().map_or(OpaqueStatus::Running, |step| step.status),
        };
        let (raw_query, domain) = if name == WEB_SEARCH {
            let (new_query, new_domain) = search_input(update);
            (
                new_query.or_else(|| known.as_ref().and_then(|step| step.raw_query.clone())),
                new_domain.or_else(|| known.as_ref().and_then(|step| step.domain.clone())),
            )
        } else {
            (None, None)
        };
        self.steps.insert(
            id.clone(),
            TrackedStep {
                name: name.clone(),
                status,
                raw_query: raw_query.clone(),
                domain: domain.clone(),
            },
        );
        let view = if name == WEB_SEARCH {
            let query = record::format_search_query(raw_query.as_deref(), domain.as_deref());
            OpaqueView::Search {
                action: SearchAction::Web {
                    queries: query.into_iter().collect(),
                },
                sources: Vec::new(),
            }
        } else {
            OpaqueView::Other {
                vendor: CLI.name.to_owned(),
                name,
            }
        };
        Some(OpaqueStep {
            call_id: Some(id),
            status,
            view,
            entries: Vec::new(),
        })
    }

    /// Reads the finished `search_web` step for `call_id` from `agy`'s
    /// database to recover its deduplicated source list (and query fallback),
    /// since `agy`'s ACP `tool_call_update` omits search results.
    async fn search_web_sources(&self, call_id: &str) -> (Option<String>, Vec<SearchSource>) {
        let Ok(dir) = own_dir(&self.held) else {
            return (None, Vec::new());
        };
        let name = format!("{CONVERSATIONS}/{}.db", self.session);
        // Query from the first step created by this process rather than the
        // recorder's cursor: if an MCP call preempted a buffered search update,
        // the recorder may already have advanced past the finished search row.
        let from = i64::try_from(self.transcript.first).unwrap_or(0);
        let rows = match dir
            .query_sqlite(
                &name,
                "SELECT step_type, step_payload FROM steps WHERE idx >= ?1 AND step_type IN (?2, ?3) ORDER BY idx DESC",
                &[
                    SqliteValue::Integer(from),
                    SqliteValue::Integer(record::GENERIC as i64),
                    SqliteValue::Integer(record::SEARCH_WEB as i64),
                ],
            )
            .await
            .and_then(record::decode_step_payloads)
        {
            Ok(rows) => rows,
            Err(error) => {
                tracing::debug!(
                    event = "antigravity.search_sources_unread",
                    node = %self.node,
                    call_id,
                    %error,
                    "could not read search_web sources from agy's database"
                );
                return (None, Vec::new());
            }
        };
        rows.into_iter()
            .find(|(_, payload)| record::step_call_id(payload).as_deref() == Some(call_id))
            .map(|(step_type, payload)| record::search_web_sources(step_type, &payload))
            .unwrap_or_else(|| (None, Vec::new()))
    }

    /// The end of the turn, by the prompt's answer and, after a piece of text
    /// that words a failure, the session's last step: an error step fails the
    /// turn, and any other step gives the piece as the model's text first.
    async fn answered(&mut self, shared: &Arc<Shared>, prompt: &Prompting, answer: Result<Value, Refusal>) -> Next {
        let Some(warning) = self.warning.take() else {
            return self.turn_end(shared, answer).await;
        };
        let reported = match self.last_step().await {
            Ok(Some((kind, payload))) => failure::reported(kind, &payload, &warning),
            Ok(None) => None,
            Err(error) => {
                tracing::warn!(event = "antigravity.last_step_unread", node = %self.node, %error, "a session's last step was not read");
                Some(Reported::unread(&warning))
            }
        };
        let Some(reported) = reported else {
            tracing::info!(event = "antigravity.warning_was_text", node = %self.node, "a piece of text worded as agy words a failure ended a turn whose last step is no error");
            self.after = Some(self.turn_end(shared, answer).await);
            return Next::Text(warning);
        };
        if reported.signs_out() {
            shared.auth.signed_out().await;
        }
        if reported.exhausted() && quota_left(shared, prompt).await {
            return Next::Failed(reported.refused_with_quota_left());
        }
        Next::Failed(reported.failure())
    }

    /// The type and payload of the session's last step, queried directly on
    /// the Subscriptions machine without copying the database or WAL.
    async fn last_step(&self) -> Result<Option<(u64, Vec<u8>)>, String> {
        let dir = own_dir(&self.held).map_err(|failure| failure.message)?;
        let name = format!("{CONVERSATIONS}/{}.db", self.session);
        dir.query_sqlite(
            &name,
            "SELECT step_type, step_payload FROM steps ORDER BY idx DESC LIMIT 1",
            &[],
        )
        .await
        .and_then(record::decode_last_step)
    }

    /// The end of the turn by the prompt's answer alone.
    async fn turn_end(&mut self, shared: &Arc<Shared>, answer: Result<Value, Refusal>) -> Next {
        let result = match answer {
            Ok(result) => result,
            Err(refusal) => return Next::Failed(refused(shared, refusal).await),
        };
        self.turn = TurnUsage::of(&result);
        match result.get("stopReason").and_then(Value::as_str) {
            Some("end_turn") if self.denied => Next::Failed(failure(
                "Antigravity ended the turn because Jush did not let its model use one of Antigravity's own tools."
                    .to_owned(),
            )),
            Some("end_turn") => Next::Answered,
            Some("max_tokens" | "max_turn_requests") => Next::Failed(ProviderFailure::ended_early(
                jush_provider_common::EarlyEnd::OutputLimit,
                "max_tokens",
                result.to_string(),
            )),
            Some("refusal") => Next::Failed(ProviderFailure::ended_early(
                jush_provider_common::EarlyEnd::Filter,
                "refusal",
                result.to_string(),
            )),
            _ => Next::Failed(ProviderFailure::protocol(
                "Antigravity ended its turn for a reason Jush does not know",
                result.to_string(),
            )),
        }
    }

    /// The tokens the session holds after its latest model request.
    pub(crate) fn context(&self) -> Option<u64> {
        self.context
    }

    /// What `agy` reported of the latest turn when it ended.
    pub(crate) fn turn(&self) -> Option<TurnUsage> {
        self.turn
    }

    /// Closes the process, SIGTERM first, and waits for its end.
    pub(crate) async fn close(mut self) {
        if self.discard {
            self.delete_session().await;
        }
        self.held.close().await;
    }

    /// The lines `agy` added to the session's transcript since the last read,
    /// of the steps the process took; none when it cannot be read, which is
    /// logged.
    pub(crate) async fn transcript(&mut self) -> Option<Vec<StepLine>> {
        match self.read_transcript().await {
            Ok(lines) => Some(lines),
            Err(error) => {
                tracing::warn!(event = "antigravity.transcript_unread", node = %self.node, %error, "a session's transcript was not read");
                None
            }
        }
    }

    async fn read_transcript(&mut self) -> Result<Vec<StepLine>, String> {
        let (read, lines) = self.new_lines().await?;
        self.transcript.offset += read;
        if let Some(line) = lines.last() {
            self.transcript.last = Some(line.step_index);
        }
        Ok(lines)
    }

    /// The whole lines `agy` added to the session's transcript since the last
    /// read, of steps after the last one taken, and the bytes they span,
    /// without taking them.
    async fn new_lines(&self) -> Result<(u64, Vec<StepLine>), String> {
        let dir = own_dir(&self.held).map_err(|failure| failure.message)?;
        let path = transcript_path(&self.session);
        let from = (self.transcript.offset + 1).to_string();
        let read = dir.output("tail", &["-c", &format!("+{from}"), &path]).await?;
        // Only whole lines: one being written is read whole next time.
        let whole = read.iter().rposition(|byte| *byte == b'\n').map_or(0, |end| end + 1);
        let mut after = self.transcript.last.map_or(self.transcript.first, |last| last + 1);
        let mut lines = Vec::new();
        for text in read[..whole].split(|byte| *byte == b'\n').filter(|text| !text.is_empty()) {
            let Ok(line) = serde_json::from_slice::<StepLine>(text) else {
                continue;
            };
            if line.step_index < after {
                continue;
            }
            after = line.step_index + 1;
            lines.push(line);
        }
        Ok((whole as u64, lines))
    }

    /// Whether `agy` compacted the session for the request in flight, which
    /// reported `used` tokens before the model said anything of it: the
    /// tokens at or over the model's limit, or a compaction among the
    /// transcript's new lines, which also shows one under a limit `agy` moved.
    async fn compacted(&self, used: u64, model_id: &str) -> bool {
        if used >= u64::from(models::agy_limit(model_id)) {
            return true;
        }
        match self.new_lines().await {
            Ok((_, lines)) => lines.iter().any(StepLine::is_compaction),
            Err(error) => {
                tracing::warn!(event = "antigravity.transcript_unread", node = %self.node, %error, "a session's transcript was not read");
                false
            }
        }
    }

    /// The size of the session's transcript now; none when it has none yet.
    async fn transcript_size(&self) -> Option<u64> {
        let dir = self.held.dir()?;
        let size = dir.output("wc", &["-c", &transcript_path(&self.session)]).await.ok()?;
        std::str::from_utf8(&size).ok()?.split_whitespace().next()?.parse().ok()
    }

    /// Writes request `line`, of id `id`, and reads until its answer.
    async fn ask(&mut self, shared: &Arc<Shared>, id: u64, line: Bytes) -> Result<Value, ProviderFailure> {
        let asked = acp::ask(self.held.control(), &mut self.output, id, line).await;
        answered(shared, asked).await
    }

    /// The failure of a process whose output ended: what it wrote to its
    /// standard error last, else how it ended.
    async fn ended(&self) -> ProviderFailure {
        let end = self.exit.clone().await;
        let unasked = self.channel.unasked();
        if !unasked.is_empty() {
            return failure(format!(
                "Antigravity exited before asking for the results of {}",
                unasked.join(", ")
            ));
        }
        let stderr = self.output.stderr();
        if matches!(end, ProcessEnd::Lost(_)) || stderr.is_empty() {
            return ProviderFailure::no_answer(exit_message(&CLI, &end));
        }
        failure(stderr)
    }

    /// Deletes the session `agy` keeps, whose turn ended: ACP has no request
    /// for it. One left behind goes with its conversation, whose mark stays
    /// until the session went.
    async fn delete_session(&self) {
        let Ok(dir) = own_dir(&self.held) else {
            return;
        };
        let session = &self.session;
        let database = format!("{CONVERSATIONS}/{session}.db");
        let paths = [
            database.clone(),
            format!("{database}-wal"),
            format!("{database}-shm"),
            format!("{CONVERSATIONS}/{session}.meta"),
            format!("{BRAIN}/{session}"),
            format!("{MADE}/{session}"),
        ];
        let args: Vec<&str> = ["-rf", "--"].into_iter().chain(paths.iter().map(String::as_str)).collect();
        if let Err(error) = dir.output("rm", &args).await {
            tracing::warn!(event = "antigravity.fork_kept", node = %self.node, %error, "a session forked for one question was not deleted");
        }
    }

    async fn write(&self, line: Bytes) -> Result<(), ProviderFailure> {
        self.held
            .control()
            .write_stdin(line)
            .await
            .map_err(|error| ProviderFailure::no_answer(format!("Antigravity's input could not be written: {error}")))
    }

    fn id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }
}

impl KeptProcess for Live {
    fn node(&self) -> String {
        self.node.clone()
    }

    fn close(self) -> LocalBoxFuture<'static, ()> {
        Box::pin(Live::close(self))
    }
}

/// The transcript of the session `session`, in its process's directory.
fn transcript_path(session: &str) -> String {
    format!(".gemini/antigravity-cli/brain/{session}/.system_generated/logs/transcript.jsonl")
}

/// Makes a session of Jush's agent, with the request's system prompt, in a
/// process of its own, and writes the history before `input` into its
/// database: the session's id, the filled database and its step counts.
async fn make_session(
    shared: &Arc<Shared>,
    placement: &dyn Placement,
    work: CliWork,
    request: &InferenceRequest,
    input: usize,
    use_recorded: bool,
) -> Result<(String, Bytes, FillStats), ProviderFailure> {
    // A history `agy` would compact before the first request is refused
    // before `agy` spends a summary on it.
    let limit = models::agy_limit(&request.model_id);
    let estimate = text_tokens(&request.system_prompt) + history::tokens(&request.items);
    if estimate >= u64::from(limit) {
        tracing::warn!(
            event = "antigravity.history_refused",
            node = %request.session_id,
            model = %request.model_id,
            tokens = estimate,
            limit,
            "a history over agy's limit was refused as too long before it was written"
        );
        return Err(over_limit(estimate, limit));
    }
    let system_prompt = request.system_prompt.clone();
    let web_search = shared.searches.with_web(request.web_search).web;
    let Placed {
        process,
        config,
        site,
        ..
    } = placement
        .start(
            work,
            Arc::new(move |site| start::maker(site, &system_prompt, web_search)),
            &|_| {},
        )
        .await
        .map_err(|error| ProviderFailure::no_answer(error.0))?;
    let Process {
        output,
        control,
        exit,
    } = process;
    let exit = exit.shared();
    let mut held = HeldProcess::of(control, exit.clone(), Some(config));
    let mut output = Output::new(output);
    let made = async {
        let opened = acp::open(
            held.control(),
            &mut output,
            &start::workspace(&site),
            acp::Open::New,
            &mut |_| {},
        )
        .await;
        let session = session_id(&answered(shared, opened).await?)?;
        held.control().close_stdin().await.map_err(|error| {
            ProviderFailure::no_answer(format!("Antigravity's input could not be written: {error}"))
        })?;
        tokio::time::timeout(MAKER_END, exit.clone())
            .await
            .map_err(|_| ProviderFailure::no_answer("Antigravity did not end after making the session"))?;
        let dir = held
            .dir()
            .ok_or_else(|| failure("Antigravity's session has no directory".to_owned()))?;
        let database = dir
            .read(&format!("{CONVERSATIONS}/{session}.db"))
            .await
            .map_err(|error| ProviderFailure::no_answer(format!("Antigravity's session could not be read: {error}")))?;
        Ok::<_, ProviderFailure>((session, database))
    };
    let made = made.await;
    held.close().await;
    let (session, database) = made?;
    let items = request.items.clone();
    let blocks = request.blocks.clone();
    let (filled, stats) = encode_body(CLI.name, move || {
        history::fill(&database, &items, input, &blocks, use_recorded, web_search)
    })
    .await?
    .map_err(failure)?;
    Ok((session, filled, stats))
}

/// The refusal of a history of `tokens`, at or over `limit`, the tokens at
/// which `agy` compacts by itself: the agent compacts and asks again, so the
/// conversation keeps one history, Jush's.
fn over_limit(tokens: u64, limit: u32) -> ProviderFailure {
    ProviderFailure {
        message: format!(
            "The conversation has about {tokens} tokens, at or over the {limit} at which Antigravity summarizes it by itself."
        ),
        code: Some(ErrorCode::ContextLengthExceeded),
        diagnostics: None,
        retry_after: None,
    }
}

/// The directory of the process `held`, which every turn's process has.
fn own_dir(held: &HeldProcess) -> Result<&dyn ConfigDir, ProviderFailure> {
    held.dir()
        .ok_or_else(|| failure("Antigravity's process has no directory".to_owned()))
}

/// Whether `call`, a call as `agy` describes it, is of Jush's MCP server.
fn own_call(call: &Value) -> bool {
    call.get("name")
        .and_then(Value::as_str)
        .is_some_and(tools::is_server_tool)
}

/// Whether `call`, a call as `agy` describes it, is `agy`'s built-in
/// `search_web` tool.
fn is_web_search_call(call: &Value) -> bool {
    call.get("name").and_then(Value::as_str) == Some(WEB_SEARCH)
}

/// The raw `query` and `domain` carried by a `search_web` ACP `tool_call` or
/// `tool_call_update`, checking `rawInput` and falling back field-by-field to
/// `args`.
fn search_input(update: &Value) -> (Option<String>, Option<String>) {
    let field = |key: &str| {
        ["rawInput", "args"].into_iter().find_map(|container| {
            update
                .get(container)
                .and_then(|object| object.get(key))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        })
    };
    (field("query"), field("domain"))
}

/// A tool's `output` without its images, and the prompt that gives them in
/// order, empty when it has none. The result's own lines name each image,
/// so the result gains no text a vendor that counts bytes would count.
fn images_apart(output: &[ResultPart]) -> (Vec<ResultPart>, Vec<Value>) {
    let mut parts = Vec::with_capacity(output.len());
    let mut images = Vec::new();
    for part in output {
        match part {
            ResultPart::Image(bytes) => images.push(json!({
                "type": "image",
                "data": STANDARD.encode(&bytes.data),
                "mimeType": bytes.media_type,
            })),
            _ => parts.push(part.clone()),
        }
    }
    if images.is_empty() {
        return (parts, images);
    }
    let label = json!({ "type": "text", "text": "[the images of the tool result above, in its order]" });
    (parts, [label].into_iter().chain(images).collect())
}

/// A prompt in flight: its request's id, the model it runs, by Jush's id,
/// the turn it answers, and when it was sent.
struct Prompting {
    id: u64,
    model_id: String,
    turn_id: String,
    sent_at: Timestamp,
}

/// Whether a usage read shows quota left in every limit of `prompt`'s model,
/// its group's. A read that fails, or reports no limit of the model, shows
/// none, so the account counts as used up, as Google said.
async fn quota_left(shared: &Arc<Shared>, prompt: &Prompting) -> bool {
    // Google refuses a request as it arrives, so a read that began after the
    // prompt was sent sees the account at least as used as Google did. A
    // probe answers the read of another request of the account when one is
    // running, which may have begun before this prompt was sent and says
    // nothing of it; then it reads again. A read that begins after that one
    // ended began after the prompt was sent, so two reads always suffice.
    for _ in 0..2 {
        let Ok(snapshot) = shared.quota.probe(ProbeAsk::User).await else {
            return false;
        };
        let read: Vec<_> = snapshot
            .windows
            .iter()
            .filter(|window| window.requested_at.is_some_and(|at| at >= prompt.sent_at))
            .collect();
        if read.is_empty() {
            continue;
        }
        let limits: Vec<_> = read
            .into_iter()
            .filter(|window| {
                window
                    .scope
                    .as_ref()
                    .is_some_and(|scope| scope.model_ids.iter().any(|id| *id == prompt.model_id))
            })
            .collect();
        return !limits.is_empty()
            && limits.iter().all(|window| window.used_percent.is_some_and(|used| used < 100.0));
    }
    false
}

/// What `agy` answered `asked`, or the run's failure where it did not.
async fn answered(
    shared: &Arc<Shared>,
    asked: Result<Result<Value, Refusal>, Unanswered>,
) -> Result<Value, ProviderFailure> {
    match asked {
        Ok(Ok(answer)) => Ok(answer),
        Ok(Err(refusal)) => Err(refused(shared, refusal).await),
        Err(Unanswered::Ended(stderr)) if stderr.is_empty() => {
            Err(ProviderFailure::no_answer("Antigravity ended before it answered"))
        }
        Err(Unanswered::Ended(stderr)) => Err(failure(stderr)),
        Err(Unanswered::Failed(message)) => Err(ProviderFailure::no_answer(message)),
    }
}

/// The failure of a request `agy` refused; a refusal for the sign-in signs
/// the account out.
async fn refused(shared: &Arc<Shared>, refusal: Refusal) -> ProviderFailure {
    match shared.auth.refused(&refusal).await {
        Some(signed_out) => signed_out.failure(),
        None => failure(format!("Antigravity refused the request: {}", refusal.message)),
    }
}

/// The id of the session `session/new` answered.
fn session_id(answered: &Value) -> Result<String, ProviderFailure> {
    answered
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| ProviderFailure::protocol("Antigravity's new session has no id", answered.to_string()))
}

/// Where the input of `items` starts: the user messages they end with, and
/// their end when they end with anything else.
fn input_start(items: &[InferenceItem]) -> usize {
    items
        .iter()
        .rposition(|item| {
            !matches!(
                item,
                InferenceItem::UserMessage { .. }
                    | InferenceItem::UserSteer { .. }
                    | InferenceItem::DeveloperContext { .. }
            )
        })
        .map_or(0, |last| last + 1)
}

/// The user messages, steers, and developer context of `items` with their item
/// indices, in order.
fn indexed_user_messages(
    items: &[InferenceItem],
) -> impl Iterator<Item = (usize, std::borrow::Cow<'_, [UserPart]>)> {
    items.iter().enumerate().filter_map(|(index, item)| match item {
        InferenceItem::UserMessage { content } | InferenceItem::UserSteer { content } => {
            Some((index, std::borrow::Cow::Borrowed(content.as_slice())))
        }
        InferenceItem::DeveloperContext { text } => Some((
            index,
            std::borrow::Cow::Owned(vec![UserPart::Text(text.clone())]),
        )),
        _ => None,
    })
}

/// The user messages, steers, and developer context of `items`, in order.
fn user_messages(items: &[InferenceItem]) -> impl Iterator<Item = std::borrow::Cow<'_, [UserPart]>> {
    indexed_user_messages(items).map(|(_, content)| content)
}

/// The latest result the transcript holds for `tool_use_id`.
fn result_of<'a>(items: &'a [InferenceItem], tool_use_id: &str) -> Option<(&'a [ResultPart], bool)> {
    items.iter().rev().find_map(|item| match item {
        InferenceItem::ToolResult {
            tool_use_id: id,
            output,
            is_error,
        } if id == tool_use_id => Some((output.as_slice(), *is_error)),
        _ => None,
    })
}

/// Whether a later request goes on from `request`, unlike one that asks for
/// something once, such as a title.
fn goes_on(request: &InferenceRequest) -> bool {
    matches!(request.prompt_cache, PromptCache::Session { .. })
}

/// The results among `items` at `from` and after, by their indices, and the
/// prompt that gives them to a session that was not waiting for them.
fn late_results(items: &[InferenceItem], from: usize) -> (Vec<usize>, Vec<Value>) {
    let mut indices = Vec::new();
    let mut blocks = Vec::new();
    for (index, item) in items.iter().enumerate().skip(from) {
        let InferenceItem::ToolResult { output, is_error, .. } = item else {
            continue;
        };
        indices.push(index);
        let (text, images) = images_apart(output);
        let state = if *is_error { "failed" } else { "ended" };
        blocks.push(json!({
            "type": "text",
            "text": format!("[your call that was cut off {state} with this result]\n{}", history::result_text(&text)),
        }));
        blocks.extend(images);
    }
    (indices, blocks)
}

/// The model `request` asks for at its level, as `agy` names it, such as
/// `gemini-4-neon-high`.
fn agy_model(request: &InferenceRequest) -> String {
    match reasoning_effort(request.thinking.as_ref()) {
        Some(level) => format!("{}-{level}", request.model_id),
        None => request.model_id.clone(),
    }
}

/// A user message as ACP content: text, and an image with its bytes; any
/// other medium is named in text.
fn prompt_blocks(content: &[UserPart]) -> Vec<Value> {
    content
        .iter()
        .map(|part| match part {
            UserPart::Text(text) => json!({ "type": "text", "text": text }),
            UserPart::Image(Medium::Bytes(bytes)) => json!({
                "type": "image",
                "data": STANDARD.encode(&bytes.data),
                "mimeType": bytes.media_type,
            }),
            other => json!({ "type": "text", "text": history::part_text(other) }),
        })
        .collect()
}

/// A failure Jush found in what `agy` did, which no retry fixes.
fn failure(message: String) -> ProviderFailure {
    ProviderFailure {
        message,
        code: None,
        diagnostics: None,
        retry_after: None,
    }
}
