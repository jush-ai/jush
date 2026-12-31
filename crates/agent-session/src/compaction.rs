//! Compaction replaces old context with either a summary from a session copy
//! or a direction to read the original exchange, with no summary request.
//!
//! The transcript keeps every block.
//!
//! Compaction runs on tokens only. Its threshold leaves just the room the
//! answer and the summary request need: a summary written late is written once,
//! where an early one is written again and again, each losing detail.
//!
//! A request's bytes and its number of images never start a pass. Images are
//! kept light where they enter, audio is bounded by replay-time eviction rather
//! than summary compaction, and a request the vendor still refuses for its size
//! or combined audio fails the turn with `request_too_large` or
//! `audio_too_large`. The user can still compact at any share after either.
//!
//! Where the vendor's harness keeps the context
//! (`jush_provider_common::ContextKeeper`), it compacts by itself and nothing
//! here does, the user's `compact` included. Only a switch to a model whose
//! context Jush keeps still compacts first, when the history is too long for
//! it.

mod switch;

pub(super) use switch::compact_to_fit;
use switch::Target;

use std::{future::Future, mem, rc::Rc, sync::Arc, time::Duration};

use jush_agent_store::{
    Checkpoint, CheckpointUpdate, EarlierRows, Kind, Rows, SessionStore, StoreError, Switched,
    media::{BlobStore, HeldMedia, ModelView},
};
use jush_agent_transcript::{
    AudioEviction, Compaction, Replay, RequestView, TranscriptLog, compaction_window, history_cut,
    estimate::{blocks_tokens, context_tokens, text_tokens},
    kept_messages, last_assistant_text,
};
use jush_conversation_lane_protocol::{AgentCode, Refusal};
use jush_provider_common::{
    ContextKeeper, ErrorCode, InferenceItem, ToolDefinition, UserPart,
};
use jush_shared_gates::{ActivityGate, GateLease, Purpose, Reservation};
use jush_shared_types::{
    B64Bytes, BlobRef, Block, CompactionMethod, ContextUsage, EXECUTION_SOURCE, Model, ModelSelection,
    NodeId, Timestamp, TokenUsage, TurnId, UserContentBlock, kept_words_budget,
};
use futures_util::future::LocalBoxFuture;
use tokio_util::sync::CancellationToken;

use super::{
    ActionEnd, AgentSession, ErrorReport, SessionConfig, SessionDeps, SessionEvent, SessionShared,
    TurnError,
    cancel::TurnCancel,
    core::{CoreParts, SessionCore, TurnStage, WaitEnd, WaitStart},
    input::InputQueue,
    reports::Watched,
    media::{held, model_view},
    persist,
    breakdown,
    runtime::{
        NewContext, RunningWork, SeenContext, SessionRuntime, StepOutcomes, SystemPrompt,
        ToolInvocation,
    },
    turn,
};

/// The summary instruction: what a session copy receives after the whole
/// history, as one more text block of the user message that ends it when
/// there is one.
pub const COMPACTION_SUMMARY_INSTRUCTION: &str = "Summarize the conversation above as a concise working-memory checkpoint another model continues the work from. Output only the summary: do not continue the conversation, answer anything in it, or call a tool.

This is working memory, not an archive. The resuming model still has its system instructions, pinned documents, the device's files, the user's recent messages as they were written beside this summary, and `jush conversation history` to search, read, or open anything left out. Capture what the user's messages mean for the work, not their words. Keep only what the next turns actively need; omit rules already in the system instructions, detail easily re-read from the device or history, and anything inactive or superseded.

## Goal
## The user's constraints and preferences
## Decisions
Active decisions, why, and what was ruled out.
## Progress
### Done
Active-task milestones; condense finished earlier tasks to a one-line cue for `jush conversation history`.
### In progress
## Next steps
Short ordered steps, high-level for later phases.
## Critical context
Active locations, identifiers, error text, and non-obvious gotchas needed right away.

Write \"(none)\" for an empty section, keep active identifiers exact, and drop inactive ones. When updating an earlier summary, prune aggressively: keep what still actively applies, update what changed, and replace finished or superseded detail with at most a one-line lookup cue.";

/// How many passes a model switch runs to fit the new model's window, and how
/// many a request the vendor refuses for its tokens runs before it fails.
///
/// Bounded so summaries that do not shrink the history enough end instead of
/// looping without end.
pub(super) const MAX_FIT_PASSES: usize = 8;

/// The share of the window in use, in percent, from which the user may
/// compact: below it there is too little to summarize for a summary to free
/// much, and each pass loses detail.
///
/// A threshold of when a summary frees something, not a bound on what Jush
/// holds.
const MANUAL_COMPACTION_PERCENT: u8 = 50;

/// The smallest window in use whose session compacts while idle: on a
/// smaller one, the compaction near the window comes first.
pub(super) const IDLE_COMPACTION_WINDOW: u64 = 300_000;

/// The share of the cache's lifetime, as a fraction, after which an idle
/// session compacts: the summary request then still reads the cache, with
/// room for its own wait.
pub(super) const IDLE_COMPACTION_SHARE: (u32, u32) = (9, 10);

/// The most room the token threshold leaves for the model's answer, and the
/// room it leaves beyond that for the summary request's instruction and the
/// estimate's margin, in tokens.
///
/// Budget arithmetic against the model's context window, which the vendor
/// limits.
const ANSWER_ROOM: u64 = 20_000;
const SUMMARY_ROOM: u64 = 13_000;

/// The recent work a pass keeps as it was written: at least this many
/// estimated tokens, or this share of the window in use when that is less.
///
/// Budget arithmetic against the model's context window, which the vendor
/// limits.
const KEPT_WORK: u64 = 10_000;
const KEPT_WORK_PERCENT: u8 = 15;

/// The window in use for `model`, in tokens: the model's context window, or the
/// limit the user set on it, as the node answers it
/// (`crates/shared-types/src/context_limit.rs`).
///
/// None for a model that reports no window. Every token threshold, the share
/// from which the user may compact and the usage the page shows are of it. It
/// is asked at each use, so a changed limit counts from the next one.
pub(super) async fn window_in_use(s: &SessionShared, model: &ModelSelection) -> Option<u64> {
    let window = s.runtime.context_window(model).await;
    (window > 0).then(|| u64::from(window))
}

/// `percent` of `limit`, rounded down.
fn share(limit: u64, percent: u8) -> u64 {
    limit * u64::from(percent) / 100
}

/// The token threshold of a model that writes up to `output_limit` tokens
/// in a window in use of `window`: the window less room for the answer, at
/// most 20,000 tokens, and 13,000 more, never under half the window.
pub fn token_threshold(window: u64, output_limit: Option<u32>) -> u64 {
    let answer = output_limit.map_or(ANSWER_ROOM, |limit| u64::from(limit).min(ANSWER_ROOM));
    window
        .saturating_sub(answer + SUMMARY_ROOM)
        .max(window / 2)
}

/// When a session compacts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactionConfig {
    /// Whether the session compacts without being asked: before a turn, after a
    /// response or a refusal for its tokens, before a model switch.
    ///
    /// A session copy does not, so its refused summary request comes back to
    /// its pass.
    pub automatic: bool,
}

impl Default for CompactionConfig {
    fn default() -> Self {
        Self { automatic: true }
    }
}

impl CompactionConfig {
    pub(crate) fn automatic(&self) -> bool {
        self.automatic
    }

    /// The token threshold of `model`, whose window in use is `window`;
    /// none for a model that reports no window, and when the session does
    /// not compact by itself.
    pub(crate) fn threshold(&self, window: Option<u64>, model: &Model) -> Option<u64> {
        let window = window.filter(|_| self.automatic)?;
        Some(token_threshold(window, model.output_limit))
    }

    /// Checks one response's usage against the active compaction threshold of
    /// `model`, whose window in use is `window`.
    ///
    /// An input above the model's declared context window is logged as a
    /// warning so anomalous vendor counts remain visible, and still triggers
    /// compaction: vendor backends can accept prompts past their catalog's
    /// default window, and skipping compaction would let context grow
    /// unboundedly.
    pub(crate) fn check(
        &self,
        window: Option<u64>,
        model: &ModelSelection,
        usage: &TokenUsage,
    ) -> ThresholdCheck {
        let input = usage
            .input_tokens
            .saturating_add(usage.cache_read_tokens)
            .saturating_add(usage.cache_write_tokens);
        let model_window = u64::from(model.model.context_window);
        if model_window > 0 && input > model_window {
            tracing::warn!(
                event = "compaction.input_over_window",
                provider = %model.provider_id,
                model = %model.model.id,
                input_tokens = usage.input_tokens,
                cache_read_tokens = usage.cache_read_tokens,
                cache_write_tokens = usage.cache_write_tokens,
                context_window = model_window,
                "a response reported more input than its model's context window; compaction still runs"
            );
        }
        let Some(threshold) = self.threshold(window, &model.model) else {
            return ThresholdCheck::None;
        };
        let tokens = input.saturating_add(usage.output_tokens);
        if tokens >= threshold {
            ThresholdCheck::Reached(Trigger::Usage { tokens, threshold })
        } else {
            ThresholdCheck::Under
        }
    }
}

/// When the session compacts with its current model: never without being
/// asked where the model's vendor keeps the context.
pub(super) fn config_in_use(s: &SessionShared) -> CompactionConfig {
    let config = s.config.compaction;
    CompactionConfig {
        automatic: config.automatic && s.read(SessionCore::context_keeper) == ContextKeeper::Jush,
    }
}

/// What one response's usage said about the active compaction threshold.
pub(crate) enum ThresholdCheck {
    /// No active threshold was checked, or a final answer ended over it.
    None,
    /// Usage fell below the active threshold.
    Under,
    /// Usage reached or exceeded the active threshold.
    Reached(Trigger),
}

/// What started a compaction pass, with the numbers it compared: a pass
/// logs it as it starts, so that no pass is a mystery. Tokens are a
/// request's, as estimated or as the vendor reported them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Trigger {
    /// Before a turn, the estimate for the current model at or over its
    /// token threshold.
    BeforeTurn { estimate: u64, threshold: u64 },
    /// Inside a turn, a response's usage at or over the token threshold.
    Usage { tokens: u64, threshold: u64 },
    /// A request the vendor refused for its tokens
    /// (`context_length_exceeded`), with what it said.
    TokenRefusal { request_id: String, message: String },
    /// Before a model switch, the estimate for the new model at or over its
    /// token threshold.
    ModelSwitch {
        model: String,
        estimate: u64,
        threshold: u64,
    },
    /// The user's `compact` action, at an estimate the server compared with
    /// the share from which the user may compact; none when the estimate
    /// could not be read.
    UserAction {
        estimate: Option<u64>,
        compact_from: Option<u64>,
    },
    /// The session was idle and its prompt cache about to expire, at an
    /// estimate; none when it could not be read.
    Idle { estimate: Option<u64> },
}

impl Trigger {
    /// Logs the pass this trigger starts in `core`'s session.
    fn log(&self, core: &SessionCore) {
        let turn = core.running_turn();
        let turn = turn.as_ref().map(tracing::field::display);
        match self {
            Self::BeforeTurn {
                estimate,
                threshold,
            } => session_log!(
                core,
                info,
                event = "compaction.started",
                node = %core.id,
                turn,
                trigger = "estimate_before_turn",
                estimate,
                threshold,
                "a compaction pass started"
            ),
            Self::Usage { tokens, threshold } => session_log!(
                core,
                info,
                event = "compaction.started",
                node = %core.id,
                turn,
                trigger = "usage_in_turn",
                tokens,
                threshold,
                "a compaction pass started"
            ),
            Self::TokenRefusal {
                request_id,
                message,
            } => session_log!(
                core,
                info,
                event = "compaction.started",
                node = %core.id,
                turn,
                trigger = "vendor_refused",
                provider_request_id = request_id,
                reason = message,
                "a compaction pass started"
            ),
            Self::ModelSwitch {
                model,
                estimate,
                threshold,
            } => session_log!(
                core,
                info,
                event = "compaction.started",
                node = %core.id,
                turn,
                trigger = "model_switch",
                model,
                estimate,
                threshold,
                "a compaction pass started"
            ),
            Self::UserAction {
                estimate,
                compact_from,
            } => session_log!(
                core,
                info,
                event = "compaction.started",
                node = %core.id,
                turn,
                trigger = "user",
                estimate,
                compact_from,
                "a compaction pass started"
            ),
            Self::Idle { estimate } => session_log!(
                core,
                info,
                event = "compaction.started",
                node = %core.id,
                turn,
                trigger = "idle",
                estimate,
                "a compaction pass started"
            ),
        }
    }

    /// What the log calls the trigger.
    fn name(&self) -> &'static str {
        match self {
            Self::BeforeTurn { .. } => "estimate_before_turn",
            Self::Usage { .. } => "usage_in_turn",
            Self::TokenRefusal { .. } => "vendor_refused",
            Self::ModelSwitch { .. } => "model_switch",
            Self::UserAction { .. } => "user",
            Self::Idle { .. } => "idle",
        }
    }
}

/// The estimate of `request` and the token threshold of its model, whose
/// window in use is `window`, when the estimate is at or over it.
fn over_token_threshold(
    s: &SessionShared,
    request: &RequestView,
    system_prompt: &str,
    window: Option<u64>,
) -> Option<(u64, u64)> {
    let threshold = s.config.compaction.threshold(window, request.model())?;
    let estimate = context_tokens(request, system_prompt);
    (estimate >= threshold).then_some((estimate, threshold))
}

/// Runs `work` in the compacting stage, which clients see as the phase
/// `compacting`, and returns to the stage before it.
///
/// A wait for the model pauses meanwhile, since the page shows the pass
/// instead, and starts again at its end.
pub(super) async fn compacting<T>(
    s: &SessionShared,
    work: impl Future<Output = Result<T, TurnError>>,
) -> Result<T, TurnError> {
    let (before, waiting) = s.update(|core| {
        let paused = (core.stage(), core.waited_ms().is_some());
        core.set_stage(TurnStage::Compacting);
        core.stop_waiting(WaitEnd::CompactionPass);
        paused
    });
    let result = work.await;
    if let Some(stage) = before {
        s.update(|core| {
            core.set_stage(stage);
            if waiting {
                core.start_waiting(WaitStart::CompactionEnd);
            }
        });
    }
    result
}

/// The usage the page shows: the estimate of the next request of the current
/// model, with the window in use and the estimate from which the user may
/// compact.
///
/// It reads the media of the blocks the estimate weighs when the session holds
/// nothing for them, as after a restore.
pub(super) async fn context_usage(
    s: &SessionShared,
    cancel: &TurnCancel,
) -> Result<ContextUsage, TurnError> {
    let model = s.read(|core| core.model.clone());
    let window = cancel.guard(window_in_use(s, &model)).await?;
    let prompt = turn::system_prompt(s, &model, cancel).await?;
    super::media::warm_held_audio(s, cancel).await?;
    held(s, cancel, |core| usage_at(core, &prompt, window)).await
}

/// The usage as [`context_usage`] says it, without reading a blob, as
/// opening a conversation reads none: none while a block the estimate weighs
/// references a medium the session holds nothing for.
pub(super) async fn held_context_usage(s: &SessionShared) -> Option<ContextUsage> {
    let model = s.read(|core| core.model.clone());
    let window = window_in_use(s, &model).await;
    let prompt = s.runtime.system_prompt(&model).await.ok()?;
    s.read(|core| usage_at(core, &prompt, window).ok())
}

/// The estimated tokens of the session's next request, without reading a blob
/// or computing the context card's breakdown rows: none while a model switch
/// is pending or a weighed block references an unheld medium.
pub(super) async fn held_context_tokens(s: &SessionShared) -> Option<u64> {
    let model = s.read(|core| {
        (core.model == *core.latest_selection()).then(|| core.model.clone())
    })?;
    let prompt = s.runtime.system_prompt(&model).await.ok()?;
    let text = prompt.text();
    s.read(|core| {
        (core.model == model && core.model == *core.latest_selection())
            .then(|| core.context_estimate(&text).ok())
            .flatten()
    })
}

/// The usage of `core`'s next request with `prompt` in `window`, the window in
/// use, with what fills it; or the blobs to read first.
///
/// A model without a window has no share from which the user may compact: no
/// threshold relieves it, so the user may always compact.
fn usage_at(
    core: &SessionCore,
    prompt: &SystemPrompt,
    window: Option<u64>,
) -> Result<ContextUsage, Vec<BlobRef>> {
    let text = prompt.text();
    let tokens = core.context_estimate(&text)?;
    Ok(ContextUsage {
        tokens,
        window,
        compact_from: window.map(|window| share(window, MANUAL_COMPACTION_PERCENT)),
        kept_by_vendor: core.context_keeper() == ContextKeeper::Vendor,
        rows: breakdown::rows(core, prompt, &text, tokens, window),
        account: core
            .account
            .as_ref()
            .map(|account| account.credential_id.clone()),
    })
}

/// Tells the clients the usage after a response, a pass or an action.
///
/// A media read that fails here leaves the clients with the usage they had: the
/// next request reads the same media and reports its failure where the turn can
/// act on it.
pub(super) async fn report_context_usage(s: &SessionShared, cancel: &TurnCancel) -> Option<u64> {
    let usage = context_usage(s, cancel).await.ok()?;
    let tokens = usage.tokens;
    s.emit(SessionEvent::ContextUsageChanged { usage });
    Some(tokens)
}

/// Why a `compact` frame is refused at `usage`, or none when it is taken.
///
/// Where the vendor keeps the context, none is taken: the model reads the
/// vendor's history, which a summary in Jush's would not change.
///
/// A history whose unfinished turn failed for its size (`size_refused`) takes
/// it at any share: its media, not its tokens, are what the vendor refused, and
/// removing them from replay can let the user continue it.
pub fn compaction_refusal(usage: &ContextUsage, size_refused: bool) -> Option<Refusal> {
    if usage.kept_by_vendor {
        return Some(Refusal::new(
            AgentCode::CompactedByVendor,
            "The provider compacts this conversation itself",
        ));
    }
    if size_refused || usage.admits_compaction() {
        return None;
    }
    let window = usage.window?;
    let used = usage.tokens * 100 / window;
    Some(
        Refusal::new(
            AgentCode::CompactionUnavailable,
            format!("Available from {MANUAL_COMPACTION_PERCENT}% context (now {used}%)"),
        )
        .with_param("thresholdPercent", MANUAL_COMPACTION_PERCENT)
        .with_param("usedPercent", used),
    )
}

/// Whether the turn the history leaves unfinished failed because its
/// request was too large for the vendor (`request_too_large` or
/// `audio_too_large`).
pub(super) fn size_refused(transcript: &TranscriptLog) -> bool {
    transcript.turn_failure().is_some_and(|error| {
        matches!(
            error.code.as_deref(),
            Some(code)
                if code == ErrorCode::RequestTooLarge.as_str()
                    || code == ErrorCode::AudioTooLarge.as_str()
        )
    })
}

/// Before a turn: compacts while the history stays over the current model's
/// token threshold and each pass reduces the estimate (for example when a
/// halved pass cleared only the first part of an oversized history). A
/// request's size never starts a pass, and nothing does where the vendor keeps
/// the context.
pub(super) async fn preflight(s: &Rc<SessionShared>, cancel: &TurnCancel) -> Result<(), TurnError> {
    if !config_in_use(s).automatic() {
        return Ok(());
    }
    let model = s.read(|core| core.model.clone());
    let window = cancel.guard(window_in_use(s, &model)).await?;
    let system_prompt = turn::system_prompt(s, &model, cancel).await?.text();
    let replayed_weight = |view: &jush_agent_store::media::ModelView| {
        s.read(|core| {
            let request = core.request_view(view);
            let start = jush_agent_transcript::replay_start(&view.blocks);
            jush_agent_transcript::estimate::blocks_tokens(&view.blocks[start..], &request)
        })
    };
    let view = model_view(s, cancel).await?;
    let Some((mut estimate, mut threshold)) = s.read(|core| {
        over_token_threshold(s, &core.request_view(&view), &system_prompt, window)
    }) else {
        return Ok(());
    };
    let mut weight = replayed_weight(&view);
    compacting(s, async {
        for _ in 0..MAX_FIT_PASSES {
            let trigger = Trigger::BeforeTurn {
                estimate,
                threshold,
            };
            if !run_pass(s, cancel, &trigger).await? {
                break;
            }
            let view = model_view(s, cancel).await?;
            let Some((next_estimate, next_threshold)) = s.read(|core| {
                over_token_threshold(s, &core.request_view(&view), &system_prompt, window)
            }) else {
                break;
            };
            // Compare replayed block weight rather than anchored vs unanchored
            // context totals so an anchor-to-unanchored transition after a
            // halved pass does not hide real progress.
            let next_weight = replayed_weight(&view);
            if next_weight >= weight {
                break;
            }
            estimate = next_estimate;
            threshold = next_threshold;
            weight = next_weight;
        }
        Ok(())
    })
    .await
}

/// One pass, from its trigger to its recorded outcome. Returns whether the
/// pass replaced any context.
pub(super) async fn run_pass(
    s: &Rc<SessionShared>,
    cancel: &TurnCancel,
    trigger: &Trigger,
) -> Result<bool, TurnError> {
    Ok(logged_pass(s, cancel, trigger, Pass::Ordinary).await?.0)
}

#[derive(Clone, Copy)]
enum Pass<'a> {
    Ordinary,
    Outgoing(&'a Target),
    Selected(&'a Target),
}

impl<'a> Pass<'a> {
    fn target(self) -> Option<&'a Target> {
        match self {
            Self::Ordinary => None,
            Self::Outgoing(target) | Self::Selected(target) => Some(target),
        }
    }
}

async fn logged_pass(
    s: &Rc<SessionShared>,
    cancel: &TurnCancel,
    trigger: &Trigger,
    kind: Pass<'_>,
) -> Result<(bool, CompactionMethod), TurnError> {
    s.read(|core| trigger.log(core));
    let began = s.read(|core| core.clock().now());
    let tokens_before = held_context_usage(s).await.map(|usage| usage.tokens);
    let mut facts = PassFacts::default();
    let idle = matches!(trigger, Trigger::Idle { .. });
    let result = pass(s, cancel, &mut facts, idle, began, kind).await;
    let outcome = match &result {
        Ok(true) => "done",
        Ok(false) => "no_gain",
        Err(TurnError::Cancelled) => "stopped",
        Err(TurnError::Failed(..)) => "failed",
    };
    let ms = s.read(|core| u64::try_from(core.clock().now().as_millisecond() - began.as_millisecond()).unwrap_or(0));
    s.read(|core| {
        let turn = core.running_turn();
        session_log!(
            core,
            info,
            event = "compaction.ended",
            node = %core.id,
            turn = turn.as_ref().map(tracing::field::display),
            trigger = trigger.name(),
            method = facts.method.as_ref().map(tracing::field::display),
            outcome,
            code = match &result {
                Err(TurnError::Failed(report, _)) => report.code.as_deref(),
                _ => None,
            },
            tokens_before,
            tokens_after = facts.tokens_after,
            window_tokens = facts.window_tokens,
            summary_tokens = facts.summary_tokens,
            kept_tail_tokens = facts.kept_tokens,
            attempts = facts.attempts,
            ms,
            "a compaction pass ended"
        );
    });
    if matches!(result, Ok(true)) {
        s.update(SessionCore::count_compaction);
        // The next request writes the compacted context anew, and its answer
        // tells when it compacts while idle.
        s.emit(SessionEvent::IdleCompactionDue { due: None });
    }
    result.map(|installed| (installed, facts.method.expect("a completed pass resolved its method")))
}

/// What a pass learned as it ran, for its end line.
#[derive(Default)]
struct PassFacts {
    method: Option<CompactionMethod>,
    /// The tokens of the blocks the pass replaces.
    window_tokens: Option<u64>,
    summary_tokens: Option<u64>,
    /// The tokens of the user's messages the boundary keeps.
    kept_tokens: Option<u64>,
    /// The context's estimate once the pass wrote its boundary.
    tokens_after: Option<u64>,
    /// How many summary requests it took, a request too long for the
    /// context asking again with less.
    attempts: u32,
}

struct CompactionPlan {
    /// The absolute index of the first block to retain.
    cut: usize,
    content: Compaction,
    compacted_tokens: u64,
}

/// Only the plan differs. Replay, running work, persistence and reclamation
/// must agree on the same boundary for both methods.
async fn pass(
    s: &Rc<SessionShared>,
    cancel: &TurnCancel,
    facts: &mut PassFacts,
    idle: bool,
    began: Timestamp,
    kind: Pass<'_>,
) -> Result<bool, TurnError> {
    let method = cancel.guard(s.runtime.compaction_method()).await?.map_err(StoreError::Failed)?;
    facts.method = Some(method);
    let target = kind.target();
    let obsolete = || target.is_some_and(|target| target.changed.is_cancelled());
    if obsolete() || s.read(|core| !core.transcript.pending_tool_calls().is_empty()) {
        return Ok(false);
    }
    let view = model_view(s, cancel).await?;
    let plan = match method {
        CompactionMethod::Summary => {
            if let Pass::Selected(target) = kind {
                return target.summarize(s, cancel, &view, facts, began).await;
            }
            let summary = summary_plan(s, cancel, &view, facts, target).await;
            cancel.check()?;
            if obsolete() { return Ok(false) }
            match summary {
                // Only an outgoing summary can fail over. Reading the method,
                // loading the view, or saving a boundary must fail the turn.
                Err(TurnError::Failed(report, _)) if target.is_some() && s.read(SessionCore::changing_model) => {
                    s.read(|core| session_log!(
                        core, info,
                        event = "compaction.handoff",
                        node = %core.id,
                        code = report.code.as_deref(),
                        model = core.landing_selection().model.id,
                        "the outgoing model could not summarize the history"
                    ));
                    None
                }
                other => other?,
            }
        }
        CompactionMethod::History => {
            let cut = cancel.guard(history_cut(&view.blocks, view.start, s.store.as_ref())).await??;
            cut.map(|(cut, range)| {
                let compacted_tokens = s.read(|core| {
                    blocks_tokens(&view.blocks[..cut - view.start], &core.request_view(&view))
                });
                facts.window_tokens = Some(compacted_tokens);
                facts.kept_tokens = Some(0);
                CompactionPlan { cut, content: Compaction::History(range), compacted_tokens }
            })
        }
    };
    let Some(plan) = plan else {
        return Ok(false);
    };
    let running = running_context(&cancel.guard(s.runtime.running_work()).await?);
    cancel.check()?;
    if obsolete() { return Ok(false) }
    facts.summary_tokens = Some(plan.content.summary_tokens());
    let boundary = Boundary {
        content: plan.content, compacted_tokens: plan.compacted_tokens, idle, began, running,
    };
    if method == CompactionMethod::Summary && let Some(target) = target
        && s.read(SessionCore::changing_model)
        && !target.progress(s, &view, plan.cut - view.start, &boundary)
    {
        return Ok(false);
    }
    s.update(|core| boundary.install(core, plan.cut));
    persist::flush(s).await?;
    facts.tokens_after = report_context_usage(s, cancel).await;
    Ok(true)
}

/// Ask the current model for a summary, extending the cached request first.
/// If it does not fit, try the window alone and then halve it down to one
/// block past the last boundary.
async fn summary_plan(
    s: &Rc<SessionShared>,
    cancel: &TurnCancel,
    view: &ModelView,
    facts: &mut PassFacts,
    target: Option<&Target>,
) -> Result<Option<CompactionPlan>, TurnError> {
    let model = s.read(|core| core.model.clone());
    let window_tokens = cancel.guard(window_in_use(s, &model)).await?;
    let budget = kept_work(window_tokens);
    let max_tail = window_tokens.map(|window| token_threshold(window, model.model.output_limit));
    let words = kept_words_budget(window_tokens);
    let window = s.read(|core| {
        let window = compaction_window(&core.request_view(view), &core.model, budget, max_tail);
        // A window of a boundary and its marker, or of a clear, alone would
        // only summarize a summary again, or a note.
        let first = view.blocks[window.start..window.cut]
            .iter()
            .position(|block| {
                !matches!(
                    block,
                    Block::CompactionBoundary(_) | Block::CompactionMarker(_) | Block::Clear(_)
                )
            })
            .map(|offset| window.start + offset)?;
        Some((window.start, window.cut, first))
    });
    let Some((start, mut cut, first)) = window else {
        return Ok(None);
    };
    // The window always holds `first`, the block after the previous
    // boundary and its marker: `cut` never falls below `first + 1`. The
    // first request carries the whole history with signed reasoning kept
    // (cache-warm). If a refusal or overload hits while signed reasoning is
    // present, one retry drops signed reasoning on a fresh runtime before
    // falling back to window shrinking on token/audio overflow.
    let mut whole = true;
    let mut retire_reasoning = false;
    loop {
        let (compacted_tokens, kept, has_signed_reasoning) = s.read(|core| {
            let request = core.request_view(view);
            let window = &view.blocks[start..cut];
            let sent = if whole {
                &view.blocks[start..]
            } else {
                window
            };
            let tokens = blocks_tokens(window, &request);
            (
                tokens,
                kept_messages(window, view.start + start, words),
                request.has_active_signed_reasoning(sent),
            )
        });
        facts.window_tokens = Some(compacted_tokens);
        facts.kept_tokens = Some(kept.iter().map(|message| text_tokens(&message.text)).sum());
        facts.attempts += 1;
        // The copy holds what it sends by reference, with the bytes the
        // session holds for it.
        let (history, held, audio_eviction) = s.read(|core| {
            let base = view.start + start;
            let blocks = core.transcript.from(base);
            let history = if whole {
                blocks.to_vec()
            } else {
                blocks[..cut - start].to_vec()
            };
            let held = core.media.select(&history);
            let audio_eviction = core
                .audio_eviction()
                .and_then(|eviction| eviction.shifted(base));
            (history, held, audio_eviction)
        });
        let can_retire_reasoning = !retire_reasoning && has_signed_reasoning;
        let source = SummarySource::Current {
            switch: target.map(|target| &target.changed), audio_eviction, retire_reasoning,
        };
        let summary = summarize(s, history, held, source, cancel).await?;
        cancel.check()?;
        if source.obsolete() { return Ok(None) }
        match summary {
            Summary::Written(summary) if summary.is_empty() => return Ok(None),
            Summary::Written(text) => return Ok(Some(CompactionPlan {
                cut: view.start + cut,
                content: Compaction::Summary { text, kept },
                compacted_tokens,
            })),
            Summary::Refused(failure) => {
                if can_retire_reasoning
                    && (failure.over_window() || failure.is(ErrorCode::RequestTooLarge) || failure.is(ErrorCode::Overloaded))
                    && failure.retry_after.is_none_or(|wait| wait <= s.config.retry.max_delay)
                {
                    if let Some(wait) = failure.retry_after {
                        cancel.guard(source.wait(tokio::time::sleep(wait))).await?;
                    }
                    log_retire_reasoning(s, &failure.report, whole, cut);
                    retire_reasoning = true;
                    continue;
                }
                if !failure.over_window() { return Err(TurnError::failed(failure.report)) }
                // The request itself exceeds the context. Ask again, in this
                // order:
                //
                // - for the window alone, when the history went on after it;
                // - for the first half of the window, unless no smaller window
                //   is left.
                //
                // Then the overflow fails the pass like any other failure of
                // the summary request.
                if mem::take(&mut whole) && cut < view.blocks.len() {
                    continue;
                }
                if cut <= first + 1 {
                    return Err(TurnError::failed(failure.report));
                }
                cut = (start + (cut - start) / 2).max(first + 1);
            }
        }
    }
}

fn kept_work(window: Option<u64>) -> u64 {
    window.map_or(KEPT_WORK, |window| KEPT_WORK.min(share(window, KEPT_WORK_PERCENT)))
}

/// The same boundary and marker go into a projected replay and the
/// transcript. Only installation affects the session and its media.
#[derive(Clone)]
struct Boundary {
    content: Compaction,
    compacted_tokens: u64,
    idle: bool,
    began: Timestamp,
    running: Option<NewContext>,
}

impl Boundary {
    fn write(
        self,
        log: &mut TranscriptLog,
        cut: usize,
        model: &ModelSelection,
        turn: Option<&TurnId>,
    ) -> Option<NewContext> {
        let boundary = log.insert_compaction_boundary(
            cut, model, self.content, turn,
        );
        log.push_compaction_marker(model, boundary, self.compacted_tokens, self.idle, self.began);
        self.running
    }

    fn install(self, core: &mut SessionCore, cut: usize) {
        let turn = core.running_turn();
        let running = self.write(&mut core.transcript, cut, &core.model, turn.as_ref());
        core.reset_audio_eviction();
        core.commit();
        // The new prefix starts a cache of its own.
        core.take_account(None);
        if let Some(news) = running {
            core.push_context(news, false);
        }
        core.release_media();
    }
}

fn running_context(running: &RunningWork) -> Option<NewContext> {
    Some(NewContext {
        source: EXECUTION_SOURCE.to_owned(),
        text: running_text(running)?,
        instructions: Vec::new(),
        cwd: None,
        capabilities: None,
    })
}

/// The text of the `context` block a pass appends after its marker.
///
/// It names each command of the agent that still runs, by its number and title,
/// and each of its live subagents, by its number and description; none when
/// nothing runs.
fn running_text(running: &RunningWork) -> Option<String> {
    if running.commands.is_empty() && running.subagents.is_empty() {
        return None;
    }
    let mut lines = vec!["[Still running after compaction]".to_owned()];
    for (command, title) in &running.commands {
        lines.push(if title.is_empty() {
            format!("Command {command} is still running.")
        } else {
            format!("Command {command} ({title}) is still running.")
        });
    }
    for (number, description) in &running.subagents {
        lines.push(if description.is_empty() {
            format!("Subagent {number} is still working.")
        } else {
            format!("Subagent {number} ({description}) is still working.")
        });
    }
    Some(lines.join("\n"))
}

fn log_retire_reasoning(s: &SessionShared, report: &ErrorReport, whole: bool, cut: usize) {
    s.read(|core| {
        let turn = core.running_turn();
        let turn = turn.as_ref().map(tracing::field::display);
        session_log!(
            core,
            info,
            event = "compaction.retire_reasoning",
            node = %core.id,
            turn,
            cause = report.code.as_deref(),
            whole,
            cut,
            "summary request failed with signed reasoning; retrying once without signed reasoning"
        );
    });
}

/// Joins the summary instruction to the user input before it, as one more text
/// block of that message.
///
/// The instruction is the last item of a session copy's request. As a message
/// of its own, the Claude Code CLI would join the two by adding a line break to
/// the input's last text, which changes a block the vendor may have cached.
///
/// The block keeps its vendor entries; a provider whose entry recorded the
/// input extends it with the blocks the item gained. After a tool's results the
/// instruction stays an item of its own, which the providers put in the
/// results' message.
pub(super) fn join_instruction(replayed: &mut Replay) {
    let [.., previous, InferenceItem::UserMessage { content }] = replayed.items.as_slice() else {
        return;
    };
    let instruction = matches!(
        content.as_slice(),
        [UserPart::Text(text)] if text == COMPACTION_SUMMARY_INSTRUCTION
    );
    let after_input = matches!(
        previous,
        InferenceItem::UserMessage { .. } | InferenceItem::UserSteer { .. }
    );
    if !(instruction && after_input) {
        return;
    }
    let Some(InferenceItem::UserMessage { content: instruction }) = replayed.items.pop() else {
        return;
    };
    if let Some(InferenceItem::UserMessage { content } | InferenceItem::UserSteer { content }) =
        replayed.items.last_mut()
    {
        content.extend(instruction);
    }
    // The instruction's block gives no item now.
    replayed.blocks.pop();
}

/// What a summary request came back with.
enum Summary {
    /// The trimmed text of the copy's answer.
    Written(String),
    Refused(SummaryFailure),
}

struct SummaryFailure {
    report: Box<ErrorReport>,
    retry_after: Option<Duration>,
    account: Option<String>,
}

impl SummaryFailure {
    fn is(&self, code: ErrorCode) -> bool {
        self.report.code.as_deref() == Some(code.as_str())
    }

    fn over_window(&self) -> bool {
        self.is(ErrorCode::ContextLengthExceeded) || self.is(ErrorCode::AudioTooLarge)
    }

    fn on(self, model: &ModelSelection) -> TurnError {
        TurnError::Failed(self.report, Some(Box::new(crate::FailedRequest {
            model: model.clone(), account: self.account,
        })))
    }
}

/// What one summary request's answer held.
enum Answer {
    Summary(Summary),
    /// A call of a tool and no text: a failed summary request.
    OnlyCalls,
}

/// The failure of a summary request answered twice with a call and no text.
const ONLY_CALLS: &str = "The model answered the summary request with a tool call and no summary.";

#[derive(Clone, Copy)]
enum SummarySource<'a> {
    Current {
        switch: Option<&'a CancellationToken>,
        audio_eviction: Option<AudioEviction>,
        retire_reasoning: bool,
    },
    Selected(&'a Target),
}

impl<'a> SummarySource<'a> {
    fn changed(self) -> Option<&'a CancellationToken> {
        match self {
            Self::Current { switch, .. } => switch,
            Self::Selected(target) => Some(&target.changed),
        }
    }

    fn obsolete(self) -> bool {
        self.changed().is_some_and(CancellationToken::is_cancelled)
    }

    async fn wait<F: Future>(self, future: F) -> Option<F::Output> {
        match self.changed() {
            Some(changed) => changed.run_until_cancelled(future).await,
            None => Some(future.await),
        }
    }
}

/// Asks a session copy of `history`, holding `media`, for its summary. The copy runs
/// no tool: text beside a call is the summary, and an answer of calls without text is
/// a failed summary request, retried as one; a second such answer fails the pass.
async fn summarize(
    s: &Rc<SessionShared>,
    history: Vec<Block>,
    media: HeldMedia,
    source: SummarySource<'_>,
    cancel: &TurnCancel,
) -> Result<Summary, TurnError> {
    let policy = s.config.retry;
    let mut attempt = 1;
    loop {
        cancel.check()?;
        if source.obsolete() { return Ok(Summary::Written(String::new())) }
        match ask_copy(
            s,
            history.clone(),
            media.clone(),
            source,
            cancel,
        )
        .await?
        {
            Answer::Summary(summary) => return Ok(summary),
            Answer::OnlyCalls if attempt >= 2 => {
                return Err(TurnError::failed(Box::new(ErrorReport::agent(
                    AgentCode::SummaryMissing,
                    ONLY_CALLS,
                ))));
            }
            Answer::OnlyCalls => {
                let delay = policy.delay(attempt, None);
                s.emit(SessionEvent::RetryScheduled {
                    attempt,
                    delay_ms: u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                    code: Some(AgentCode::SummaryMissing.to_string()),
                    diagnostics: None,
                });
                cancel.guard(source.wait(tokio::time::sleep(delay))).await?;
                attempt += 1;
            }
        }
    }
}

/// One summary request: a session copy of `history`, holding `media`,
/// sends it. A stop stops the copy and then the action; the copy is closed on
/// every path, and its retry reports reach the session's listeners.
async fn ask_copy(
    s: &Rc<SessionShared>,
    history: Vec<Block>,
    media: HeldMedia,
    source: SummarySource<'_>,
    cancel: &TurnCancel,
) -> Result<Answer, TurnError> {
    let base = history.len();
    let copy = session_copy(s, history, media, source);
    let forward = {
        let session = Rc::downgrade(s);
        copy.subscribe(move |event| {
            if let SessionEvent::RetryScheduled { .. } = event
                && let Some(s) = session.upgrade()
            {
                s.emit(event.clone());
            }
        })
    };
    let instruction = vec![UserContentBlock::Text {
        text: COMPACTION_SUMMARY_INSTRUCTION.to_owned(),
    }];
    let turn =
        TurnId::try_from(s.ids.next_id()).expect("an id source never gives an empty identity");
    let handle = copy
        .send(instruction, turn)
        .expect("a new session copy admits its one message");
    let answered = cancel.guard(source.wait(handle)).await;
    let outcome = match answered {
        Err(stopped) => {
            copy.abort().await;
            Err(stopped)
        }
        Ok(None) => {
            copy.abort().await;
            Ok(Answer::Summary(Summary::Written(String::new())))
        }
        Ok(Some(Ok(ActionEnd::Completed))) => Ok(copy.shared.read(|core| {
            let blocks = core.transcript.blocks();
            // A stream that ended after a partial delta isn't a summary.
            if source.changed().is_some() && !matches!(blocks[base..].last(), Some(Block::Response(_))) {
                return Answer::Summary(Summary::Written(String::new()));
            }
            let text = jush_shared_types::trim(last_assistant_text(blocks, base)).to_owned();
            let called = blocks[base..]
                .iter()
                .any(|block| matches!(block, Block::ToolCall(_)));
            if text.is_empty() && called {
                Answer::OnlyCalls
            } else {
                Answer::Summary(Summary::Written(text))
            }
        })),
        Ok(Some(Ok(_))) => Ok(Answer::Summary(Summary::Written(String::new()))),
        Ok(Some(Err(report))) => Ok(Answer::Summary(Summary::Refused(copy.shared.read(|core| {
            SummaryFailure {
                report,
                retry_after: core.last_failure_retry_after(),
                account: core.account.as_ref().map(|account| account.credential_id.clone()),
            }
        })))),
    };
    drop(forward);
    // A copy saves nowhere, so its final save cannot fail.
    let _ = copy.dispose().await;
    outcome
}

/// A session copy of `history`.
///
/// The copy has:
///
/// - the session's id, which its requests carry so that the vendor keeps them
///   with the session's;
/// - the summarizing model (with persistent reasoning clamped), retry
///   policy, system prompt and tools;
/// - the existing prefix's cache and account only on the current model;
/// - the bytes the session holds for the history's media.
///
/// It sends one request and runs no tool, never compacts, saves nowhere, and
/// runs inside the session's action without an admission of its own.
///
/// It is neither a subagent, which starts with an empty transcript and lives in
/// the session tree, nor a Fork, a persistent root at an earlier message. It
/// copies part of the history in memory for one summary request, is closed on
/// every path, and nothing it does changes the session's transcript.
fn session_copy(
    s: &Rc<SessionShared>,
    history: Vec<Block>,
    media: HeldMedia,
    source: SummarySource<'_>,
) -> AgentSession {
    let parts = s.read(|core| {
        let (model, provider, account) = match source {
            SummarySource::Selected(target) => {
                (&target.model, core.landing_runtime().fresh(), None)
            }
            SummarySource::Current { retire_reasoning, .. } => {
                let held = core.provider.held().expect("no provider run during compaction");
                let runtime = if retire_reasoning { held.fresh() } else { held.for_compaction() };
                (&core.model, runtime, core.account.clone())
            }
        };
        CoreParts {
            id: core.id.clone(),
            // A summary request is a single non-tool checkpoint, never an uncapped
            // persistent turn. Clamp `persistent` to `low` (else the lowest
            // non-persistent effort) while leaving fixed non-persistent efforts
            // untouched; providers with in-band reasoning updates keep the
            // window's baseline effort and switch via `configuration_update`.
            model: model.clone().without_persistent_low(),
            provider,
            transcript: TranscriptLog::new(history, s.ids.clone(), core.clock()),
            media,
            tools: core.tools.clone(),
            inputs: InputQueue::default(),
            watched: Watched::default(),
            edits: Vec::new(),
            account,
            turn_speed: None,
            assignment_progress: None,
            one_request: true,
            // The summary request belongs to the turn the pass runs in, which
            // its usage ledger row names.
            request_turn: core.running_turn(),
            ids: s.ids.clone(),
            clock: core.clock(),
            runtime: s.runtime.clone(),
        }
    });
    let deps = SessionDeps {
        runtime: Rc::new(CopyRuntime {
            session: s.runtime.clone(),
            admission: ActivityGate::new(),
        }),
        store: Rc::new(NoStore),
        ids: s.ids.clone(),
        clock: parts.clock.clone(),
        config: SessionConfig {
            compaction: CompactionConfig { automatic: false },
            ..s.config
        },
    };
    let mut core = SessionCore::new(parts);
    if let SummarySource::Current { audio_eviction, retire_reasoning, .. } = source {
        if let Some(eviction) = audio_eviction {
            core.set_audio_eviction(eviction);
        }
        core.set_retire_all_reasoning(retire_reasoning);
    }
    AgentSession::start(core, deps)
}

/// A session copy's view of its session's runtime.
///
/// It has the same prompts and tools, which its request declares but never
/// runs, and an admission of its own that nothing reserves. It has no context
/// text, which the history already carries, and no identity before the
/// instruction, which is one text block.
struct CopyRuntime {
    session: Rc<dyn SessionRuntime>,
    admission: ActivityGate,
}

impl SessionRuntime for CopyRuntime {
    fn enter_action(&self) -> LocalBoxFuture<'_, GateLease> {
        Box::pin(self.admission.enter(Purpose::Demand))
    }

    fn reserve_edit(&self) -> LocalBoxFuture<'_, Result<Option<Reservation>, String>> {
        Box::pin(async { Err("A session copy is never edited".to_owned()) })
    }

    fn system_prompt<'a>(
        &'a self,
        model: &'a ModelSelection,
    ) -> LocalBoxFuture<'a, Result<SystemPrompt, String>> {
        self.session.system_prompt(model)
    }

    fn current_model<'a>(&'a self, model: &'a ModelSelection) -> LocalBoxFuture<'a, ModelSelection> {
        self.session.current_model(model)
    }

    fn context_window<'a>(&'a self, model: &'a ModelSelection) -> LocalBoxFuture<'a, u32> {
        self.session.context_window(model)
    }

    fn preamble(&self) -> LocalBoxFuture<'_, Option<String>> {
        Box::pin(async { None })
    }

    fn context<'a>(
        &'a self,
        _seen: &'a [SeenContext<'a>],
        _turn: &'a TurnId,
        _meta: crate::runtime::ContextMeta<'a>,
    ) -> LocalBoxFuture<'a, Vec<NewContext>> {
        Box::pin(async { Vec::new() })
    }

    fn tools(&self) -> Arc<[ToolDefinition]> {
        self.session.tools()
    }

    /// The summary request is its session's agent's.
    fn agent(&self) -> Option<u64> {
        self.session.agent()
    }

    /// It serves its session's conversation.
    fn conversation(&self) -> Option<String> {
        self.session.conversation()
    }

    fn web_search(&self) -> bool {
        self.session.web_search()
    }

    fn is_below(&self, node: &NodeId) -> bool {
        self.session.is_below(node)
    }

    /// The copy runs one request and no tool, so it never asks for a step;
    /// one asked for runs nothing.
    fn invoke_step(&self, _calls: Vec<ToolInvocation>) -> StepOutcomes<'_> {
        Box::pin(futures_util::stream::empty())
    }
}

/// The store of a session copy: nothing of it is saved.
struct NoStore;

/// The blob namespace of a session copy, which stores nothing: a put names
/// the bytes by their SHA-256, and a get finds nothing.
struct Unstored;

impl BlobStore for Unstored {
    fn put(&self, bytes: B64Bytes) -> LocalBoxFuture<'_, Result<BlobRef, StoreError>> {
        Box::pin(async move {
            // Hashing a large medium would hold the shard's thread.
            tokio::task::spawn_blocking(move || BlobRef::of(&bytes))
                .await
                .map_err(|error| StoreError::Failed(error.to_string()))
        })
    }

    fn get<'a>(
        &'a self,
        _blob: &'a BlobRef,
    ) -> LocalBoxFuture<'a, Result<Option<B64Bytes>, StoreError>> {
        Box::pin(async { Ok(None) })
    }
}

impl SessionStore for NoStore {
    fn save(&self, _update: CheckpointUpdate) -> LocalBoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async { Ok(()) })
    }

    fn load(&self) -> LocalBoxFuture<'_, Result<Option<Checkpoint>, StoreError>> {
        Box::pin(async { Ok(None) })
    }

    // The copy holds the whole history it sends, from its first block, so
    // it reads nothing before it.
    fn blocks(&self, _range: std::ops::Range<usize>) -> LocalBoxFuture<'_, Result<Rows, StoreError>> {
        Box::pin(async { Err(StoreError::Failed("a summary's session stores no blocks".to_owned())) })
    }

    fn position<'a>(&'a self, _id: &'a jush_shared_types::BlockId) -> LocalBoxFuture<'a, Result<Option<usize>, StoreError>> {
        Box::pin(async { Ok(None) })
    }

    fn last_of(&self, _kind: Kind, _end: usize) -> LocalBoxFuture<'_, Result<Option<usize>, StoreError>> {
        Box::pin(async { Ok(None) })
    }

    fn next_of(&self, _kind: Kind, _from: usize) -> LocalBoxFuture<'_, Result<Option<usize>, StoreError>> {
        Box::pin(async { Ok(None) })
    }

    fn blocks_of(
        &self,
        _kinds: Vec<Kind>,
        _range: std::ops::Range<usize>,
    ) -> LocalBoxFuture<'_, Result<Vec<(usize, jush_shared_types::Block)>, StoreError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn turn_position<'a>(&'a self, _turn: &'a jush_shared_types::TurnId) -> LocalBoxFuture<'a, Result<Option<usize>, StoreError>> {
        Box::pin(async { Ok(None) })
    }

    fn earlier(&self, _end: usize) -> LocalBoxFuture<'_, Result<EarlierRows, StoreError>> {
        Box::pin(async { Ok(EarlierRows::default()) })
    }

    fn prefix(&self, _length: usize) -> LocalBoxFuture<'_, Result<Option<jush_agent_store::StoredPrefix>, StoreError>> {
        Box::pin(async { Err(StoreError::Failed("a summary's session stores no rows".to_owned())) })
    }

    fn switch(&self, _position: usize, _version: u32, _held_from: usize) -> LocalBoxFuture<'_, Result<Switched, StoreError>> {
        // The copy runs one summary request and admits no switch.
        Box::pin(async { Err(StoreError::Failed("a summary's session keeps no versions".to_owned())) })
    }

    fn blobs(&self) -> &dyn BlobStore {
        &Unstored
    }
}
