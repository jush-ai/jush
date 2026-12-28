//! A session's runtime and its runs (`live.rs`).
//!
//! The runtime keeps at most one process. A run takes it when it serves the
//! request, else starts a new one, and hands it back only where the
//! conversation can go on in it: at a call of a tool, whose result the next
//! run delivers, and at the turn's end. It hands it back before the run's
//! last event, since the agent may stop reading there. Every other end closes
//! it, SIGTERM first.
//!
//! Once the session's action ends, the process is idle until the next run
//! takes it, and takes a seat among its machine's idle processes, which may
//! close it meanwhile (`crates/provider-subscription-cli/src/idle.rs`).
//!
//! A run reports its last model request's tokens, uncached input, cache read
//! and output, as the session's transcript holds them (`live.rs`): the
//! context the next request carries, which the agent compacts by. A run that
//! made no request, as one that delivers a result while `agy` runs the next
//! call of the same response, reports none. The input the usage ledger
//! counts misses the requests `agy` makes inside a run, since counting two
//! requests in one response would read as twice the context. A run whose
//! transcript was not read reports what ACP gives: each request's tokens
//! together, and a turn's split into them only at its end, summed over its
//! requests, so its last run splits its input as the turn's is split and
//! reports the turn's output.
//!
//! The model's context window is no larger than the limit at which `agy`
//! compacts by itself (`models.rs`), so the agent compacts first, unless
//! `agy` keeps the sessions (`kept.rs`) and compacts them. A
//! compaction `agy` makes anyway fails the run as too long (`live.rs`); one
//! the run does not see until the transcript's lines are read at its end is
//! logged, so a limit that moved is seen.

use std::rc::Rc;
use std::sync::Arc;

use async_stream::stream;
use futures_util::future::LocalBoxFuture;
use futures_util::stream::Stream;
use jush_provider_common::{
    ContextKeeper, InferenceRequest, MediaKinds, ProviderEvent, ProviderFailure, ProviderRun, ProviderRuntime, RequestLimits,
    Searches,
};
use jush_provider_subscription_cli::{Placement, ProcessSlot};
use jush_shared_types::{Model, TokenUsage};

use crate::live::{Live, Next, StepLine, TurnUsage};
use crate::{CLI, Sessions, Shared};

/// A session's runtime.
pub(crate) struct AgyRuntime {
    shared: Arc<Shared>,
    placement: Rc<dyn Placement>,
    /// The process kept from the last run.
    slot: ProcessSlot<Live>,
    /// Whether it asks a question about a conversation it is not of, such as
    /// a compaction's.
    copy: bool,
}

impl AgyRuntime {
    pub(crate) fn new(shared: Arc<Shared>, placement: Rc<dyn Placement>) -> Self {
        Self {
            shared,
            placement,
            slot: ProcessSlot::default(),
            copy: false,
        }
    }

    /// A new process for `request`, given its input; `use_recorded` as
    /// [`Live::start`] takes it.
    async fn start(&self, request: &InferenceRequest, use_recorded: bool) -> Result<Live, ProviderFailure> {
        match self.shared.sessions {
            Sessions::Written => Live::start(&self.shared, &*self.placement, request, use_recorded).await,
            Sessions::Kept => Live::start_kept(&self.shared, &*self.placement, request, self.copy).await,
        }
    }
}

impl ProviderRuntime for AgyRuntime {
    fn run(&mut self, request: InferenceRequest) -> ProviderRun<'_> {
        let shared = self.shared.clone();
        shared.quota.follow(run(self, request))
    }

    fn fresh(&self) -> Box<dyn ProviderRuntime> {
        Box::new(Self::new(self.shared.clone(), self.placement.clone()))
    }

    fn for_compaction(&self) -> Box<dyn ProviderRuntime> {
        Box::new(Self {
            copy: true,
            ..Self::new(self.shared.clone(), self.placement.clone())
        })
    }

    fn close(&mut self) -> LocalBoxFuture<'_, ()> {
        Box::pin(self.slot.close())
    }

    /// The action ended: the machine is no longer held for it, and the
    /// process kept from its last run is idle.
    fn idle(&mut self) {
        self.slot
            .idle(&*self.placement, &self.shared.entry, self.shared.auth.account().ok());
    }

    /// `agy` documents no limit of a request's size. It takes images and no
    /// other medium in a prompt, which also carries a tool result's images
    /// (`live.rs`). It gives the model the text of an MCP result over 10,240
    /// bytes as its start and end only, around a line that names a file of
    /// the whole, which the model has no tool to read (measured).
    fn request_limits(&self, _model: &Model) -> RequestLimits {
        RequestLimits {
            messages: MediaKinds::IMAGES,
            tool_results: MediaKinds::IMAGES,
            webp: true,
            tool_result_bytes: Some(10_240),
            ..RequestLimits::default()
        }
    }

    fn context_keeper(&self) -> ContextKeeper {
        match self.shared.sessions {
            Sessions::Written => ContextKeeper::Jush,
            Sessions::Kept => ContextKeeper::Vendor,
        }
    }

    fn reasoning_replay(&self) -> jush_provider_common::ReasoningReplay {
        jush_provider_common::ReasoningReplay::None
    }

    fn effective_searches(&self, request: &InferenceRequest) -> Searches {
        self.shared.searches.with_web(request.web_search)
    }
}

/// One run: the process kept for the session when it serves the request,
/// else a new one, read until a call of a tool or the turn's end.
fn run(runtime: &mut AgyRuntime, request: InferenceRequest) -> impl Stream<Item = ProviderEvent> + '_ {
    stream! {
        let cancel = request.cancel.clone();
        // The machine stays awake from the action's first request to its
        // end, however long its process waits on a tool's result.
        runtime.slot.act(&*runtime.placement);
        let kept = runtime.slot.take();
        let web_search = runtime.shared.searches.with_web(request.web_search).web;
        let declined = kept
            .as_ref()
            .and_then(|live| live.serves(&request, web_search).err());
        let mut live = match kept {
            Some(mut live) if declined.is_none() => {
                match cancel.run_until_cancelled(live.give(&runtime.shared, &request)).await {
                    None => {
                        live.close().await;
                        return;
                    }
                    Some(Err(failure)) => {
                        yield ProviderEvent::Error(failure);
                        live.close().await;
                        return;
                    }
                    Some(Ok(())) => live,
                }
            }
            previous => {
                if let Some(previous) = previous {
                    tracing::info!(
                        event = "antigravity.process_replaced",
                        node = %request.session_id,
                        reason = declined,
                        "a kept process could not go on with the request; a new one opens the session's history"
                    );
                    previous.close().await;
                }
                let started = runtime.start(&request, true);
                match cancel.run_until_cancelled(started).await {
                    // Giving the start up drops what it started, which
                    // closes it.
                    None => return,
                    Some(Err(failure)) => {
                        yield ProviderEvent::Error(failure);
                        return;
                    }
                    Some(Ok(live)) => live,
                }
            }
        };
        for entry in live.given(&request) {
            yield entry;
        }
        // The tokens of the request before the run's, for a compaction `agy`
        // makes before the run's first request.
        let mut before = live.context();
        let mut emitted_output = false;
        loop {
            match live.next(&runtime.shared, &cancel).await {
                Next::Text(text) => {
                    live.confirm_recorded();
                    emitted_output = true;
                    let event = ProviderEvent::TextDelta(text);
                    live.observe(&event);
                    yield event;
                }
                Next::Reasoning { opens, text } => {
                    live.confirm_recorded();
                    emitted_output = true;
                    if opens {
                        let start = ProviderEvent::ThinkingStart;
                        live.observe(&start);
                        yield start;
                    }
                    let delta = ProviderEvent::ThinkingDelta(text);
                    live.observe(&delta);
                    yield delta;
                }
                Next::Step(step) => {
                    live.confirm_recorded();
                    emitted_output = true;
                    let event = ProviderEvent::Opaque(step);
                    live.observe(&event);
                    yield event;
                }
                Next::Called(call) => {
                    live.confirm_recorded();
                    let usage = match live.transcript().await {
                        Some(lines) => read_usage(&lines, &request, before),
                        None => usage(live.context(), None),
                    };
                    let call_id = call.tool_use_id.clone();
                    let event = ProviderEvent::ToolCall(call);
                    live.observe(&event);
                    yield event;
                    let entries = live.record_run(&request, Some(&call_id)).await;
                    runtime.slot.keep(live);
                    for entry in entries {
                        yield entry;
                    }
                    yield ProviderEvent::response(usage, CLI.name, &request.model_id);
                    return;
                }
                Next::Answered => {
                    live.confirm_recorded();
                    let usage = match live.transcript().await {
                        Some(lines) => read_usage(&lines, &request, before),
                        None => usage(live.context(), live.turn()),
                    };
                    let entries = live.record_run(&request, None).await;
                    runtime.slot.keep(live);
                    for entry in entries {
                        yield entry;
                    }
                    yield ProviderEvent::response(usage, CLI.name, &request.model_id);
                    return;
                }
                Next::Failed(failure) => {
                    if !emitted_output && live.unproven_recorded() && failure.code.is_none() {
                        tracing::warn!(
                            event = "antigravity.recorded_history_refused",
                            node = %request.session_id,
                            error = %failure.message,
                            "first model request on recorded steps failed; retrying once with synthesized steps"
                        );
                        live.close().await;
                        let started = runtime.start(&request, false);
                        match cancel.run_until_cancelled(started).await {
                            None => return,
                            Some(Err(fallback_failure)) => {
                                yield ProviderEvent::Error(fallback_failure);
                                return;
                            }
                            Some(Ok(fallback_live)) => {
                                live = fallback_live;
                                before = live.context();
                                continue;
                            }
                        }
                    }
                    yield ProviderEvent::Error(failure);
                    live.close().await;
                    return;
                }
                Next::Cancelled => {
                    live.close().await;
                    return;
                }
            }
        }
    }
}

/// The tokens of the last model request among `lines`, the run's lines of the
/// session's transcript; none when they hold no request. A compaction `agy`
/// made by itself among them is logged, with the tokens it compacted: its
/// own, else those of the request before it, the run's previous one or
/// `before`.
fn read_usage(lines: &[StepLine], request: &InferenceRequest, before: Option<u64>) -> Option<TokenUsage> {
    let mut last: Option<TokenUsage> = None;
    for line in lines {
        if line.is_compaction() {
            let context = |usage: &TokenUsage| usage.input_tokens + usage.cache_read_tokens + usage.output_tokens;
            let tokens = line
                .usage()
                .map(|usage| context(&usage))
                .filter(|tokens| *tokens > 0)
                .or(last.as_ref().map(context))
                .or(before);
            tracing::warn!(
                event = "antigravity.agy_compacted",
                node = %request.session_id,
                model = %request.model_id,
                tokens,
                "agy compacted the conversation by itself"
            );
        } else if line.is_response() {
            last = line.usage().or(last);
        }
    }
    last
}

/// The usage a run reports, whose tokens add up to `held`, the tokens of its
/// last request, which the agent takes for the context: `held` as its input;
/// for the turn's last run, which has `turn`, the turn's output, and the rest
/// of `held` as input, split as the turn's input is.
fn usage(held: Option<u64>, turn: Option<TurnUsage>) -> Option<TokenUsage> {
    let held = held?;
    let Some(turn) = turn else {
        return Some(TokenUsage {
            input_tokens: held,
            ..TokenUsage::default()
        });
    };
    let input = held - turn.output.min(held);
    let total = turn.input + turn.cache_read + turn.cache_write;
    let share = |part: u64| {
        if total == 0 {
            0
        } else {
            u64::try_from(u128::from(input) * u128::from(part) / u128::from(total)).unwrap_or(input)
        }
    };
    let cache_read_tokens = share(turn.cache_read);
    let cache_write_tokens = share(turn.cache_write);
    Some(TokenUsage {
        input_tokens: input - cache_read_tokens - cache_write_tokens,
        output_tokens: turn.output,
        cache_read_tokens,
        cache_write_tokens,
    })
}
