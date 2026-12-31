//! What the model receives of a transcript.
//!
//! It is the blocks from the last compaction boundary or clear on, each as its inference
//! item, with long texts cut in the middle, each medium with the bytes the
//! session holds for it, and each medium the request's model cannot take as a
//! text that says why.
//!
//! Replay reads only what the blocks hold for the model and which media the
//! request's model accepts, never an ID or a time, and once the first answer
//! begins every block keeps its place, so the same history gives the same
//! items for the same model in any session.
//!
//! Each request's items therefore begin with the previous request's. This is
//! how a session keeps its vendor's prompt cache:
//!
//! - New blocks are appended.
//! - A tool call's result completes a call no request carried yet.
//! - A view is never replayed.
//! - Only compaction, a clear, a model switch, an edit, and an audio-budget
//!   epoch eviction change what an earlier request carried, and a retry or a
//!   resume cuts back to an earlier request.

use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

use jush_agent_store::media::{Held, ModelView, missing_text};
use jush_provider_common::{
    AudioLimits, ContextAuthor, InferenceItem, MediaBytes, Medium, ReasoningReplay, RequestLimits, ResultPart,
    ToolDefinition, MediaKinds, UserPart,
};
use jush_shared_types::{
    comments_content, is_developer_context, is_shared_prefix_source, is_user_context, sent_whole,
    AgentMessage, AgentMessageEvent, B64Bytes, BlobRef, Block, BlockId, CommandReport, CompletionOutcome, Entry,
    DocumentSource, OpaqueView, PermissionOutcome, Sender, SenderConversation,
    FileExtension, MediaSource, Model, ModelMediaKind, ThinkingConfig, Timestamp, model_accepts_images, model_accepts_video, ToolCallStatus, ToolMediaSource,
    ToolCallBlock, ToolResultContentBlock, UserContentBlock, WakeupPlacement,
    attachment_tag, char_offset,
    file_extension_support, model_accepts_media_type,
};
use serde::Serialize;
use serde_json::Value;

use super::{CLEAR_NOTE, COMPACTION_NOTE, cut::ends_turn, gone_text, latest_answer, replay_start, summary_text, turn_of};

/// What the model receives for a `resume` block.
pub const RESUME_TEXT: &str = "Continue from where you left off.";

/// What the model reads of `resume`: [`RESUME_TEXT`], after why the turn
/// is resumed when its block says.
pub fn resume_text(resume: &jush_shared_types::ResumeBlock) -> String {
    match &resume.reason {
        Some(reason) => format!("{reason} {RESUME_TEXT}"),
        None => RESUME_TEXT.to_owned(),
    }
}

/// The scalar values a replayed text other than the user's own keeps from its
/// start, and from its end, when it is longer than both together: every request
/// replays the whole
/// history, so a long text would take the model's finite window and the
/// vendor's body limit again each time.
const HEAD_CHARS: usize = 8_000;
const TAIL_CHARS: usize = 8_000;

/// The longest text replay sends unchanged.
pub const REPLAY_CHARS: usize = HEAD_CHARS + TAIL_CHARS;

/// How much text a tool result shows the model whole, counted as the
/// model's vendor counts it.
///
/// [`REPLAY_CHARS`] characters, or UTF-8 bytes where the vendor shows only
/// the start and the end of a longer result, at most as many: a text within
/// the bytes is within as many characters, so a result made for such a
/// vendor stays whole when replay sends it to another.
///
/// A part of the result, such as its output beside its other lines, has a
/// budget of its own and keeps the whole result's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextBudget {
    size: usize,
    bytes: bool,
    whole: usize,
}

impl TextBudget {
    /// [`REPLAY_CHARS`] characters.
    pub const REPLAY: Self = Self { size: REPLAY_CHARS, bytes: false, whole: REPLAY_CHARS };

    /// The budget of a tool result for a model whose vendor takes requests
    /// within `limits`.
    pub fn of(limits: &RequestLimits) -> Self {
        match limits.tool_result_bytes {
            Some(bytes) => {
                let size = bytes.min(REPLAY_CHARS);
                Self { size, bytes: true, whole: size }
            }
            None => Self::REPLAY,
        }
    }

    /// The size the budget allows.
    pub fn size(self) -> usize {
        self.size
    }

    /// The budget of the whole result this one is a part of.
    #[must_use]
    pub fn whole(self) -> Self {
        Self { size: self.whole, ..self }
    }

    /// The most characters a text within the budget may hold: its size, or a
    /// quarter of its bytes, since a character takes at most four.
    pub fn chars(self) -> usize {
        if self.bytes { self.size / 4 } else { self.size }
    }

    /// The size of `text` in the budget's measure.
    pub fn measure(self, text: &str) -> usize {
        if self.bytes { text.len() } else { text.chars().count() }
    }

    /// What is left of the budget once `used` of it is taken.
    #[must_use]
    pub fn less(self, used: usize) -> Self {
        Self { size: self.size.saturating_sub(used), ..self }
    }

    /// The same measure with a size of `size`.
    #[must_use]
    pub fn sized(self, size: usize) -> Self {
        Self { size, ..self }
    }

    /// The start of `text` that measures at most `size`.
    pub fn head(self, text: &str, size: usize) -> &str {
        let end = if self.bytes {
            let mut end = size.min(text.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            end
        } else {
            char_offset(text, size)
        };
        &text[..end]
    }

    /// The end of `text` that measures at most `size`.
    pub fn tail(self, text: &str, size: usize) -> &str {
        let start = if self.bytes {
            let mut start = text.len().saturating_sub(size);
            while !text.is_char_boundary(start) {
                start += 1;
            }
            start
        } else {
            char_offset(text, text.chars().count().saturating_sub(size))
        };
        &text[start..]
    }
}

/// What a request carries of a transcript.
pub struct Replay {
    /// The inference items of the blocks, in order.
    pub items: Vec<InferenceItem>,
    /// The blocks that give items, in order: each one's id, the items it
    /// gives and the entries kept on it.
    pub blocks: Vec<ReplayedBlock>,
    /// How many leading items the latest answered request carried: those of
    /// the blocks before its answer.
    pub answered: usize,
    /// How many leading items belong to workspace-shared static context
    /// emitted ahead of the opening user message; `0` when none.
    pub shared_context: usize,
}

/// A block a request carries.
pub struct ReplayedBlock {
    pub id: BlockId,
    pub items: Range<usize>,
    pub entries: Vec<jush_shared_types::Entry>,
    /// As for [`jush_provider_common::RequestBlock::kept_past_summary`].
    pub kept_past_summary: bool,
    /// As for [`jush_provider_common::RequestBlock::context`].
    pub context: Option<ContextAuthor>,
}

/// The block indices in `start..blocks.len()` in wire replay order, together
/// with the last leading node-independent context block (`instructions`,
/// `execution`) placed before the opening user message (if any).
///
/// Only context blocks marked `before_opening` when the opening turn first
/// collected context move ahead of the opening `Block::User`, preserving their
/// relative order. Existing transcripts without `before_opening`, and context
/// blocks added on retries or later turns, remain in storage order so signed
/// reasoning, recorded provider entries, and first-request prefixes are never
/// invalidated.
fn replay_order(blocks: &[Block], start: usize) -> (Vec<usize>, Option<usize>) {
    let mut order: Vec<usize> = Vec::with_capacity(blocks.len().saturating_sub(start));
    let mut cursor = start;
    let window_prefix_shared = match blocks.get(start) {
        Some(Block::CompactionBoundary(_)) => {
            order.push(start);
            cursor = start + 1;
            false
        }
        Some(Block::Clear(_)) => {
            order.push(start);
            cursor = start + 1;
            true
        }
        _ => true,
    };
    let mut shared_marker_block = None;
    if matches!(blocks.get(cursor), Some(Block::User(_))) {
        let run_start = cursor + 1;
        let mut run_end = run_start;
        while matches!(blocks.get(run_end), Some(Block::Context(_))) {
            run_end += 1;
        }
        if run_end > run_start {
            let mut leading = Vec::new();
            let mut trailing = Vec::new();
            for index in run_start..run_end {
                let Block::Context(context) = &blocks[index] else {
                    unreachable!("loop bounds check Block::Context");
                };
                if context.before_opening {
                    leading.push(index);
                } else {
                    trailing.push(index);
                }
            }
            if !leading.is_empty() {
                if window_prefix_shared {
                    shared_marker_block = leading_shared_breakpoint(blocks, &leading);
                }
                order.extend(leading);
                order.push(cursor);
                order.extend(trailing);
                cursor = run_end;
            }
        }
    }
    order.extend(cursor..blocks.len());
    (order, shared_marker_block)
}

/// The last block of the leading contiguous prefix whose sources are shared
/// across nodes (`capabilities`, `instructions`, `execution`). Node-scoped
/// capabilities (`node_capabilities`), root-only sources (`pinned_documents`),
/// `side_questions`, plugins, and per-directory `working_directory` follow it
/// so explicit cache breakpoints align between root, subagents, and worktrees.
fn leading_shared_breakpoint(blocks: &[Block], leading: &[usize]) -> Option<usize> {
    let mut last = None;
    for &index in leading {
        let Block::Context(context) = &blocks[index] else {
            break;
        };
        if is_shared_prefix_source(&context.source) {
            last = Some(index);
        } else {
            break;
        }
    }
    last
}

/// The pinned reasoning-effort baseline and latest effective effort for one
/// `(provider_id, model_id)` in the current compaction window (after any model
/// switch).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReasoningWindow {
    /// Index in `blocks` of the first answered `Block::Response` for this
    /// `(provider_id, model_id)` after the latest model switch in the window.
    pub baseline_index: Option<usize>,
    /// The pinned `ThinkingConfig` of that baseline response.
    pub baseline_thinking: Option<ThinkingConfig>,
    /// Effective catalog effort at the tail of `blocks`: the latest
    /// `Block::ReasoningUpdate` after `baseline_index` for this model, or the
    /// baseline response's effort.
    pub tail_effort: Option<String>,
}

/// Computes the reasoning-effort window for `(provider_id, model_id)` from the
/// last compaction boundary or clear on, resetting whenever another model
/// answered more recently.
pub fn reasoning_window(blocks: &[Block], provider_id: &str, model_id: &str) -> ReasoningWindow {
    let start = replay_start(blocks);
    let matches_model = |model: &jush_shared_types::ModelSelection| {
        model.provider_id == provider_id && model.model.id == model_id
    };
    let span_start = blocks[start..]
        .iter()
        .enumerate()
        .rev()
        .find_map(|(offset, block)| match block {
            Block::Response(response) if !matches_model(&response.model) => {
                Some(start + offset + 1)
            }
            _ => None,
        })
        .unwrap_or(start);
    let Some((baseline_index, baseline_response)) = blocks[span_start..]
        .iter()
        .enumerate()
        .find_map(|(offset, block)| match block {
            Block::Response(response) if matches_model(&response.model) => {
                Some((span_start + offset, response))
            }
            _ => None,
        })
    else {
        return ReasoningWindow {
            baseline_index: None,
            baseline_thinking: None,
            tail_effort: None,
        };
    };
    let tail_effort = blocks[baseline_index + 1..]
        .iter()
        .rev()
        .find_map(|block| match block {
            Block::ReasoningUpdate(update) if matches_model(&update.model) => {
                update.model.thinking_effort().map(str::to_owned)
            }
            _ => None,
        })
        .or_else(|| {
            baseline_response
                .model
                .thinking_effort()
                .map(str::to_owned)
        });
    ReasoningWindow {
        baseline_index: Some(baseline_index),
        baseline_thinking: baseline_response.model.thinking.clone(),
        tail_effort,
    }
}

/// A resume after visible output has a new action ID but continues the
/// interrupted input. Keep the state with that action. A different input
/// leaves only the history of completed turns: neither an abandoned attempt
/// nor a summary's copy can establish state for the next task.
pub(super) fn replay_turn_entry(entry: &mut Entry, block: &Block, following: &[Block]) -> bool {
    let Some(state) = entry.turn() else { return true };
    let mut turn = state.turn.as_ref();
    let mut completed = false;
    let mut previous = block;
    for next in following {
        if let Some(input) = turn_of(next) && input.as_str() != turn {
            if !matches!(next, Block::Resume(_)) {
                return completed && !matches!(block, Block::CompactionBoundary(_));
            }
            turn = input.as_str();
        }
        if ends_turn(next) {
            // A tool round has a response too. It doesn't end the task
            // when the user sends the next queued message immediately.
            completed = matches!(next, Block::Response(_))
                && jush_agent_store::Kind::CompletedText.holds(previous);
        }
        previous = next;
    }
    if turn != state.turn {
        *entry = Entry::for_turn(&state.owner, turn, &state.value)
            .expect("a recorded turn entry serializes");
    }
    true
}

/// What `request` carries of its model's view.
pub fn replay(request: &RequestView) -> Replay {
    let blocks = request.blocks();
    let start = replay_start(blocks);
    let answer = latest_answer(blocks);
    let kept = kept_past_summary(blocks, start);
    let (order, shared_marker_block) = replay_order(blocks, start);
    let mut items = Vec::new();
    let mut replayed = Vec::new();
    let mut answered = 0;
    let mut shared_context = 0;
    for index in order {
        let block = &blocks[index];
        if Some(index) == answer {
            answered = items.len();
        }
        let first = items.len();
        let kept_past_summary = kept.contains(&index);
        match block {
            Block::User(user) => {
                let mut audio_slot = 0;
                let content = user
                    .lead_content()
                    .iter()
                    .chain(&user.content)
                    .map(|part| request.user_part(block.id(), &mut audio_slot, part))
                    .collect();
                items.push(InferenceItem::UserMessage { content });
            }
            Block::Context(context) if is_developer_context(&context.source) => {
                items.push(InferenceItem::DeveloperContext {
                    text: context.text.clone(),
                });
            }
            Block::Context(context) => items.push(InferenceItem::UserMessage {
                content: vec![if sent_whole(&context.source) {
                    UserPart::Text(context.text.clone())
                } else {
                    bounded(&context.text)
                }],
            }),
            Block::ReasoningUpdate(update) => {
                if let Some((baseline_index, provider_id)) = request.reasoning_updates_from
                    && index > baseline_index
                    && update.model.provider_id == provider_id
                    && update.model.model.id == request.model.id
                    && let Some(effort) = update.model.thinking_effort()
                {
                    items.push(InferenceItem::ReasoningUpdate {
                        effort: effort.to_owned(),
                    });
                }
            }
            Block::Wakeup(wakeup) => {
                let content = request.reports(block.id(), &wakeup.reports);
                items.push(match wakeup.placement {
                    WakeupPlacement::NewTurn => InferenceItem::UserMessage { content },
                    WakeupPlacement::Steer => InferenceItem::UserSteer { content },
                });
            }
            Block::Steer(steer) => {
                let mut audio_slot = 0;
                items.push(InferenceItem::UserSteer {
                    content: comments_content(&steer.comments)
                        .iter()
                        .chain(&steer.content)
                        .map(|part| request.user_part(block.id(), &mut audio_slot, part))
                        .collect(),
                });
            }
            Block::AgentMessage(receipt) => items.push(InferenceItem::UserSteer {
                content: vec![UserPart::Text(agent_message_envelope(&receipt.message))],
            }),
            Block::Resume(resume) => items.push(InferenceItem::UserMessage {
                content: vec![UserPart::Text(resume_text(resume))],
            }),
            Block::Thinking(thinking) => {
                if request.retires_reasoning(&thinking.id) {
                    continue;
                }
                // The vendor verifies signed reasoning as it was sent.
                let replayed = match &thinking.signature {
                    Some(_) => thinking.text.clone(),
                    None => bound_text(&thinking.text).into_owned(),
                };
                items.push(InferenceItem::AssistantThinking {
                    model_id: thinking.model.model.id.clone(),
                    text: replayed,
                    signature: thinking.signature.clone(),
                    kept_past_summary,
                });
            }
            Block::Opaque(step) => {
                let entries = if request.retires_reasoning(&step.id) {
                    if matches!(step.view, OpaqueView::Reasoning) {
                        continue;
                    }
                    let kept_entries: Vec<_> = step
                        .entries
                        .iter()
                        .filter(|entry| !is_reasoning_entry(entry))
                        .cloned()
                        .collect();
                    if kept_entries.is_empty() {
                        continue;
                    }
                    kept_entries
                } else {
                    step.entries.clone()
                };
                items.push(InferenceItem::Opaque {
                    model_id: step.model.model.id.clone(),
                    entries,
                    kept_past_summary,
                });
            }
            Block::Text(answer) => items.push(InferenceItem::AssistantText {
                model_id: answer.model.model.id.clone(),
                text: bound_text(&answer.text).into_owned(),
            }),
            // A vendor may refuse a call of a tool it was not given.
            Block::ToolCall(call) if !request.declares(&call.tool_name) => {
                items.push(InferenceItem::AssistantText {
                    model_id: call.model.model.id.clone(),
                    text: bound_text(&request.undeclared_call(call)).into_owned(),
                });
            }
            Block::ToolCall(call) => {
                items.push(InferenceItem::ToolUse {
                    model_id: call.model.model.id.clone(),
                    tool_use_id: call.tool_use_id.clone(),
                    tool_name: call.tool_name.clone(),
                    input: tool_input(&call.input),
                });
                if call.status != ToolCallStatus::Executing {
                    let mut audio_slot = 0;
                    items.push(InferenceItem::ToolResult {
                        tool_use_id: call.tool_use_id.clone(),
                        output: call
                            .output
                            .iter()
                            .map(|part| request.result(block.id(), &mut audio_slot, part))
                            .collect(),
                        is_error: call.status == ToolCallStatus::Error,
                    });
                }
            }
            Block::CompactionBoundary(boundary) if let Some(range) = boundary.history => {
                items.push(InferenceItem::UserMessage {
                    content: vec![UserPart::Text(super::compaction::history_note(range))],
                });
            }
            // The note, each message it kept as a user message of its own,
            // oldest first, then the summary.
            Block::CompactionBoundary(boundary) => {
                items.push(InferenceItem::UserMessage {
                    content: vec![UserPart::Text(COMPACTION_NOTE.to_owned())],
                });
                for kept in &boundary.kept {
                    items.push(InferenceItem::UserMessage {
                        content: vec![UserPart::Text(kept.model_text())],
                    });
                }
                items.push(InferenceItem::UserMessage {
                    content: vec![UserPart::Text(summary_text(&bound_text(&boundary.summary)))],
                });
            }
            Block::Clear(_) => items.push(InferenceItem::UserMessage {
                content: vec![UserPart::Text(CLEAR_NOTE.to_owned())],
            }),
            Block::Abort(_)
            | Block::Response(_)
            | Block::Error(_)
            | Block::AccountSwitch(_)
            | Block::CompactionMarker(_) => {
            }
        }
        if items.len() > first {
            let mut entries = if request.audio_altered_block(block.id()) {
                // The old bytes no longer match, but the turn is unchanged.
                block.entries().iter().filter(|entry| entry.turn().is_some()).cloned().collect()
            } else if request.retires_reasoning(block.id()) && matches!(block, Block::Opaque(_)) {
                block
                    .entries()
                    .iter()
                    .filter(|entry| !is_reasoning_entry(entry))
                    .cloned()
                    .collect()
            } else {
                block.entries().to_vec()
            };
            entries.retain_mut(|entry| replay_turn_entry(entry, block, &blocks[index + 1..]));
            replayed.push(ReplayedBlock {
                id: block.id().clone(),
                items: first..items.len(),
                entries,
                kept_past_summary,
                context: match block {
                    Block::Context(context) if is_user_context(&context.source) => {
                        Some(ContextAuthor::User)
                    }
                    Block::Context(_) => Some(ContextAuthor::Harness),
                    _ => None,
                },
            });
        }
        if Some(index) == shared_marker_block {
            shared_context = items.len();
        }
    }
    Replay {
        items,
        blocks: replayed,
        answered,
        shared_context,
    }
}

/// The blocks compaction kept after the summary replay starts at: those
/// between the last `compaction_boundary`, at `start`, and its own marker.
/// Their reasoning followed the history the summary replaced.
///
/// A boundary stands before the marker of an earlier pass when its pass cut
/// into what that pass kept, so the first marker after it can be another's.
fn kept_past_summary(blocks: &[Block], start: usize) -> std::ops::Range<usize> {
    let Some(Block::CompactionBoundary(boundary)) = blocks.get(start) else {
        return 0..0;
    };
    let marker = blocks[start..]
        .iter()
        .position(|block| {
            matches!(block, Block::CompactionMarker(marker) if marker.boundary_id == boundary.id)
        })
        .map_or(blocks.len(), |offset| start + offset);
    start + 1..marker
}

/// A request of one model over the model's view: the one owner of what each
/// medium becomes in that request.
///
/// Each medium goes with the bytes the session holds for it, within the types
/// the model reads natively, each within half of its vendor's request body
/// limit. A medium whose blob is missing, and any medium the model cannot take,
/// goes as a text that names it, the same text in every request to that model.
/// Replay puts that into the request's items, and the token estimates weigh it.
pub struct RequestView<'a> {
    view: &'a ModelView,
    model: &'a Model,
    /// The tools the request declares.
    tools: &'a [ToolDefinition],
    /// Half of the body limit, the most base64 one medium may take; none
    /// when the vendor documents no limit.
    half_body: Option<u64>,
    /// The kinds of media the vendor's wire carries in a message.
    messages: MediaKinds,
    /// The kinds of media the vendor's wire carries in a tool result.
    tool_results: MediaKinds,
    /// Per-recording and combined decoded audio limits declared by the vendor.
    audio: Option<AudioLimits>,
    /// Reactive audio eviction boundary set when a vendor still refuses
    /// combined audio despite local budgeting.
    audio_eviction: Option<AudioEviction>,
    /// Provider entry receiving this request, when known (used when
    /// `reasoning_replay` is [`ReasoningReplay::ProviderScoped`]).
    provider_id: Option<&'a str>,
    /// Which recorded reasoning signatures or entries the active runtime
    /// actually replays on its wire.
    reasoning_replay: ReasoningReplay,
    /// When set, omits all `Block::Thinking` and reasoning `Block::Opaque`
    /// entries from replay and estimation (used when a compaction summary retry
    /// drops signed reasoning after a cache-warm attempt fails).
    retire_all_reasoning: bool,
    /// When set, replays `Block::ReasoningUpdate` blocks after the given
    /// baseline index for the same `(provider_id, model.id)` as
    /// `InferenceItem::ReasoningUpdate`.
    reasoning_updates_from: Option<(usize, &'a str)>,
    /// Lazily computed audio omission and reasoning-retirement plan shared by
    /// `replay()` and `estimate`.
    audio_plan: OnceCell<AudioPlan>,
}

/// Reactive audio eviction boundary recorded after a vendor combined-audio
/// refusal (`audio_too_large`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioEviction {
    /// Absolute transcript index before which audio is omitted.
    pub omit_before: usize,
    /// Absolute transcript index before which signed/encrypted reasoning
    /// generated against the pre-eviction prefix is retired (the transcript
    /// length when the refusal triggered eviction).
    pub retire_reasoning_before: usize,
}

impl AudioEviction {
    /// Shifts both indices down by `base` when slicing a session copy's
    /// history starting at `base`; none if nothing before `base` remains
    /// omitted.
    pub fn shifted(self, base: usize) -> Option<Self> {
        let omit_before = self.omit_before.saturating_sub(base);
        (omit_before > 0).then(|| Self {
            omit_before,
            retire_reasoning_before: self.retire_reasoning_before.saturating_sub(base),
        })
    }
}

/// Whether a recorded vendor entry in an `OpaqueBlock` is an encrypted
/// reasoning item (`"type": "reasoning"`) that must be retired when earlier
/// audio in its prefix is evicted.
pub(crate) fn is_reasoning_entry(entry: &jush_shared_types::Entry) -> bool {
    #[derive(serde::Deserialize)]
    struct EntryKind<'a> {
        #[serde(rename = "type")]
        kind: Option<&'a str>,
    }
    serde_json::from_str::<EntryKind<'_>>(entry.json())
        .ok()
        .is_some_and(|parsed| parsed.kind == Some("reasoning"))
}

/// One audio occurrence in a block, preserving whether it came from a user
/// message (`MediaSource`) or a tool/wakeup result (`ToolMediaSource`).
enum AudioPart<'a> {
    User(&'a MediaSource),
    Tool(&'a ToolMediaSource),
}

impl<'a> AudioPart<'a> {
    fn blob_ref(&self) -> Option<(&'a BlobRef, &'a str)> {
        match self {
            Self::User(MediaSource::Ref {
                r#ref, media_type, ..
            }) => Some((r#ref, media_type)),
            Self::User(MediaSource::Url { .. }) => None,
            Self::Tool(ToolMediaSource::Ref {
                r#ref, media_type, ..
            }) => Some((r#ref, media_type)),
        }
    }
}

/// Visits every audio occurrence in `block` in exact replay slot order.
///
/// This is the single owner of audio slot numbering across `User`, `Steer`,
/// `Wakeup`, and `ToolCall` blocks.
fn for_each_audio_part(block: &Block, mut f: impl FnMut(usize, AudioPart<'_>)) {
    let mut slot = 0usize;
    match block {
        Block::User(user) => {
            let lead = user.lead_content();
            for part in lead.iter().chain(&user.content) {
                if let UserContentBlock::Audio { source } = part {
                    f(slot, AudioPart::User(source));
                    slot += 1;
                }
            }
        }
        Block::Steer(steer) => {
            let comments = comments_content(&steer.comments);
            for part in comments.iter().chain(&steer.content) {
                if let UserContentBlock::Audio { source } = part {
                    f(slot, AudioPart::User(source));
                    slot += 1;
                }
            }
        }
        Block::Wakeup(wakeup) => {
            for part in wakeup.reports.iter().flat_map(|report| &report.media) {
                if let ToolResultContentBlock::Audio { source } = part {
                    f(slot, AudioPart::Tool(source));
                    slot += 1;
                }
            }
        }
        Block::ToolCall(call) => {
            for part in &call.output {
                if let ToolResultContentBlock::Audio { source } = part {
                    f(slot, AudioPart::Tool(source));
                    slot += 1;
                }
            }
        }
        _ => {}
    }
}

/// Whether any block in `blocks` references a stored audio recording.
pub fn has_audio(blocks: &[Block]) -> bool {
    let mut found = false;
    for block in blocks {
        for_each_audio_part(block, |_, part| {
            if part.blob_ref().is_some() {
                found = true;
            }
        });
        if found {
            return true;
        }
    }
    false
}

/// Held audio blobs in `view` whose duration is not yet cached, so the session
/// can probe them off the shard thread before replay or estimation runs.
pub fn uncached_audio_blobs(view: &ModelView) -> Vec<(BlobRef, String, B64Bytes)> {
    let mut seen: HashSet<(BlobRef, String)> = HashSet::new();
    let mut uncached = Vec::new();
    for block in &view.blocks {
        for_each_audio_part(block, |_, part| {
            let Some((blob, media_type)) = part.blob_ref() else {
                return;
            };
            if jush_shared_types::audio::is_duration_cached(blob, media_type) {
                return;
            }
            if let Held::Bytes(data) = view.held(blob)
                && seen.insert((blob.clone(), media_type.to_owned()))
            {
                uncached.push((blob.clone(), media_type.to_owned(), data.clone()));
            }
        });
    }
    uncached
}

/// Why one natively-supported audio occurrence is omitted from the request.
#[derive(Debug, Clone, Copy, PartialEq)]
enum AudioOmission {
    /// Single recording exceeds `AudioLimits::max_clip_seconds`.
    ClipTooLong { seconds: f64, max_seconds: u64 },
    /// Earlier recording evicted in a batch to stay under `max_combined_bytes`
    /// or after a vendor combined-audio refusal.
    CombinedLimit,
    /// Overflow recording within a single message/step that alone exceeds
    /// `max_combined_bytes`.
    SingleStepOverflow,
}

impl AudioOmission {
    fn placeholder(self, media_type: &str) -> String {
        match self {
            Self::ClipTooLong {
                seconds,
                max_seconds,
            } => unsent(
                "audio",
                media_type,
                &format!(
                    "{} exceeds this model's {} audio limit",
                    jush_shared_types::audio::format_duration(seconds),
                    jush_shared_types::audio::format_limit(max_seconds),
                ),
            ),
            Self::CombinedLimit => unsent(
                "audio",
                media_type,
                "omitted to fit the provider's combined audio limit",
            ),
            Self::SingleStepOverflow => unsent(
                "audio",
                media_type,
                "exceeds this model's combined audio limit for one request",
            ),
        }
    }
}

/// Forward-epoch audio omission and reasoning-retirement plan for one request.
#[derive(Default)]
struct AudioPlan {
    omissions: HashMap<(BlockId, usize), AudioOmission>,
    altered_blocks: HashSet<BlockId>,
    retired_reasoning: HashSet<BlockId>,
    /// Block indices (`0..blocks.len()`) whose `Response` usage was measured
    /// before the latest combined-audio eviction (and therefore still includes
    /// evicted audio tokens).
    invalidated_anchors: HashSet<usize>,
    /// Absolute transcript indices of the first block of each audio-bearing
    /// request group that still carries kept audio, in replay order.
    kept_group_starts: Vec<usize>,
}

struct AudioClipRef {
    order_pos: usize,
    block_id: BlockId,
    slot: usize,
    hydrated: u64,
}

struct AudioGroup {
    first_transcript_index: usize,
    clips: Vec<AudioClipRef>,
}

impl<'a> RequestView<'a> {
    /// A request of `model`, whose vendor takes requests within `limits`,
    /// over `view`, declaring `tools`.
    pub fn new(
        view: &'a ModelView,
        model: &'a Model,
        limits: RequestLimits,
        tools: &'a [ToolDefinition],
    ) -> Self {
        Self {
            view,
            model,
            tools,
            half_body: limits.body_bytes.map(|bytes| bytes / 2),
            messages: limits.messages,
            tool_results: limits.tool_results,
            audio: limits.audio,
            audio_eviction: None,
            provider_id: None,
            reasoning_replay: ReasoningReplay::ProviderScoped,
            retire_all_reasoning: false,
            reasoning_updates_from: None,
            audio_plan: OnceCell::new(),
        }
    }

    /// Scopes provider-specific signature checks to `provider_id` when
    /// `reasoning_replay` is [`ReasoningReplay::ProviderScoped`].
    pub fn with_provider(mut self, provider_id: &'a str) -> Self {
        self.provider_id = Some(provider_id);
        self
    }

    /// Sets the runtime's reasoning replay rule so estimation and compaction
    /// recovery match the wire encoder's exact signature/entry eligibility.
    pub fn with_reasoning_replay(mut self, replay: ReasoningReplay) -> Self {
        self.reasoning_replay = replay;
        self
    }

    /// Omits all `Block::Thinking` and reasoning `Block::Opaque` entries from
    /// replay and estimation when `retire` is `true`.
    pub fn with_retire_all_reasoning(mut self, retire: bool) -> Self {
        self.retire_all_reasoning = retire;
        self
    }

    /// Replays in-band `Block::ReasoningUpdate` transitions recorded after
    /// `baseline_index` for `provider_id` and this request's model.
    pub fn with_reasoning_updates(mut self, baseline_index: usize, provider_id: &'a str) -> Self {
        self.reasoning_updates_from = Some((baseline_index, provider_id));
        self
    }

    /// Applies a reactive audio eviction boundary after a vendor combined-audio
    /// refusal.
    pub fn with_audio_eviction(mut self, eviction: Option<AudioEviction>) -> Self {
        self.audio_eviction = eviction;
        self.audio_plan = OnceCell::new();
        self
    }

    /// If this request carries kept audio in at least two distinct request
    /// groups, returns the absolute transcript index of the newest kept audio
    /// group so all earlier audio can be omitted on retry after a vendor
    /// `audio_too_large` refusal.
    pub fn next_audio_eviction_cut(&self) -> Option<usize> {
        let starts = &self.audio_plan().kept_group_starts;
        (starts.len() >= 2).then(|| *starts.last().expect("at least two kept audio groups"))
    }

    pub(crate) fn provider_id(&self) -> Option<&str> {
        self.provider_id
    }

    pub(crate) fn reasoning_replay(&self) -> &ReasoningReplay {
        &self.reasoning_replay
    }

    /// Whether `provider_id` matches this request's provider (or this request
    /// is not scoped to a specific provider).
    pub(crate) fn matches_provider(&self, provider_id: &str) -> bool {
        self.provider_id.is_none_or(|id| id == provider_id)
    }

    /// Whether signed `Thinking` and encrypted reasoning entries in `Opaque`
    /// blocks at `block_id` are retired from this request.
    pub(crate) fn retires_reasoning(&self, block_id: &BlockId) -> bool {
        self.retire_all_reasoning || self.audio_plan().retired_reasoning.contains(block_id)
    }

    /// Whether `blocks` contains any active (non-retired) signed reasoning or
    /// reasoning `Opaque` block that this request's runtime replays.
    pub fn has_active_signed_reasoning(&self, blocks: &[Block]) -> bool {
        blocks.iter().any(|block| {
            if self.retires_reasoning(block.id()) {
                return false;
            }
            match &self.reasoning_replay {
                ReasoningReplay::SignatureTag(tag) => match block {
                    Block::Thinking(thinking) => thinking
                        .signature
                        .as_deref()
                        .is_some_and(|sig| sig.starts_with(tag.as_str())),
                    Block::Opaque(step) => {
                        (matches!(step.view, OpaqueView::Reasoning)
                            || step.entries.iter().any(is_reasoning_entry))
                            && step
                                .entries
                                .iter()
                                .any(|entry| entry.owner() == tag.as_str())
                    }
                    _ => false,
                },
                ReasoningReplay::EntryOwner(owner) => match block {
                    Block::Thinking(thinking) => {
                        thinking.entries.iter().any(|entry| entry.owner() == *owner)
                    }
                    Block::Opaque(step) => {
                        (matches!(step.view, OpaqueView::Reasoning)
                            || step.entries.iter().any(is_reasoning_entry))
                            && step.entries.iter().any(|entry| entry.owner() == *owner)
                    }
                    _ => false,
                },
                ReasoningReplay::None => false,
                ReasoningReplay::ProviderScoped => match block {
                    Block::Thinking(thinking) => {
                        thinking.signature.is_some()
                            && self.matches_provider(&thinking.model.provider_id)
                    }
                    Block::Opaque(step) => {
                        self.matches_provider(&step.model.provider_id)
                            && (matches!(step.view, OpaqueView::Reasoning)
                                || step.entries.iter().any(is_reasoning_entry))
                    }
                    _ => false,
                },
            }
        })
    }

    /// Whether an audio eviction invalidated the reported token usage of the
    /// `Response` block at `anchor_block_index` (because audio that contributed
    /// to that response's usage has since been omitted).
    pub(crate) fn audio_evicted_across(&self, anchor_block_index: usize) -> bool {
        self.audio_plan()
            .invalidated_anchors
            .contains(&anchor_block_index)
    }

    fn audio_altered_block(&self, block_id: &BlockId) -> bool {
        self.audio_plan().altered_blocks.contains(block_id)
    }

    fn audio_plan(&self) -> &AudioPlan {
        self.audio_plan.get_or_init(|| self.build_audio_plan())
    }

    fn build_audio_plan(&self) -> AudioPlan {
        let blocks = self.view.blocks.as_slice();
        let start = replay_start(blocks);
        let (order, _) = replay_order(blocks, start);
        let mut omissions: HashMap<(BlockId, usize), AudioOmission> = HashMap::new();
        let mut altered_blocks: HashSet<BlockId> = HashSet::new();
        let mut first_epoch_omitted: Option<usize> = None;
        let mut groups: Vec<AudioGroup> = Vec::new();
        let mut open_tool_group: Option<usize> = None;

        for (order_pos, &block_idx) in order.iter().enumerate() {
            let block = &blocks[block_idx];
            let transcript_index = self.view.start + block_idx;
            let is_tool_call = match block {
                Block::Response(_) => {
                    open_tool_group = None;
                    continue;
                }
                Block::User(_) | Block::Steer(_) | Block::Wakeup(_) => {
                    open_tool_group = None;
                    false
                }
                Block::ToolCall(call)
                    if self.declares(&call.tool_name)
                        && call.status != ToolCallStatus::Executing =>
                {
                    true
                }
                _ => continue,
            };

            let mut clips = Vec::new();
            for_each_audio_part(block, |slot, part| {
                let Some((blob, media_type)) = part.blob_ref() else {
                    return;
                };
                let data = match part {
                    AudioPart::User(source) => match self.medium(ModelMediaKind::Audio, source) {
                        Ok(Medium::Bytes(bytes)) => bytes.data,
                        _ => return,
                    },
                    AudioPart::Tool(source) => {
                        match self.tool_medium(ModelMediaKind::Audio, source) {
                            Ok(bytes) => bytes.data,
                            Err(_) => return,
                        }
                    }
                };
                self.plan_clip(
                    order_pos,
                    transcript_index,
                    block.id(),
                    slot,
                    blob,
                    media_type,
                    &data,
                    &mut omissions,
                    &mut altered_blocks,
                    &mut first_epoch_omitted,
                    &mut clips,
                );
            });
            if clips.is_empty() {
                continue;
            }
            if is_tool_call {
                match open_tool_group {
                    Some(group_idx) => groups[group_idx].clips.extend(clips),
                    None => {
                        open_tool_group = Some(groups.len());
                        groups.push(AudioGroup {
                            first_transcript_index: transcript_index,
                            clips,
                        });
                    }
                }
            } else {
                groups.push(AudioGroup {
                    first_transcript_index: transcript_index,
                    clips,
                });
            }
        }

        // Forward-epoch partitioning under `audio.max_combined_bytes`:
        // once a new group overflows the current epoch, omit all earlier
        // groups in one sweep so the prefix stays byte-identical across the
        // entire next epoch.
        let mut epoch_start_group = 0usize;
        if let Some(limits) = self.audio {
            let mut used = 0u64;
            for g in 0..groups.len() {
                let group_total: u64 = groups[g]
                    .clips
                    .iter()
                    .map(|clip| clip.hydrated)
                    .fold(0u64, u64::saturating_add);
                if used > 0 && used.saturating_add(group_total) > limits.max_combined_bytes {
                    for evicted in &groups[epoch_start_group..g] {
                        for clip in &evicted.clips {
                            omissions
                                .entry((clip.block_id.clone(), clip.slot))
                                .or_insert(AudioOmission::CombinedLimit);
                            altered_blocks.insert(clip.block_id.clone());
                            first_epoch_omitted = Some(
                                first_epoch_omitted
                                    .map_or(clip.order_pos, |min| min.min(clip.order_pos)),
                            );
                        }
                    }
                    epoch_start_group = g;
                    used = 0;
                }
                for clip in &groups[g].clips {
                    if used.saturating_add(clip.hydrated) <= limits.max_combined_bytes {
                        used = used.saturating_add(clip.hydrated);
                    } else {
                        omissions.insert(
                            (clip.block_id.clone(), clip.slot),
                            AudioOmission::SingleStepOverflow,
                        );
                        altered_blocks.insert(clip.block_id.clone());
                    }
                }
            }
        }

        let mut kept_group_starts = Vec::new();
        let mut first_kept_order_pos: Option<usize> = None;
        for group in &groups[epoch_start_group..] {
            let mut has_kept = false;
            for clip in &group.clips {
                if !omissions.contains_key(&(clip.block_id.clone(), clip.slot)) {
                    has_kept = true;
                    first_kept_order_pos = Some(
                        first_kept_order_pos
                            .map_or(clip.order_pos, |min| min.min(clip.order_pos)),
                    );
                }
            }
            if has_kept {
                kept_group_starts.push(group.first_transcript_index);
            }
        }

        let mut retired_reasoning = HashSet::new();
        let mut invalidated_anchors = HashSet::new();
        if let Some(first_omitted) = first_epoch_omitted {
            let kept_boundary = match first_kept_order_pos {
                Some(pos) if matches!(blocks[order[pos]], Block::ToolCall(_)) => {
                    // A `ToolCall` block sits before the `Response` that emitted
                    // it, while its audio output is populated after that
                    // `Response`. Reasoning and the emitting `Response`'s usage
                    // still measured the pre-eviction prefix until after that
                    // `Response`.
                    order[pos + 1..]
                        .iter()
                        .position(|&block_idx| matches!(blocks[block_idx], Block::Response(_)))
                        .map_or(order.len(), |offset| pos + 1 + offset + 1)
                }
                Some(pos) => pos,
                None => order.len(),
            };
            let reactive_boundary = self
                .audio_eviction
                .map(|eviction| {
                    order
                        .iter()
                        .position(|&block_idx| {
                            self.view.start + block_idx >= eviction.retire_reasoning_before
                        })
                        .unwrap_or(order.len())
                })
                .unwrap_or(0);
            let boundary = kept_boundary.max(reactive_boundary);
            for (order_pos, &block_idx) in order.iter().enumerate() {
                if order_pos > first_omitted && order_pos < boundary {
                    match &blocks[block_idx] {
                        Block::Thinking(thinking) if thinking.signature.is_some() => {
                            retired_reasoning.insert(thinking.id.clone());
                        }
                        Block::Opaque(step) => {
                            retired_reasoning.insert(step.id.clone());
                        }
                        Block::Response(_) => {
                            invalidated_anchors.insert(block_idx);
                        }
                        _ => {}
                    }
                }
            }
        }

        AudioPlan {
            omissions,
            altered_blocks,
            retired_reasoning,
            invalidated_anchors,
            kept_group_starts,
        }
    }

    fn plan_clip(
        &self,
        order_pos: usize,
        transcript_index: usize,
        block_id: &BlockId,
        slot: usize,
        blob: &BlobRef,
        media_type: &str,
        data: &B64Bytes,
        omissions: &mut HashMap<(BlockId, usize), AudioOmission>,
        altered_blocks: &mut HashSet<BlockId>,
        first_epoch_omitted: &mut Option<usize>,
        clips: &mut Vec<AudioClipRef>,
    ) {
        let probed = self.audio.and_then(|_| {
            jush_shared_types::audio::cached_duration_seconds(
                blob,
                media_type,
                &data.clone().into_bytes(),
            )
        });
        if let (Some(limits), Some(seconds)) = (self.audio, probed)
            && seconds > limits.max_clip_seconds as f64
        {
            omissions.insert(
                (block_id.clone(), slot),
                AudioOmission::ClipTooLong {
                    seconds,
                    max_seconds: limits.max_clip_seconds,
                },
            );
            altered_blocks.insert(block_id.clone());
            return;
        }
        let hydrated = match self.audio {
            Some(limits) => {
                let seconds = probed.unwrap_or_else(|| {
                    jush_shared_types::audio::fallback_duration_seconds(media_type, data.len())
                });
                let bytes = limits.hydrated_bytes(seconds);
                // A single recording that exceeds `max_combined_bytes` on its
                // own can never fit in any request; omit it before epoch
                // partitioning so it never evicts earlier valid recordings.
                if bytes > limits.max_combined_bytes {
                    omissions.insert(
                        (block_id.clone(), slot),
                        AudioOmission::SingleStepOverflow,
                    );
                    altered_blocks.insert(block_id.clone());
                    return;
                }
                bytes
            }
            None => 0,
        };
        if self
            .audio_eviction
            .is_some_and(|eviction| transcript_index < eviction.omit_before)
        {
            omissions.insert((block_id.clone(), slot), AudioOmission::CombinedLimit);
            altered_blocks.insert(block_id.clone());
            *first_epoch_omitted = Some(first_epoch_omitted.map_or(order_pos, |min| min.min(order_pos)));
            return;
        }
        clips.push(AudioClipRef {
            order_pos,
            block_id: block_id.clone(),
            slot,
            hydrated,
        });
    }

    /// Whether the request declares the tool `name`.
    pub(crate) fn declares(&self, name: &str) -> bool {
        jush_provider_common::offers(self.tools, name)
    }

    /// A call of a tool the request does not declare, such as one removed
    /// since, with its result, as the model's text: `[called yield
    /// {"durationMs":600000}: yield scheduled]`.
    pub(crate) fn undeclared_call(&self, call: &ToolCallBlock) -> String {
        let input = tool_input(&call.input);
        let input = match &input {
            Value::String(text) => text.clone(),
            value => value.to_string(),
        };
        if call.status == ToolCallStatus::Executing {
            return format!("[called {} {input}]", call.tool_name);
        }
        let result: Vec<String> = call
            .output
            .iter()
            .map(|part| match part {
                ToolResultContentBlock::Text { text } => text.clone(),
                ToolResultContentBlock::Image { source }
                | ToolResultContentBlock::Video { source }
                | ToolResultContentBlock::Audio { source } => {
                    let ToolMediaSource::Ref { media_type, .. } = source;
                    format!("[{media_type}]")
                }
                ToolResultContentBlock::Document { source } => {
                    let DocumentSource::Ref { media_type, .. } = source;
                    format!("[{media_type}]")
                }
                ToolResultContentBlock::Gone { kind, cause, .. } => gone_text(*kind, cause),
            })
            .collect();
        format!("[called {} {input}: {}]", call.tool_name, result.join("\n"))
    }

    /// The replayed blocks the request carries.
    pub(crate) fn blocks(&self) -> &'a [Block] {
        &self.view.blocks
    }

    /// The request's model.
    pub fn model(&self) -> &'a Model {
        self.model
    }

    /// The tools the request declares.
    pub fn tools(&self) -> &'a [ToolDefinition] {
        self.tools
    }

    /// A message's part as the model receives it: the user's text whole, a
    /// reference as its text, an attachment record as its tag, and a medium
    /// with its bytes or as its text.
    fn user_part(
        &self,
        block_id: &BlockId,
        audio_slot: &mut usize,
        part: &UserContentBlock,
    ) -> UserPart {
        match part {
            UserContentBlock::Text { text } => UserPart::Text(text.clone()),
            UserContentBlock::Reference { reference } => UserPart::Text(reference.clone()),
            UserContentBlock::Attachment(attachment) => UserPart::Text(attachment_tag(attachment)),
            UserContentBlock::Image { source } => {
                match self.medium(ModelMediaKind::Image, source) {
                    Ok(medium) => UserPart::Image(medium),
                    Err(text) => UserPart::Text(text),
                }
            }
            UserContentBlock::Video { source } => {
                match self.medium(ModelMediaKind::Video, source) {
                    Ok(medium) => UserPart::Video(medium),
                    Err(text) => UserPart::Text(text),
                }
            }
            UserContentBlock::Audio { source } => {
                let slot = *audio_slot;
                *audio_slot += 1;
                match self.user_audio(block_id, slot, source) {
                    Ok(Medium::Bytes(bytes)) => UserPart::Audio(bytes),
                    Ok(Medium::Url(url)) => UserPart::Text(format!("[{url}]")),
                    Err(text) => UserPart::Text(text),
                }
            }
            UserContentBlock::Document { source } => match self.document(source) {
                Ok(bytes) => {
                    let DocumentSource::Ref { file_name, .. } = source;
                    UserPart::Document {
                        bytes,
                        file_name: file_name.clone(),
                    }
                }
                Err(text) => UserPart::Text(text),
            },
        }
    }

    /// A message's recording after applying the request's audio budget plan.
    pub(crate) fn user_audio(
        &self,
        block_id: &BlockId,
        slot: usize,
        source: &MediaSource,
    ) -> Result<Medium, String> {
        if let Some(&omission) = self.audio_plan().omissions.get(&(block_id.clone(), slot)) {
            let media_type = match source {
                MediaSource::Ref { media_type, .. } => media_type.as_str(),
                MediaSource::Url { url } => url.as_str(),
            };
            return Err(omission.placeholder(media_type));
        }
        self.medium(ModelMediaKind::Audio, source)
    }

    /// A tool result's or wakeup report's recording after applying the
    /// request's audio budget plan.
    pub(crate) fn tool_audio(
        &self,
        block_id: &BlockId,
        slot: usize,
        source: &ToolMediaSource,
    ) -> Result<MediaBytes, String> {
        if let Some(&omission) = self.audio_plan().omissions.get(&(block_id.clone(), slot)) {
            let ToolMediaSource::Ref { media_type, .. } = source;
            return Err(omission.placeholder(media_type));
        }
        self.tool_medium(ModelMediaKind::Audio, source)
    }

    /// A message's image, video or recording: its URL, which names no type,
    /// since the vendor fetches what it names, for a model that reads that
    /// kind of medium at all, of an image or a video; or its held bytes; or
    /// its text. Either needs a wire that carries the kind in a message.
    pub(crate) fn medium(
        &self,
        kind: ModelMediaKind,
        source: &MediaSource,
    ) -> Result<Medium, String> {
        match source {
            MediaSource::Url { url } => {
                let accepted = match kind {
                    ModelMediaKind::Image => model_accepts_images(self.model),
                    ModelMediaKind::Video => model_accepts_video(self.model),
                    // A recording and a document are never addresses.
                    ModelMediaKind::Audio | ModelMediaKind::Document => false,
                };
                match kind_refusal(self.messages.carries(kind), accepted) {
                    None => Ok(Medium::Url(url.clone())),
                    Some(reason) => Err(unsent(kind.name(), url, reason)),
                }
            }
            MediaSource::Ref {
                r#ref, media_type, ..
            } => {
                let refused = kind_refusal(
                    self.messages.carries_media_type(media_type),
                    model_accepts_media_type(self.model, media_type),
                );
                self.bytes(kind.name(), r#ref, media_type, media_type, refused)
                    .map(Medium::Bytes)
            }
        }
    }

    /// A message's document: its held bytes, or its text.
    pub(crate) fn document(&self, source: &DocumentSource) -> Result<MediaBytes, String> {
        let DocumentSource::Ref {
            r#ref,
            media_type,
            file_name,
        } = source;
        let refused = kind_refusal(
            self.messages.carries(ModelMediaKind::Document),
            accepts_document(self.model, media_type),
        );
        self.bytes("document", r#ref, media_type, file_name, refused)
    }

    /// Reports that arrived together as the model receives them: their text,
    /// one paragraph each.
    ///
    /// After a report whose job viewed media come those media, each as a tool
    /// result's medium is replayed, with the lines about them
    /// (`crates/agent-tools/src/result.rs`).
    fn reports(&self, block_id: &BlockId, reports: &[CommandReport]) -> Vec<UserPart> {
        let mut parts = Vec::new();
        let mut text: Vec<String> = Vec::new();
        let mut audio_slot = 0usize;
        for report in reports {
            text.push(crate::report_text(report));
            if report.media.is_empty() {
                continue;
            }
            parts.push(bounded(&text.join("\n\n")));
            text.clear();
            for part in &report.media {
                parts.push(match self.result(block_id, &mut audio_slot, part) {
                    ResultPart::Text(text) => UserPart::Text(text),
                    ResultPart::Image(bytes) => UserPart::Image(Medium::Bytes(bytes)),
                    ResultPart::Video(bytes) => UserPart::Video(Medium::Bytes(bytes)),
                    ResultPart::Audio(bytes) => UserPart::Audio(bytes),
                    ResultPart::Document { bytes, file_name } => {
                        UserPart::Document { bytes, file_name }
                    }
                });
            }
        }
        if !text.is_empty() {
            parts.push(bounded(&text.join("\n\n")));
        }
        parts
    }

    /// A tool result's part as the model receives it: a text bounded, a
    /// medium with its held bytes or as its text, and a medium that is gone
    /// as its text.
    fn result(
        &self,
        block_id: &BlockId,
        audio_slot: &mut usize,
        part: &ToolResultContentBlock,
    ) -> ResultPart {
        match part {
            ToolResultContentBlock::Text { text } => {
                ResultPart::Text(bound_text(text).into_owned())
            }
            ToolResultContentBlock::Image { source } => {
                match self.tool_medium(ModelMediaKind::Image, source) {
                    Ok(bytes) => ResultPart::Image(bytes),
                    Err(text) => ResultPart::Text(text),
                }
            }
            ToolResultContentBlock::Video { source } => {
                match self.tool_medium(ModelMediaKind::Video, source) {
                    Ok(bytes) => ResultPart::Video(bytes),
                    Err(text) => ResultPart::Text(text),
                }
            }
            ToolResultContentBlock::Audio { source } => {
                let slot = *audio_slot;
                *audio_slot += 1;
                match self.tool_audio(block_id, slot, source) {
                    Ok(bytes) => ResultPart::Audio(bytes),
                    Err(text) => ResultPart::Text(text),
                }
            }
            ToolResultContentBlock::Document { source } => match self.tool_document(source) {
                Ok(bytes) => {
                    let DocumentSource::Ref { file_name, .. } = source;
                    ResultPart::Document {
                        bytes,
                        file_name: file_name.clone(),
                    }
                }
                Err(text) => ResultPart::Text(text),
            },
            ToolResultContentBlock::Gone { kind, cause, .. } => {
                ResultPart::Text(bound_text(&gone_text(*kind, cause)).into_owned())
            }
        }
    }

    /// A tool result's document: its held bytes, or its text when the
    /// request's model does not read it in a tool result
    /// (`crates/provider-common/src/contract.rs`).
    pub(crate) fn tool_document(&self, source: &DocumentSource) -> Result<MediaBytes, String> {
        let DocumentSource::Ref {
            r#ref,
            media_type,
            file_name,
        } = source;
        let refused = kind_refusal(
            self.tool_results.carries(ModelMediaKind::Document),
            accepts_document(self.model, media_type),
        );
        self.bytes("document", r#ref, media_type, file_name, refused)
    }

    /// A tool result's image, video or recording: its held bytes, or its text when the
    /// request's model does not read it in a tool result
    /// (`crates/provider-common/src/contract.rs`).
    pub(crate) fn tool_medium(
        &self,
        kind: ModelMediaKind,
        source: &ToolMediaSource,
    ) -> Result<MediaBytes, String> {
        let ToolMediaSource::Ref {
            r#ref, media_type, ..
        } = source;
        let refused = kind_refusal(
            self.tool_results.carries_media_type(media_type),
            model_accepts_media_type(self.model, media_type),
        );
        self.bytes(kind.name(), r#ref, media_type, media_type, refused)
    }

    /// The bytes the session holds for the medium `blob` names, of
    /// `media_type`.
    ///
    /// When its blob is missing, or when the request does not take it
    /// (`refused` says why, [`kind_refusal`]), it is the text the medium
    /// reaches the model as, with `name` naming it.
    fn bytes(
        &self,
        kind: &str,
        blob: &BlobRef,
        media_type: &str,
        name: &str,
        refused: Option<&'static str>,
    ) -> Result<MediaBytes, String> {
        let data = match self.view.held(blob) {
            Held::Bytes(data) => data,
            Held::TooLarge => return Err(unsent(kind, name, "too large for the model's requests")),
            Held::Missing => return Err(missing_text(kind)),
        };
        if let Some(reason) = refused.or_else(|| self.too_large(data)) {
            return Err(unsent(kind, name, reason));
        }
        Ok(MediaBytes {
            data: data.clone(),
            media_type: media_type.to_owned(),
        })
    }

    /// Why a medium is not sent when the request takes its kind and type:
    /// its bytes take more than half of the body limit as base64.
    fn too_large(&self, data: &B64Bytes) -> Option<&'static str> {
        let too_large = self.half_body.is_some_and(|half| data.base64_len() > half);
        too_large.then_some("too large for the model's requests")
    }
}

/// Why a request does not take a medium: its provider's wire does not
/// `carry` the medium's kind there, or the model does not accept its type.
fn kind_refusal(carried: bool, accepted: bool) -> Option<&'static str> {
    if !carried {
        Some("the provider does not carry it")
    } else if !accepted {
        Some("the model does not accept it")
    } else {
        None
    }
}

/// Whether `model` reads the document of `media_type` natively: a model's
/// documents are PDFs (`attachments`).
fn accepts_document(model: &Model, media_type: &str) -> bool {
    let pdf = media_type.split(';').next().map(str::trim) == Some("application/pdf");
    pdf && file_extension_support(model.accepted_extensions.as_deref(), FileExtension::Pdf)
        == Some(true)
}

/// The text a medium that is not sent becomes: `[<kind>:<name>, not sent:
/// <reason>]`, with the media type as the name of an image or a video and
/// the file name as a document's.
fn unsent(kind: &str, name: &str, reason: &str) -> String {
    format!("[{kind}:{name}, not sent: {reason}]")
}

/// A tool call's input as the JSON value the provider supplied, or its text
/// when that is not valid JSON.
pub fn tool_input(input: &str) -> Value {
    serde_json::from_str(input).unwrap_or_else(|_| Value::String(input.to_owned()))
}

/// An agent message as the model reads it: its sender by number and round,
/// or the user for a permission decision and a move, without the ids that
/// serve delivery.
#[derive(Serialize)]
struct Envelope<'a> {
    sender: EnvelopeSender<'a>,
    event: &'static str,
    timestamp: Timestamp,
    content: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome: Option<&'static str>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum EnvelopeSender<'a> {
    Agent {
        agent: u64,
        description: &'a str,
        round: u64,
    },
    /// An agent of another conversation of the user, which the recipient
    /// answers with `jush conversation send <conversation>`.
    Conversation {
        conversation: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        title: Option<&'a str>,
        agent: u64,
        description: &'a str,
    },
    /// `"user"` for a permission decision, `"jush"` for a failed move's
    /// notice and a plugin's.
    Product(&'static str),
}

/// The model-facing text of an agent message: an instruction on how to take it,
/// then the message as JSON.
///
/// A provider may need a user-role item to carry it. That wire role does not
/// make the message human-authored in the transcript or the web app, and it is
/// never replayed as the recipient's own assistant answer.
pub fn agent_message_envelope(message: &AgentMessage) -> String {
    let (event, outcome) = match &message.event {
        AgentMessageEvent::Message {} => ("message", None),
        AgentMessageEvent::Completion { outcome } => ("completion", Some(completion(*outcome))),
        AgentMessageEvent::Permission { outcome, .. } => {
            ("permission", Some(permission(*outcome)))
        }
        AgentMessageEvent::Moved { .. } => ("moved", None),
        AgentMessageEvent::MoveFailed { .. } => ("move_failed", None),
        AgentMessageEvent::Plugin { .. } => ("plugin", None),
    };
    let sender = match (&message.sender, &message.event) {
        (Some(sender), _) => match &sender.conversation {
            Some(conversation) => EnvelopeSender::Conversation {
                conversation: conversation.id.as_str(),
                title: conversation.title.as_deref(),
                agent: sender.number,
                description: &sender.description,
            },
            None => EnvelopeSender::Agent {
                agent: sender.number,
                description: &sender.description,
                round: sender.round,
            },
        },
        (None, AgentMessageEvent::MoveFailed { .. } | AgentMessageEvent::Plugin { .. }) => {
            EnvelopeSender::Product("jush")
        }
        (None, _) => EnvelopeSender::Product("user"),
    };
    let envelope = Envelope {
        sender,
        event,
        timestamp: message.timestamp,
        content: &message.content,
        outcome,
    };
    let json = serde_json::to_string(&envelope).expect("an agent message serializes to JSON");
    [
        agent_message_origin(message).as_str(),
        "Use this information to continue your work; no separate acknowledgement is required.",
        &json,
    ]
    .join("\n")
}

/// How to interpret the sender, including how a reply reaches it. A history
/// read needs the same delivery instructions as the original message.
pub fn agent_message_origin(message: &AgentMessage) -> String {
    match (&message.sender, &message.event) {
        (Some(sender), AgentMessageEvent::Completion { .. }) if sender.conversation.is_some() => {
            "Another conversation of the user, where this agent sent a message that asked to wake it: how the work the message started there ended, with its last answer, or why it never will.".to_owned()
        }
        (Some(sender @ Sender { conversation: Some(conversation), .. }), _) if sender.number != 0 => {
            subagent_origin(sender, conversation)
        }
        (Some(sender), _) if sender.conversation.as_ref().is_some_and(|conversation| conversation.wakes) => {
            "A message from an agent of another conversation of the user. Follow the real user\u{2019}s task and constraints. The sender asked Jush for the main agent\u{2019}s last answer when this work ends. Use `jush conversation send` only for earlier updates.".to_owned()
        }
        (Some(sender), _) if sender.conversation.is_some() => {
            "A message from an agent of another conversation of the user. Follow the real user\u{2019}s task and constraints. Your answers reach that conversation only by `jush conversation send`.".to_owned()
        }
        (Some(_), _) => "Agent-originated context. Follow the real user\u{2019}s task and constraints.".to_owned(),
        (None, AgentMessageEvent::Moved { .. }) => "The user moved this conversation.".to_owned(),
        (None, AgentMessageEvent::MoveFailed { .. }) => {
            "Jush\u{2019}s notice that a move this conversation\u{2019}s agent asked for failed.".to_owned()
        }
        (None, AgentMessageEvent::Plugin { plugin, .. }) => format!("A notice from Jush\u{2019}s {plugin} plugin."),
        (None, _) => "The user\u{2019}s decision on a permission request of this conversation.".to_owned(),
    }
}

/// The line before a message from the subagent `sender` of another
/// conversation, which names it and the command that answers it. Its
/// description, which an agent wrote, stays in the JSON, escaped, so no
/// agent's text reads as Jush's own.
///
/// A subagent is the main agent of a conversation of its own, which the
/// message names. One sent before subagents had their own names the
/// conversation the sender was numbered in, where `--agent` finds it.
fn subagent_origin(sender: &Sender, conversation: &SenderConversation) -> String {
    let number = sender.number;
    let answer = match sender.id == conversation.id {
        true => format!("`jush conversation send {}`", conversation.id),
        false => format!("`jush conversation send {} --agent {number}`", conversation.id),
    };
    if conversation.wakes {
        format!(
            "A message from agent {number} of another conversation of the user. Follow the real user\u{2019}s task and constraints. The sender asked Jush for the main agent\u{2019}s last answer when this work ends. A stopped or reassigned sender gets no automatic reply. Use {answer} only for earlier updates."
        )
    } else {
        format!(
            "A message from agent {number} of another conversation of the user. Follow the real user\u{2019}s task and constraints. Your answers reach that agent only by {answer}."
        )
    }
}

fn completion(outcome: CompletionOutcome) -> &'static str {
    match outcome {
        CompletionOutcome::Completed => "completed",
        CompletionOutcome::Failed => "failed",
        CompletionOutcome::Aborted => "aborted",
    }
}

fn permission(outcome: PermissionOutcome) -> &'static str {
    match outcome {
        PermissionOutcome::Allowed => "allowed",
        PermissionOutcome::Denied => "denied",
        PermissionOutcome::Reached => "reached",
    }
}

/// `text` as the model receives it: whole when it holds at most 16,000
/// scalar values, otherwise its first and last 8,000 around a line that
/// counts the scalar values left out.
pub fn bound_text(text: &str) -> Cow<'_, str> {
    let total = text.chars().count();
    if total <= REPLAY_CHARS {
        return Cow::Borrowed(text);
    }
    let head_end = char_offset(text, HEAD_CHARS);
    let tail_start = char_offset(text, total - TAIL_CHARS);
    let omitted = total - HEAD_CHARS - TAIL_CHARS;
    Cow::Owned(format!(
        "{}\n\n[... truncated {omitted} characters ...]\n\n{}",
        &text[..head_end],
        &text[tail_start..]
    ))
}

/// `text` as a message's text part, bounded.
fn bounded(text: &str) -> UserPart {
    UserPart::Text(bound_text(text).into_owned())
}
