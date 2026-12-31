//! Fitting a switch has two paths. The outgoing model can reuse its cache
//! and summarize the full prefix. If it can't, the selected model sees a
//! recent slice and writes a summary for a different, separately sized
//! request. Neither the slice nor a tentative boundary enters the session.

use std::{rc::Rc, sync::Arc};

use jush_agent_store::{Kind, media::ModelView};
use jush_agent_transcript::{
    Compaction, RequestView, SwitchHistory, SwitchSummary, TranscriptLog,
    estimate::{blocks_tokens, context_tokens, prompt_tokens, text_tokens}, kept_messages,
};
use jush_conversation_lane_protocol::AgentCode;
use jush_provider_common::{ContextKeeper, ErrorCode, ReasoningReplay, RequestLimits, ToolDefinition};
use jush_shared_types::{Block, CompactionMethod, ModelSelection, Timestamp, kept_words_budget};
use tokio_util::sync::CancellationToken;

use super::{
    Boundary, COMPACTION_SUMMARY_INSTRUCTION, MAX_FIT_PASSES, Pass, PassFacts, Summary,
    SummarySource, Trigger, compacting, held, kept_work, logged_pass, model_view,
    report_context_usage, running_context, summarize, window_in_use,
};
use crate::{
    ErrorReport, SessionShared, TurnError, cancel::TurnCancel, persist,
    runtime::NewContext, turn::{self, AfterSwitch},
};

pub(super) struct Target {
    pub(super) model: ModelSelection,
    pub(super) changed: CancellationToken,
    limits: RequestLimits,
    reasoning: ReasoningReplay,
    tools: Arc<[ToolDefinition]>,
    prompt: String,
    window: u64,
    threshold: u64,
    after: AfterSwitch,
}

/// Only a switch between models can hand a failed summary to a different
/// model. An effort change has the ordinary pass and failure behavior.
pub(crate) async fn compact_to_fit(
    s: &Rc<SessionShared>,
    after: &AfterSwitch,
    changed: &CancellationToken,
    cancel: &TurnCancel,
) -> Result<bool, TurnError> {
    let Some((mut target, mut trigger)) = Target::needed(s, after, changed, cancel).await? else {
        return Ok(false);
    };
    let switching = s.read(crate::core::SessionCore::changing_model);
    compacting(s, async {
        let mut compacted = false;
        for _ in 0..MAX_FIT_PASSES {
            if changed.is_cancelled() { return Ok(compacted) }
            let (progress, method) = logged_pass(s, cancel, &trigger, Pass::Outgoing(&target)).await?;
            compacted |= progress;
            if changed.is_cancelled() || !progress && (!switching || method == CompactionMethod::History) {
                return Ok(compacted);
            }
            // A slow request can outlive a catalog or context limit change.
            // Even a failed one can leave a history the new limit admits.
            turn::refresh_facts(s, cancel).await?;
            if changed.is_cancelled() { return Ok(compacted) }
            let Some(next) = Target::needed(s, after, changed, cancel).await? else {
                return Ok(compacted);
            };
            (target, trigger) = next;
            if !progress { break }
        }
        cancel.check()?;
        if !switching || changed.is_cancelled() { return Ok(compacted) }
        let (installed, _) = logged_pass(s, cancel, &trigger, Pass::Selected(&target)).await?;
        Ok(compacted || installed)
    }).await
}

impl Target {
    fn request<'a>(&'a self, view: &'a ModelView) -> RequestView<'a> {
        RequestView::new(view, &self.model.model, self.limits, &self.tools)
            .with_provider(&self.model.provider_id)
            .with_reasoning_replay(self.reasoning.clone())
    }

    /// Re-read the target's request settings after a pass, even when
    /// it is still the same selection.
    async fn needed(
        s: &SessionShared, after: &AfterSwitch, changed: &CancellationToken, cancel: &TurnCancel,
    ) -> Result<Option<(Self, Trigger)>, TurnError> {
        if s.read(|core| core.landing_context_keeper()) == ContextKeeper::Vendor {
            return Ok(None);
        }
        let Some((model, limits, reasoning)) = s.read(|core| core.switch_target()) else {
            return Ok(None);
        };
        let Some(window) = cancel.guard(window_in_use(s, &model)).await? else { return Ok(None) };
        let Some(threshold) = s.config.compaction.threshold(Some(window), &model.model) else {
            return Ok(None);
        };
        let prompt = turn::system_prompt(s, &model, cancel).await;
        cancel.check()?;
        if changed.is_cancelled() { return Ok(None) }
        let target = Self {
            prompt: prompt.map_err(|error| error.on(&model))?.text(),
            model, limits, reasoning, threshold, window,
            tools: s.read(|core| core.tools.clone()),
            changed: changed.clone(), after: after.clone(),
        };
        let view = model_view(s, cancel).await?;
        let estimate = context_tokens(&target.request(&view), &target.prompt);
        if estimate < threshold || changed.is_cancelled() { return Ok(None) }
        // The compaction threshold reserves room for a summary. The first
        // request, including the first after Clear, has nothing to summarize.
        if estimate < window && view.blocks.iter().all(|block| {
            Kind::Input.holds(block) || matches!(block, Block::Clear(_))
        }) {
            return Ok(None);
        }
        let trigger = Trigger::ModelSwitch { model: target.model.model.id.clone(), estimate, threshold };
        Ok(Some((target, trigger)))
    }

    /// A completed summary that only makes the request larger shouldn't
    /// replace the steps the selected model could still read directly.
    pub(super) fn progress(
        &self, s: &SessionShared, view: &ModelView, cut: usize, boundary: &Boundary,
    ) -> bool {
        let before = blocks_tokens(&view.blocks, &self.request(view));
        let log = self.project(s, view, cut, boundary);
        let after = s.read(|core| ModelView::of(0, log.blocks(), &core.media))
            .expect("the projection uses only media held by the original view");
        let request = self.request(&after);
        blocks_tokens(&after.blocks, &request) < before
            || context_tokens(&request, &self.prompt) < self.threshold
    }

    fn project(
        &self, s: &SessionShared, view: &ModelView, cut: usize, boundary: &Boundary,
    ) -> TranscriptLog {
        let (turn, clock) = s.read(|core| (core.turn(), core.clock()));
        let mut log = TranscriptLog::new(view.blocks[cut..].to_vec(), s.ids.clone(), clock);
        let running = boundary.clone().write(&mut log, 0, &self.model, Some(&turn));
        if let Some(work) = running {
            log.push_context(turn, &self.model, work.source, work.text, work.instructions,
                work.cwd, false, work.capabilities);
        }
        log
    }

    /// Size the answer with its real boundary and returning context. The
    /// queue stays recallable until the usual before-request boundary.
    async fn answer_tokens(
        &self, s: &SessionShared, cancel: &TurnCancel, mut log: TranscriptLog,
        news: &[NewContext], threshold: u64,
    ) -> Result<u64, TurnError> {
        let turn = s.read(|core| core.turn());
        if let AfterSwitch::Resume(reason) = &self.after {
            log.push_resume(turn.clone(), &self.model, reason.clone());
        }
        for context in news {
            log.push_context(turn.clone(), &self.model, context.source.clone(), context.text.clone(),
                context.instructions.clone(), context.cwd.clone(), false, context.capabilities.clone());
        }
        let answer = held(s, cancel, |core| core.with_waiting_input(&log, &self.model)).await?;
        let request = self.request(&answer);
        let tokens = context_tokens(&request, &self.prompt);
        if tokens >= threshold && !self.changed.is_cancelled() {
            // A report can arrive while the summary streams. If the new
            // input alone fills the request, no shorter history can help.
            let waiting = &answer.blocks[log.blocks().len()..];
            if prompt_tokens(&self.prompt, &self.tools) + blocks_tokens(waiting, &request) >= threshold {
                return Err(self.too_large());
            }
        }
        Ok(tokens)
    }

    fn too_large(&self) -> TurnError {
        TurnError::failed(Box::new(ErrorReport {
            message: "The selected model can't fit a summary and the pending input in its context window.".into(),
            code: Some(ErrorCode::ContextLengthExceeded.as_str().into()),
            diagnostics: None,
        })).on(&self.model)
    }

    pub(super) async fn summarize(
        &self, s: &Rc<SessionShared>, cancel: &TurnCancel, view: &ModelView,
        facts: &mut PassFacts, began: Timestamp,
    ) -> Result<bool, TurnError> {
        if self.changed.is_cancelled() { return Ok(false) }
        let request = self.request(view);
        let history = SwitchHistory::new(&request);
        let fixed = prompt_tokens(&self.prompt, &self.tools) + text_tokens(COMPACTION_SUMMARY_INSTRUCTION);
        let room = self.threshold.checked_sub(fixed + 1).ok_or_else(|| self.too_large())?;
        let required = &view.blocks[history.required_from()..];
        let required_tokens = prompt_tokens(&self.prompt, &self.tools) + blocks_tokens(required, &request);
        let spare = self.threshold.checked_sub(required_tokens + 1).ok_or_else(|| self.too_large())?;
        let mut plan = history.first(kept_work(Some(self.window)), spare, room)
            .ok_or_else(|| self.too_large())?;
        let source = SummarySource::Selected(self);
        let mut overflow = None;
        for _ in 0..MAX_FIT_PASSES {
            cancel.check()?;
            if source.obsolete() { return Ok(false) }
            let cut = plan.keep_from;
            let blocks: Vec<_> = plan.introduction.into_iter().map(|i| &view.blocks[i])
                .chain(&view.blocks[plan.summarize_from..cut]).cloned().collect();
            let (slice, media) = s.read(|core| {
                let held = core.media.select(&blocks);
                let slice = ModelView::of(0, &blocks, &held).expect("a subset of a held view is held");
                (slice, held)
            });
            // The slice can have a different audio eviction plan. Never
            // apply a reported usage from the full conversation to it.
            let cost = blocks_tokens(&blocks, &self.request(&slice));
            if cost > room {
                plan = history.shorter(plan).ok_or_else(|| self.too_large())?;
                continue;
            }
            facts.attempts += 1;
            let result = summarize(s, blocks, media, source, cancel).await;
            cancel.check()?;
            if source.obsolete() { return Ok(false) }
            let written = match result.map_err(|error| error.on(&self.model))? {
                Summary::Written(text) if !text.is_empty() => text,
                Summary::Written(_) => return Err(TurnError::refused(AgentCode::SummaryMissing,
                    "The selected model didn't return a complete summary.").on(&self.model)),
                Summary::Refused(failure) => {
                    if !failure.over_window() && !failure.is(ErrorCode::RequestTooLarge) {
                        return Err(failure.on(&self.model));
                    }
                    let Some(shorter) = history.shorter(plan) else {
                        return Err(failure.on(&self.model));
                    };
                    if let Some(delay) = failure.retry_after {
                        if delay > s.config.retry.max_delay {
                            return Err(failure.on(&self.model));
                        }
                        cancel.guard(source.wait(tokio::time::sleep(delay))).await?;
                    }
                    overflow = Some(failure.on(&self.model));
                    plan = shorter;
                    continue;
                }
            };
            overflow = None;
            let running = running_context(&cancel.guard(s.runtime.running_work()).await?);
            if source.obsolete() { return Ok(false) }
            let persistent = s.read(|core| core.landing_runtime().model_wire(&self.model.model.id))
                .and_then(|wire| wire.persistent_budget_seconds);
            let news = turn::context(s, cancel, view.start + cut, running.as_ref(), &self.model, persistent).await?;
            if source.obsolete() { return Ok(false) }
            let window = cancel.guard(window_in_use(s, &self.model)).await?;
            if source.obsolete() { return Ok(false) }
            let threshold = s.config.compaction.threshold(window, &self.model.model).unwrap_or(u64::MAX);
            let prefix = &view.blocks[..cut];
            let kept = kept_messages(prefix, view.start, kept_words_budget(window));
            let summary = with_lookup(view, plan, &written);
            let compacted_tokens = blocks_tokens(prefix, &request);
            facts.window_tokens = Some(compacted_tokens);
            facts.kept_tokens = Some(kept.iter().map(|message| text_tokens(&message.text)).sum());
            facts.summary_tokens = Some(text_tokens(&summary));
            let boundary = Boundary {
                content: Compaction::Summary { text: summary, kept },
                compacted_tokens, idle: false, began, running,
            };
            let projected = self.project(s, view, cut, &boundary);
            let answer = self.answer_tokens(s, cancel, projected, &news, threshold).await?;
            cancel.check()?;
            if source.obsolete() { return Ok(false) }
            if answer >= threshold {
                let next = history.keep_less(cut, answer - threshold + 1).ok_or_else(|| self.too_large())?;
                let available = threshold.saturating_sub(fixed + 1);
                plan = history.plan(next, available.min(room)).ok_or_else(|| self.too_large())?;
                continue;
            }
            // No await between the last selection check and publication.
            let replaced = s.update(|core| {
                let replaced = core.install_switch();
                boundary.install(core, view.start + cut);
                core.prepare_context(news);
                replaced
            });
            let saved = persist::flush(s).await;
            for mut runtime in replaced { runtime.close().await; }
            saved?;
            facts.tokens_after = report_context_usage(s, cancel).await;
            return Ok(true);
        }
        Err(overflow.unwrap_or_else(|| self.too_large()))
    }
}

fn with_lookup(view: &ModelView, plan: SwitchSummary, written: &str) -> String {
    let mut first = view.start + usize::from(plan.introduction.is_some());
    if matches!(view.blocks.first(), Some(Block::Clear(_))) { first += 1; }
    let end = view.start + plan.summarize_from;
    let gap = if first < end {
        format!("Blocks #{first} through #{} were left out of the summary request. ", end - 1)
    } else {
        String::new()
    };
    format!("{gap}If you need earlier details, look them up with `jush conversation history`.\n\n{written}")
}
