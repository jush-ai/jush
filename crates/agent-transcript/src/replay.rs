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
//! - Only compaction, a clear, a model switch and an edit change what an
//!   earlier request carried, and a retry or a resume cuts back to an earlier
//!   request.

use std::borrow::Cow;
use std::ops::Range;

use jush_agent_store::media::{Held, ModelView, missing_text};
use jush_provider_common::{
    InferenceItem, MediaBytes, Medium, RequestLimits, ResultPart, ToolDefinition, MediaKinds,
    UserPart,
};
use jush_shared_types::{
    comments_content, is_developer_context, is_shared_prefix_source, sent_whole,
    AgentMessage, AgentMessageEvent, B64Bytes, BlobRef, Block, BlockId, CommandReport, CompletionOutcome,
    DocumentSource, PermissionOutcome, Sender, SenderConversation,
    FileExtension, MediaSource, Model, ModelMediaKind, ThinkingConfig, Timestamp, model_accepts_images, model_accepts_video, ToolCallStatus, ToolMediaSource,
    ToolCallBlock, ToolResultContentBlock, UserContentBlock, WakeupPlacement,
    attachment_tag, char_offset,
    file_extension_support, model_accepts_media_type,
};
use serde::Serialize;
use serde_json::Value;

use super::{CLEAR_NOTE, COMPACTION_NOTE, gone_text, latest_answer, replay_start, summary_text};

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
                let content = user.lead_content().iter().chain(&user.content).map(|part| request.user_part(part)).collect();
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
                let content = request.reports(&wakeup.reports);
                items.push(match wakeup.placement {
                    WakeupPlacement::NewTurn => InferenceItem::UserMessage { content },
                    WakeupPlacement::Steer => InferenceItem::UserSteer { content },
                });
            }
            Block::Steer(steer) => items.push(InferenceItem::UserSteer {
                content: comments_content(&steer.comments)
                    .iter()
                    .chain(&steer.content)
                    .map(|part| request.user_part(part))
                    .collect(),
            }),
            Block::AgentMessage(receipt) => items.push(InferenceItem::UserSteer {
                content: vec![UserPart::Text(agent_message_envelope(&receipt.message))],
            }),
            Block::Resume(resume) => items.push(InferenceItem::UserMessage {
                content: vec![UserPart::Text(resume_text(resume))],
            }),
            Block::Thinking(thinking) => {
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
                items.push(InferenceItem::Opaque {
                    model_id: step.model.model.id.clone(),
                    entries: step.entries.clone(),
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
                    items.push(InferenceItem::ToolResult {
                        tool_use_id: call.tool_use_id.clone(),
                        output: call
                            .output
                            .iter()
                            .map(|part| request.result(part))
                            .collect(),
                        is_error: call.status == ToolCallStatus::Error,
                    });
                }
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
            replayed.push(ReplayedBlock {
                id: block.id().clone(),
                items: first..items.len(),
                entries: block.entries().to_vec(),
                kept_past_summary,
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
    /// When set, replays `Block::ReasoningUpdate` blocks after the given
    /// baseline index for the same `(provider_id, model.id)` as
    /// `InferenceItem::ReasoningUpdate`.
    reasoning_updates_from: Option<(usize, &'a str)>,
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
            reasoning_updates_from: None,
        }
    }

    /// Replays in-band `Block::ReasoningUpdate` transitions recorded after
    /// `baseline_index` for `provider_id` and this request's model.
    pub fn with_reasoning_updates(mut self, baseline_index: usize, provider_id: &'a str) -> Self {
        self.reasoning_updates_from = Some((baseline_index, provider_id));
        self
    }

    /// Whether the request declares the tool `name`.
    fn declares(&self, name: &str) -> bool {
        jush_provider_common::offers(self.tools, name)
    }

    /// A call of a tool the request does not declare, such as one removed
    /// since, with its result, as the model's text: `[called yield
    /// {"durationMs":600000}: yield scheduled]`.
    fn undeclared_call(&self, call: &ToolCallBlock) -> String {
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
    fn user_part(&self, part: &UserContentBlock) -> UserPart {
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
                match self.medium(ModelMediaKind::Audio, source) {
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
    fn reports(&self, reports: &[CommandReport]) -> Vec<UserPart> {
        let mut parts = Vec::new();
        let mut text: Vec<String> = Vec::new();
        for report in reports {
            text.push(crate::report_text(report));
            if report.media.is_empty() {
                continue;
            }
            parts.push(bounded(&text.join("\n\n")));
            text.clear();
            for part in &report.media {
                parts.push(match self.result(part) {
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
    fn result(&self, part: &ToolResultContentBlock) -> ResultPart {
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
                match self.tool_medium(ModelMediaKind::Audio, source) {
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
    /// notice.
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
        (None, AgentMessageEvent::MoveFailed { .. }) => EnvelopeSender::Product("jush"),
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
    let origin = match (&message.sender, &message.event) {
        (Some(sender), AgentMessageEvent::Completion { .. }) if sender.conversation.is_some() => {
            "Another conversation of the user, where this agent sent a message that asked to wake it: how the work the message started there ended, with its last answer, or why it never will.".to_owned()
        }
        (Some(Sender { number, conversation: Some(conversation), .. }), _) if *number != 0 => {
            subagent_origin(*number, conversation)
        }
        (Some(sender), _) if sender.conversation.as_ref().is_some_and(|conversation| conversation.wakes) => {
            "A message from an agent of another conversation of the user. Follow the real user\u{2019}s task and constraints. When the work it asks for ends, the last answer of this conversation\u{2019}s main agent goes back to that conversation; send to it with `jush conversation send` only what it needs before then.".to_owned()
        }
        (Some(sender), _) if sender.conversation.is_some() => {
            "A message from an agent of another conversation of the user. Follow the real user\u{2019}s task and constraints. Your answers reach that conversation only by `jush conversation send`.".to_owned()
        }
        (Some(_), _) => "Agent-originated context. Follow the real user\u{2019}s task and constraints.".to_owned(),
        (None, AgentMessageEvent::Moved { .. }) => "The user moved this conversation.".to_owned(),
        (None, AgentMessageEvent::MoveFailed { .. }) => {
            "Jush\u{2019}s notice that a move this conversation\u{2019}s agent asked for failed.".to_owned()
        }
        (None, _) => "The user\u{2019}s decision on a permission request of this conversation.".to_owned(),
    };
    [
        origin.as_str(),
        "Use this information to continue your work; no separate acknowledgement is required.",
        &json,
    ]
    .join("\n")
}

/// The line before a message from the subagent `number` of another
/// conversation, which names it and the command that answers it. Its
/// description, which an agent wrote, stays in the JSON, escaped, so no
/// agent's text reads as Jush's own.
fn subagent_origin(number: u64, conversation: &SenderConversation) -> String {
    let answer = format!("`jush conversation send {} --agent {number}`", conversation.id);
    if conversation.wakes {
        format!(
            "A message from agent {number} of another conversation of the user. Follow the real user\u{2019}s task and constraints. When the work it asks for ends, the last answer of this conversation\u{2019}s main agent goes back to that agent; send to it with {answer} only what it needs before then."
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
