//! Token estimates: compaction decides from these, not from a tokenizer,
//! and the latest usage a provider reported keeps the context estimate
//! close to the provider's own count.

use std::borrow::Cow;

use jush_provider_common::{
    MediaBytes, Medium, ReasoningReplay, ToolDefinition, wire::responses::encrypted_reasoning_len,
};
use jush_shared_types::{
    B64Bytes, BlobRef, Block, BlockId, DocumentSource, KeptMessage, MediaSource, MessageComment,
    ModelMediaKind, OpaqueView, ResponseBlock, ThinkingBlock, ToolCallBlock, ToolCallStatus,
    ToolMediaSource, ToolResultContentBlock, UserContentBlock,
    audio::{CodecClass, codec_class},
    comments_content, sent_whole,
};

use super::{
    COMPACTION_NOTE, gone_text,
    replay::{RequestView, bound_text, is_reasoning_entry, resume_text},
    replay_start,
};

/// An image with its bytes weighs at least this many tokens, as does an
/// image the model fetches by URL.
const IMAGE_TOKENS: u64 = 1_600;
/// Bytes per token of an image with its bytes.
const IMAGE_BYTES_PER_TOKEN: u64 = 1_000;
/// Audio tokens per second when a recording's duration is probed from its
/// container header (1,200 tokens/min, between OpenAI's 10–20 tok/s and
/// Gemini's 32 tok/s).
const AUDIO_TOKENS_PER_SECOND: f64 = 20.0;
/// Fallback floor for an unprobed recording or one fetched by URL (~10–15
/// seconds at 20–32 tokens/s).
const AUDIO_TOKENS: u64 = 300;
/// Fallback bytes per token of unprobed lossy compressed audio (MP3, M4A, OGG,
/// AAC, WebM).
const AUDIO_COMPRESSED_BYTES_PER_TOKEN: u64 = 750;
/// Bytes per token of lossless compressed audio (FLAC).
const AUDIO_LOSSLESS_BYTES_PER_TOKEN: u64 = 2_500;
/// Bytes per token of uncompressed PCM audio (WAV, AIFF, L16/PCM).
const AUDIO_UNCOMPRESSED_BYTES_PER_TOKEN: u64 = 4_000;
/// Bytes per token of a document.
const DOCUMENT_BYTES_PER_TOKEN: u64 = 4;
/// Encryption envelope overhead stripped from decoded Responses API
/// `encrypted_content` bytes before converting to tokens, matching OpenAI
/// Codex CLI's `estimate_reasoning_length`.
const ENCRYPTED_REASONING_OVERHEAD_BYTES: usize = 650;

pub use jush_shared_types::text_tokens;

/// What a provider charges for a tool call beyond its arguments: its
/// framing, the call's name and id, which it counts and never streams.
pub const TOOL_CALL_FRAMING_TOKENS: u64 = 50;

/// The estimate of the output a model streamed: its text, its thinking and
/// its tool calls' arguments, added as they stream.
///
/// A CJK character is a token, and other characters are about 4 a token, as
/// Claude Code counts; each tool call adds its framing. Characters, not
/// UTF-8 bytes, count here, unlike [`text_tokens`], so a delta's split never
/// changes the sum.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct OutputEstimate {
    characters: u64,
    cjk: u64,
    calls: u64,
}

impl OutputEstimate {
    /// Adds streamed text, thinking or tool-call arguments.
    pub fn add_text(&mut self, text: &str) {
        for character in text.chars() {
            if is_cjk(character) {
                self.cjk += 1;
            } else {
                self.characters += 1;
            }
        }
    }

    /// Adds a tool call's framing.
    pub fn add_call(&mut self) {
        self.calls += 1;
    }

    pub fn tokens(&self) -> u64 {
        self.cjk + self.characters.div_ceil(4) + self.calls * TOOL_CALL_FRAMING_TOKENS
    }
}

/// Whether `character` is written in Chinese, Japanese or Korean, a script
/// whose tokenizers spend about a token a character.
fn is_cjk(character: char) -> bool {
    matches!(
        character,
        '\u{1100}'..='\u{11FF}'
            | '\u{2E80}'..='\u{2FDF}'
            | '\u{3000}'..='\u{303F}'
            | '\u{3040}'..='\u{30FF}'
            | '\u{3130}'..='\u{318F}'
            | '\u{31F0}'..='\u{31FF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{AC00}'..='\u{D7AF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{FF00}'..='\u{FFEF}'
            | '\u{20000}'..='\u{3134F}'
    )
}

/// Estimated token weight of a signed `Block::Thinking` signature carrying
/// Responses API `encrypted_content`, using OpenAI Codex CLI's byte-to-token
/// approximation. Returns `0` for signatures without an `encrypted_content`
/// payload (such as Anthropic and Google cryptographic signatures).
pub fn encrypted_reasoning_tokens(signature: &str) -> u64 {
    encrypted_reasoning_tokens_for_tag(signature, None)
}

/// Same as [`encrypted_reasoning_tokens`], restricted to signatures starting
/// with `tag` when `Some`.
pub fn encrypted_reasoning_tokens_for_tag(signature: &str, tag: Option<&str>) -> u64 {
    let Some(encoded_len) = encrypted_reasoning_len(signature, tag) else {
        return 0;
    };
    let approx_bytes = encoded_len
        .saturating_mul(3)
        .checked_div(4)
        .unwrap_or(0)
        .saturating_sub(ENCRYPTED_REASONING_OVERHEAD_BYTES);
    u64::try_from(approx_bytes).unwrap_or(u64::MAX).div_ceil(4)
}

/// Estimated tokens of active (non-retired) encrypted reasoning in `blocks`
/// that `request` replays to its provider.
pub fn encrypted_reasoning_tokens_in(blocks: &[Block], request: &RequestView) -> u64 {
    let provider_id = request.provider_id();
    let replay = request.reasoning_replay();
    blocks
        .iter()
        .map(|block| match block {
            Block::Thinking(thinking) if !request.retires_reasoning(&thinking.id) => {
                thinking_encrypted_tokens(thinking, provider_id, replay)
            }
            _ => 0,
        })
        .sum()
}

/// Estimated tokens of encrypted reasoning in `blocks` matching `replay` (and
/// `provider_id` for [`ReasoningReplay::ProviderScoped`]), without consulting
/// a `RequestView`'s audio-eviction retirement set.
pub fn encrypted_reasoning_tokens_for_replay(
    blocks: &[Block],
    provider_id: Option<&str>,
    replay: &ReasoningReplay,
) -> u64 {
    blocks
        .iter()
        .map(|block| match block {
            Block::Thinking(thinking) => thinking_encrypted_tokens(thinking, provider_id, replay),
            _ => 0,
        })
        .sum()
}

fn thinking_encrypted_tokens(
    thinking: &ThinkingBlock,
    provider_id: Option<&str>,
    replay: &ReasoningReplay,
) -> u64 {
    let Some(sig) = thinking.signature.as_deref() else {
        return 0;
    };
    match replay {
        ReasoningReplay::SignatureTag(tag) => {
            encrypted_reasoning_tokens_for_tag(sig, Some(tag.as_str()))
        }
        ReasoningReplay::EntryOwner(_) | ReasoningReplay::None => 0,
        ReasoningReplay::ProviderScoped => {
            if provider_id.is_none_or(|id| id == thinking.model.provider_id) {
                encrypted_reasoning_tokens(sig)
            } else {
                0
            }
        }
    }
}

/// A block's estimate in `request`: the estimate of its text plus the
/// weight of its media, each as the request carries it: with its bytes,
/// weighed by them, or as the text that names it, which counts as text.
pub fn block_tokens(block: &Block, request: &RequestView) -> u64 {
    if let Block::Thinking(thinking) = block {
        if request.retires_reasoning(&thinking.id) {
            return 0;
        }
        return match &thinking.signature {
            Some(_) => {
                let plain = text_tokens(&thinking.text);
                let encrypted = thinking_encrypted_tokens(
                    thinking,
                    request.provider_id(),
                    request.reasoning_replay(),
                );
                plain.max(encrypted)
            }
            None => text_tokens(&bound_text(&thinking.text)),
        };
    }
    let (text, media) = block_estimate(block, request);
    text_tokens(&text) + media
}

/// The estimate of a tool's definition: its JSON's, as a request declares
/// it.
pub fn tool_tokens(tool: &ToolDefinition) -> u64 {
    let json = serde_json::json!({
        "name": tool.name,
        "description": tool.description,
        "input_schema": tool.input_schema,
    });
    text_tokens(&json.to_string())
}

/// The estimate of what a request carries before its history: its
/// `system_prompt` and `tools`, each its text's.
pub fn prompt_tokens(system_prompt: &str, tools: &[ToolDefinition]) -> u64 {
    text_tokens(system_prompt) + tools.iter().map(tool_tokens).sum::<u64>()
}

/// Where the estimate of the next request starts weighing blocks: the
/// latest usage a provider reported, and the first block after its
/// `response`; or no usage and where replay starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextAnchor {
    /// Whether a reported usage anchors the estimate.
    pub anchored: bool,
    /// The reported usage the estimate starts from; zero without one.
    pub tokens: u64,
    /// The index, in the blocks the anchor was found in, of the first block
    /// whose estimate is added: only these blocks' media weigh.
    pub from: usize,
}

/// The anchor of the next request over the replayed `blocks`.
///
/// There is none when a compaction came after the latest response or when the
/// last compaction has no marker yet. Reported usage above a model's declared
/// context window is still trusted, since a vendor backend may accept prompts
/// past the catalog's default window and falling back to an unanchored
/// estimate would undercount and hide the overflow.
pub fn context_anchor(blocks: &[Block]) -> ContextAnchor {
    match usage_anchor(blocks) {
        Some((index, tokens)) => ContextAnchor {
            anchored: true,
            tokens,
            from: index + 1,
        },
        None => ContextAnchor {
            anchored: false,
            tokens: 0,
            from: replay_start(blocks),
        },
    }
}

/// The estimate of `request`, the next request of its model, with
/// `system_prompt`.
///
/// It is its [`context_anchor`] plus the estimates of the blocks from the
/// anchor on. Without an anchor, it is the estimate of the system prompt and
/// the tools in its place, so a request just after a compaction is not read as
/// the history alone.
pub fn context_tokens(request: &RequestView, system_prompt: &str) -> u64 {
    let blocks = request.blocks();
    let anchor = context_anchor(blocks);
    if anchor.anchored {
        let anchor_idx = anchor.from.saturating_sub(1);
        let start = replay_start(blocks);
        if request.audio_evicted_across(anchor_idx) {
            return prompt_tokens(system_prompt, request.tools())
                + blocks_tokens(&blocks[start..], request);
        }
        let anchored_total = anchor.tokens
            + unanswered_tool_outputs_tokens(blocks, anchor_idx, request)
            + blocks_tokens(&blocks[anchor.from..], request);
        let active_encrypted = encrypted_reasoning_tokens_in(&blocks[start..], request);
        return anchored_total.max(active_encrypted);
    }
    anchor_tokens(&anchor, system_prompt, request.tools())
        + blocks_tokens(&blocks[anchor.from..], request)
}

/// The earliest index in `blocks` of a completed `Block::ToolCall` emitted by
/// the anchor `Block::Response` at `anchor_idx` (whose `.output` was populated
/// after that response reported its usage), or `None` when none exists.
pub fn anchor_unanswered_tools_start(blocks: &[Block], anchor_idx: usize) -> Option<usize> {
    let mut earliest = None;
    let mut idx = anchor_idx;
    while idx > 0 {
        idx -= 1;
        match &blocks[idx] {
            Block::ToolCall(call) => {
                if call.status != ToolCallStatus::Executing && !call.output.is_empty() {
                    earliest = Some(idx);
                }
            }
            Block::Response(_)
            | Block::User(_)
            | Block::Steer(_)
            | Block::Wakeup(_)
            | Block::Resume(_)
            | Block::Clear(_)
            | Block::CompactionBoundary(_)
            | Block::CompactionMarker(_) => break,
            _ => {}
        }
    }
    earliest
}

/// Estimates the tool outputs completed after the anchor `Block::Response` at
/// `anchor_idx` (weighing only `.output`, since `.tool_name` and `.input` were
/// already counted in the anchor response's `output_tokens`).
pub fn unanswered_tool_outputs_tokens(
    blocks: &[Block],
    anchor_idx: usize,
    request: &RequestView,
) -> u64 {
    let Some(from) = anchor_unanswered_tools_start(blocks, anchor_idx) else {
        return 0;
    };
    blocks[from..anchor_idx]
        .iter()
        .map(|block| match block {
            Block::ToolCall(call)
                if call.status != ToolCallStatus::Executing && !call.output.is_empty() =>
            {
                tool_output_tokens(block.id(), call, request)
            }
            _ => 0,
        })
        .sum()
}

fn tool_output_tokens(block_id: &BlockId, call: &ToolCallBlock, request: &RequestView) -> u64 {
    if !request.declares(&call.tool_name) {
        return text_tokens(&bound_text(&request.undeclared_call(call)));
    }
    let mut lines = Vec::with_capacity(call.output.len());
    let mut media = 0;
    let mut audio_slot = 0;
    for part in &call.output {
        let (line, weight) = result_estimate(block_id, &mut audio_slot, part, request);
        lines.push(line);
        media += weight;
    }
    text_tokens(&lines.join("\n")) + media
}

/// What the estimate starts from at `anchor`: the usage it holds, or
/// without one the estimate of `system_prompt` and `tools`.
pub fn anchor_tokens(anchor: &ContextAnchor, system_prompt: &str, tools: &[ToolDefinition]) -> u64 {
    if anchor.anchored {
        anchor.tokens
    } else {
        prompt_tokens(system_prompt, tools)
    }
}

/// The estimates of `blocks`, summed, each as `request` carries it.
pub fn blocks_tokens(blocks: &[Block], request: &RequestView) -> u64 {
    blocks.iter().map(|block| block_tokens(block, request)).sum()
}

/// The latest response block with usage above zero, and that usage, unless
/// a compaction invalidated it.
fn usage_anchor(blocks: &[Block]) -> Option<(usize, u64)> {
    let boundary = blocks.iter().rev().find_map(|block| match block {
        Block::CompactionBoundary(boundary) => Some(&boundary.id),
        _ => None,
    });
    if let Some(boundary) = boundary {
        let marked = blocks.iter().any(
            |block| matches!(block, Block::CompactionMarker(marker) if &marker.boundary_id == boundary),
        );
        // A summary inserted before retained responses changes the history
        // their usage measured, until its marker says what it replaced.
        if !marked {
            return None;
        }
    }
    for (index, block) in blocks.iter().enumerate().rev() {
        match block {
            Block::CompactionBoundary(_) | Block::CompactionMarker(_) => return None,
            // A response without usage anchors nothing: the estimate goes
            // on from an earlier one, weighing the blocks after it.
            Block::Response(ResponseBlock { usage: Some(usage), .. }) => {
                let tokens = usage.input_tokens
                    + usage.output_tokens
                    + usage.cache_read_tokens
                    + usage.cache_write_tokens;
                if tokens > 0 {
                    return Some((index, tokens));
                }
            }
            _ => {}
        }
    }
    None
}

/// The text a block's estimate counts, and the weight of its media.
fn block_estimate(block: &Block, request: &RequestView) -> (String, u64) {
    let text = match block {
        Block::User(user) => {
            return with_comments(block.id(), &user.content, &user.comments, request);
        }
        Block::Steer(steer) => {
            return with_comments(block.id(), &steer.content, &steer.comments, request);
        }
        Block::ToolCall(call) if !request.declares(&call.tool_name) => {
            bound_text(&request.undeclared_call(call)).into_owned()
        }
        Block::ToolCall(call) => {
            let mut lines = vec![
                Cow::Borrowed(call.tool_name.as_str()),
                Cow::Borrowed(call.input.as_str()),
            ];
            let mut media = 0;
            let mut audio_slot = 0;
            for part in &call.output {
                let (line, weight) = result_estimate(block.id(), &mut audio_slot, part, request);
                lines.push(line);
                media += weight;
            }
            return (lines.join("\n"), media);
        }
        Block::Wakeup(wakeup) => {
            let mut lines = vec![bound_text(&crate::reports_text(&wakeup.reports)).into_owned()];
            let mut media = 0;
            let mut audio_slot = 0;
            for part in wakeup.reports.iter().flat_map(|report| &report.media) {
                let (line, weight) = result_estimate(block.id(), &mut audio_slot, part, request);
                lines.push(line.into_owned());
                media += weight;
            }
            return (lines.join("\n"), media);
        }
        Block::Context(context) if sent_whole(&context.source) => context.text.clone(),
        Block::Context(context) => bound_text(&context.text).into_owned(),
        Block::AgentMessage(receipt) => {
            serde_json::to_string(&receipt.message).expect("an agent message serializes to JSON")
        }
        Block::Resume(resume) => resume_text(resume),
        Block::Thinking(_) => unreachable!("block_tokens handles Block::Thinking directly"),
        Block::Opaque(step) => {
            if request.retires_reasoning(&step.id) {
                if matches!(step.view, OpaqueView::Reasoning) {
                    String::new()
                } else {
                    step.entries
                        .iter()
                        .filter(|entry| !is_reasoning_entry(entry))
                        .map(|entry| entry.json())
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            } else {
                step.entries
                    .iter()
                    .map(|entry| entry.json())
                    .collect::<Vec<_>>()
                    .join("\n")
            }
        }
        Block::Text(text) => bound_text(&text.text).into_owned(),
        Block::Response(response) => {
            serde_json::to_string(&response.usage).expect("token usage serializes to JSON")
        }
        Block::Error(error) => error.message.clone(),
        Block::Abort(_) => "aborted".to_owned(),
        // The model receives nothing of it.
        Block::AccountSwitch(_) | Block::ReasoningUpdate(_) => String::new(),
        Block::CompactionBoundary(boundary) if let Some(range) = boundary.history => {
            super::compaction::history_note(range)
        }
        // The note, the messages it kept and the summary, as the model
        // reads them.
        Block::CompactionBoundary(boundary) => std::iter::once(COMPACTION_NOTE.to_owned())
            .chain(boundary.kept.iter().map(KeptMessage::model_text))
            .chain([bound_text(&boundary.summary).into_owned()])
            .collect::<Vec<_>>()
            .join("\n"),
        Block::CompactionMarker(marker) => marker.compacted_tokens.to_string(),
        Block::Clear(_) => crate::CLEAR_NOTE.to_owned(),
    };
    (text, 0)
}

/// A message's or a steer's estimate with its comments before its content:
/// their text parts, each bounded as replay bounds it, and their pictures.
fn with_comments(
    block_id: &BlockId,
    content: &[UserContentBlock],
    comments: &[MessageComment],
    request: &RequestView,
) -> (String, u64) {
    let lead = comments_content(comments);
    let mut audio_slot = 0;
    if lead.is_empty() {
        return content_estimate(block_id, &mut audio_slot, content, request);
    }
    let (lead_text, lead_media) = content_estimate(block_id, &mut audio_slot, &lead, request);
    let (text, media) = content_estimate(block_id, &mut audio_slot, content, request);
    (format!("{lead_text}\n{text}"), media + lead_media)
}

/// A message's content: one line per part, and the weight of its media.
fn content_estimate(
    block_id: &BlockId,
    audio_slot: &mut usize,
    content: &[UserContentBlock],
    request: &RequestView,
) -> (String, u64) {
    let mut lines = Vec::with_capacity(content.len());
    let mut media = 0;
    for part in content {
        let (line, weight) = content_part_estimate(block_id, audio_slot, part, request);
        lines.push(line);
        media += weight;
    }
    (lines.join("\n"), media)
}

/// A message's part: its line, and the weight of the medium the request
/// carries.
///
/// - An image, a video or a recording weighs its URL or media type, plus the
///   weight of its bytes (or duration / floor) for images and recordings.
/// - A document weighs `<fileName> <mediaType>`.
/// - A medium the request carries as text weighs that text.
/// - Videos weigh nothing.
fn content_part_estimate<'a>(
    block_id: &BlockId,
    audio_slot: &mut usize,
    part: &'a UserContentBlock,
    request: &RequestView,
) -> (Cow<'a, str>, u64) {
    match part {
        UserContentBlock::Text { text } => (Cow::Borrowed(text.as_str()), 0),
        UserContentBlock::Reference { reference } => (Cow::Borrowed(reference.as_str()), 0),
        UserContentBlock::Attachment(attachment) => (
            Cow::Owned(format!("{} {}", attachment.id, attachment.name)),
            0,
        ),
        UserContentBlock::Image { source } => match request.medium(ModelMediaKind::Image, source) {
            Ok(Medium::Bytes(MediaBytes { data, media_type })) => {
                (Cow::Owned(media_type), image_weight(&data))
            }
            Ok(Medium::Url(url)) => (Cow::Owned(url), IMAGE_TOKENS),
            Err(text) => (Cow::Owned(text), 0),
        },
        UserContentBlock::Video { source } => match request.medium(ModelMediaKind::Video, source) {
            Ok(Medium::Bytes(MediaBytes { media_type, .. })) => (Cow::Owned(media_type), 0),
            Ok(Medium::Url(url)) => (Cow::Owned(url), 0),
            Err(text) => (Cow::Owned(text), 0),
        },
        UserContentBlock::Audio { source } => {
            let slot = *audio_slot;
            *audio_slot += 1;
            match request.user_audio(block_id, slot, source) {
                Ok(Medium::Bytes(MediaBytes { data, media_type })) => {
                    let blob = match source {
                        MediaSource::Ref { r#ref, .. } => Some(r#ref),
                        MediaSource::Url { .. } => None,
                    };
                    let weight = audio_weight(blob, &media_type, &data);
                    (Cow::Owned(media_type), weight)
                }
                Ok(Medium::Url(url)) => (Cow::Owned(url), AUDIO_TOKENS),
                Err(text) => (Cow::Owned(text), 0),
            }
        }
        UserContentBlock::Document { source } => match request.document(source) {
            Ok(MediaBytes { data, media_type }) => {
                let DocumentSource::Ref { file_name, .. } = source;
                (
                    Cow::Owned(format!("{file_name} {media_type}")),
                    byte_count(data.len()).div_ceil(DOCUMENT_BYTES_PER_TOKEN),
                )
            }
            Err(text) => (Cow::Owned(text), 0),
        },
    }
}

/// A tool result's part: its line, and the weight of the medium the
/// request carries. A medium is its media type, or the text the request
/// carries in its place, and a medium that is gone is its text.
fn result_estimate<'a>(
    block_id: &BlockId,
    audio_slot: &mut usize,
    part: &'a ToolResultContentBlock,
    request: &RequestView,
) -> (Cow<'a, str>, u64) {
    let (kind, source) = match part {
        ToolResultContentBlock::Text { text } => return (bound_text(text), 0),
        ToolResultContentBlock::Gone { kind, cause, .. } => {
            return (Cow::Owned(gone_text(*kind, cause)), 0);
        }
        ToolResultContentBlock::Image { source } => (ModelMediaKind::Image, source),
        ToolResultContentBlock::Video { source } => (ModelMediaKind::Video, source),
        ToolResultContentBlock::Audio { source } => {
            let slot = *audio_slot;
            *audio_slot += 1;
            return match request.tool_audio(block_id, slot, source) {
                Ok(MediaBytes { data, media_type }) => {
                    let ToolMediaSource::Ref { r#ref, .. } = source;
                    let weight = audio_weight(Some(r#ref), &media_type, &data);
                    (Cow::Owned(media_type), weight)
                }
                Err(text) => (Cow::Owned(text), 0),
            };
        }
        ToolResultContentBlock::Document { source } => {
            return match request.tool_document(source) {
                Ok(MediaBytes { data, media_type }) => {
                    let DocumentSource::Ref { file_name, .. } = source;
                    (
                        Cow::Owned(format!("{file_name} {media_type}")),
                        byte_count(data.len()).div_ceil(DOCUMENT_BYTES_PER_TOKEN),
                    )
                }
                Err(text) => (Cow::Owned(text), 0),
            };
        }
    };
    match request.tool_medium(kind, source) {
        Ok(MediaBytes { data, media_type }) => {
            let weight = match kind {
                ModelMediaKind::Image => image_weight(&data),
                ModelMediaKind::Audio | ModelMediaKind::Video | ModelMediaKind::Document => 0,
            };
            (Cow::Owned(media_type), weight)
        }
        Err(text) => (Cow::Owned(text), 0),
    }
}

/// The weight of an image the request carries with its bytes.
fn image_weight(data: &B64Bytes) -> u64 {
    IMAGE_TOKENS.max(byte_count(data.len()).div_ceil(IMAGE_BYTES_PER_TOKEN))
}

/// The weight of a recording the request carries with its bytes: duration-based
/// when container headers can be probed (cached by `blob`), falling back to
/// codec compression class when unprobed.
fn audio_weight(blob: Option<&BlobRef>, media_type: &str, data: &B64Bytes) -> u64 {
    let probed = match blob {
        Some(blob) => jush_shared_types::audio::cached_duration_seconds(
            blob,
            media_type,
            &data.clone().into_bytes(),
        ),
        None => jush_shared_types::audio::duration_seconds(media_type, &data.clone().into_bytes()),
    };
    if let Some(seconds) = probed {
        return ((seconds * AUDIO_TOKENS_PER_SECOND).ceil() as u64).max(1);
    }
    let bytes_per_token = match codec_class(media_type) {
        CodecClass::Lossless => AUDIO_LOSSLESS_BYTES_PER_TOKEN,
        CodecClass::Uncompressed => AUDIO_UNCOMPRESSED_BYTES_PER_TOKEN,
        CodecClass::Compressed => AUDIO_COMPRESSED_BYTES_PER_TOKEN,
    };
    AUDIO_TOKENS.max(byte_count(data.len()).div_ceil(bytes_per_token))
}
fn byte_count(bytes: usize) -> u64 {
    u64::try_from(bytes).expect("a length fits in 64 bits")
}
