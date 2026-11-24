//! The Messages API request body (`crates/shared-types/src/model.rs`).
//!
//! It holds the transcript as alternating user and assistant messages, the
//! tools, the output limit, thinking, the service tier, and the marks where the
//! vendor caches a session's requests.

use std::borrow::Cow;

use jush_provider_common::{
    InferenceItem, InferenceRequest, MediaBytes, Medium, PromptCache, ResultPart, ToolDefinition,
    UserPart, json_body, thinking::effort_budget, wire::messages,
};
use jush_shared_types::{B64Bytes, ModelMediaKind, ThinkingConfig, ThinkingForm, ThinkingSummary, is_blank};
use serde::Serialize;

/// The prefix this provider puts on the signatures and redacted data it
/// receives, so that on replay it sends back only its vendor's: another
/// vendor's signature would fail the vendor's check.
pub(crate) const SIGNATURE_TAG: &str = "anthropic:";

/// `max_tokens` when the model names no output limit: the API requires one, and
/// agent turns stream long tool-heavy answers, which small defaults cut off.
const DEFAULT_MAX_TOKENS: u32 = 32_000;

/// The smallest thinking budget the API accepts, which is also what a budget
/// keeps below `max_tokens`.
const MIN_THINKING_BUDGET: u32 = 1_024;

/// A mark on the block where the vendor writes a cache entry, and where a
/// later request reads it back, kept for the entry's lifetime, or the
/// vendor's default without one.
fn cache_mark(ttl: Option<&str>) -> CacheControl<'_> {
    CacheControl { kind: "ephemeral", ttl }
}

/// The beta that lets a request say what a replayed thinking block whose
/// prefix changed does.
pub(crate) const THINKING_BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";

/// The earliest Claude version that binds its thinking to the prefix: 5.1.
/// A floor and not a list, since every later model binds too.
const BINDING_SINCE: (u32, u32) = (5, 1);

/// A request's JSON body, and whether it sets what a thinking block whose
/// prefix changed does, which needs [`THINKING_BINDING_BETA`].
pub(crate) struct Encoded {
    pub body: Vec<u8>,
    pub binding: bool,
}

/// The JSON body of `request`, whose cache marks ask for `ttl`, to an
/// endpoint that takes the binding `controls` when it is Anthropic's own.
pub(crate) fn encode(request: &InferenceRequest, form: ThinkingForm, ttl: Option<&str>, controls: bool) -> Encoded {
    let body = body(request, form, ttl, controls);
    let binding = matches!(body.thinking, Some(Thinking::Adaptive { block_binding: Some(_), .. }));
    Encoded {
        body: json_body(&body),
        binding,
    }
}

#[derive(Serialize)]
struct Body<'a> {
    model: &'a str,
    messages: Vec<Message<'a>>,
    max_tokens: u32,
    stream: bool,
    /// The system prompt as one text block, which can carry a mark.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    system: Vec<Content<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<Tool<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<Thinking>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_config: Option<OutputConfig<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    service_tier: Option<&'a str>,
}

#[derive(Serialize)]
struct Message<'a> {
    role: Role,
    content: Vec<Content<'a>>,
}

/// A block's place in the messages: its message's index and its own.
type Position = (usize, usize);

/// A content block with the cache mark it may carry.
#[derive(Serialize)]
struct Content<'a> {
    #[serde(flatten)]
    block: Block<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_control: Option<CacheControl<'a>>,
}

impl<'a> From<Block<'a>> for Content<'a> {
    fn from(block: Block<'a>) -> Self {
        Self {
            block,
            cache_control: None,
        }
    }
}

impl Content<'_> {
    /// Whether the API takes a mark on this block: it takes none on
    /// reasoning.
    fn can_mark(&self) -> bool {
        !matches!(
            self.block,
            Block::Thinking { .. } | Block::Recorded(_)
        )
    }
}

#[derive(Clone, Copy, Serialize)]
struct CacheControl<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    ttl: Option<&'a str>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Role {
    User,
    Assistant,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Block<'a> {
    Text {
        text: Cow<'a, str>,
    },
    Image {
        source: Base64<'a>,
    },
    Document {
        source: Base64<'a>,
        title: &'a str,
    },
    ToolUse {
        id: Cow<'a, str>,
        name: &'a str,
        input: Cow<'a, serde_json::Value>,
    },
    ToolResult {
        tool_use_id: Cow<'a, str>,
        content: Vec<ResultBlock<'a>>,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        is_error: bool,
    },
    Thinking {
        thinking: &'a str,
        signature: &'a str,
    },
    /// A block the vendor sent that Jush keeps whole, such as redacted
    /// reasoning, sent back as it came.
    #[serde(untagged)]
    Recorded(&'a serde_json::value::RawValue),
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ResultBlock<'a> {
    Text { text: Cow<'a, str> },
    Image { source: Base64<'a> },
    Document { source: Base64<'a>, title: &'a str },
}

/// Inline bytes; `data` serializes as base64.
#[derive(Serialize)]
struct Base64<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    media_type: &'a str,
    data: &'a B64Bytes,
}

impl<'a> From<&'a MediaBytes> for Base64<'a> {
    fn from(bytes: &'a MediaBytes) -> Self {
        Self {
            kind: "base64",
            media_type: &bytes.media_type,
            data: &bytes.data,
        }
    }
}

#[derive(Serialize)]
struct Tool<'a> {
    name: &'a str,
    description: &'a str,
    input_schema: &'a serde_json::Map<String, serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_control: Option<CacheControl<'a>>,
}

impl<'a> From<&'a ToolDefinition> for Tool<'a> {
    fn from(tool: &'a ToolDefinition) -> Self {
        Self {
            name: &tool.name,
            description: &tool.description,
            input_schema: &tool.input_schema,
            cache_control: None,
        }
    }
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Thinking {
    /// A fixed token budget.
    Enabled { budget_tokens: u32 },
    /// Thinking whose depth the effort level sets; without `display`, the
    /// model's own.
    Adaptive {
        #[serde(skip_serializing_if = "Option::is_none")]
        display: Option<Display>,
        #[serde(skip_serializing_if = "Option::is_none")]
        block_binding: Option<BlockBinding>,
    },
}

/// What the vendor does with a replayed thinking block whose prefix, the
/// system prompt, the tools and every message before it, changed since the
/// model wrote it: it leaves each such block out, where it would refuse the
/// request.
///
/// Jush's system prompt changes during a conversation: its capability index
/// follows the commands the user and the program turn on, a program changes
/// a conversation's system prompt, and a release rewords its guide. Each
/// change would otherwise end every conversation that holds thinking, Resume
/// included. The model loses that reasoning once, and the prompt cache from
/// the first block dropped; the blocks written since bind to the new prefix.
#[derive(Serialize)]
struct BlockBinding {
    prefix_mismatch_behavior: &'static str,
}

/// Whether `model`, a Claude model's id such as `claude-sonnet-5-5`, binds
/// its thinking to the prefix. A gateway's prefix (`anthropic/…`) and a
/// suffix after `@` or `:` are not its name, and a snapshot's date, such as
/// `claude-opus-5-20260901`, is no minor version.
fn binds_thinking(model: &str) -> bool {
    let name = model.rsplit('/').next().unwrap_or(model);
    let name = name.split(['@', ':']).next().unwrap_or(name);
    let Some(rest) = name.strip_prefix("claude-") else {
        return false;
    };
    let mut numbers = rest
        .split('-')
        .skip_while(|part| !part.chars().all(|c| c.is_ascii_digit()));
    let Some(major) = numbers.next().and_then(|part| part.parse::<u32>().ok()) else {
        return false;
    };
    let minor = numbers
        .next()
        .filter(|part| part.len() <= 2 && part.chars().all(|c| c.is_ascii_digit()))
        .and_then(|part| part.parse::<u32>().ok())
        .unwrap_or(0);
    (major, minor) >= BINDING_SINCE
}

/// Whether a thinking block streams a readable summary or empty text.
#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Display {
    Summarized,
    Omitted,
}

#[derive(Serialize)]
struct OutputConfig<'a> {
    effort: &'a str,
}

fn body<'a>(request: &'a InferenceRequest, form: ThinkingForm, ttl: Option<&'a str>, controls: bool) -> Body<'a> {
    let max_tokens = request
        .max_output_tokens()
        .map_or(DEFAULT_MAX_TOKENS, |limit| limit.get());
    let (mut thinking, output_config) = thinking(request.thinking.as_ref(), max_tokens, form);
    // The setting is the vendor's own, and its models take it only with
    // adaptive thinking. A model that binds thinks adaptively when the
    // request says nothing of thinking, so saying so changes nothing else.
    if controls && binds_thinking(&request.model_id) {
        let binding = BlockBinding {
            prefix_mismatch_behavior: "drop_block",
        };
        match &mut thinking {
            Some(Thinking::Adaptive { block_binding, .. }) => *block_binding = Some(binding),
            Some(Thinking::Enabled { .. }) => {}
            None => {
                thinking = Some(Thinking::Adaptive {
                    display: None,
                    block_binding: Some(binding),
                });
            }
        }
    }
    let mut system = Vec::new();
    if !is_blank(&request.system_prompt) {
        let prompt = Block::Text {
            text: Cow::Borrowed(&request.system_prompt),
        };
        system.push(Content::from(prompt));
    }
    let mut tools: Vec<Tool<'_>> = request.tools.iter().map(Tool::from).collect();
    // The API writes a cache entry only at a marked block, and a mark finds an
    // earlier entry only within the 20 blocks that end at it. A turn can add
    // more than that (ten parallel tool calls with their results), and one mark
    // at the end would miss the previous request's entry.
    //
    // So a session's request carries up to four marks (Anthropic's limit):
    //
    // - the system/tools prefix;
    // - the leading shared context prefix (instructions, execution);
    // - the last block the session's latest answered request carried;
    // - the request's last block.
    //
    // They are the block form, not the top-level automatic one, which
    // compatible endpoints do not all accept.
    let messages = match request.prompt_cache {
        PromptCache::Off => messages(&request.items, 0, 0).0,
        PromptCache::Session {
            answered_items,
            shared_context_items,
        } => {
            let (mut messages, shared_end, answered_end) =
                messages(&request.items, shared_context_items, answered_items);
            let mark = cache_mark(ttl);
            mark_shared_prefix(&mut system, &mut tools, mark);
            let request_end = last_position(&messages);
            for position in [shared_end, answered_end, request_end].into_iter().flatten() {
                mark_at(&mut messages, position, mark);
            }
            messages
        }
    };
    Body {
        model: &request.model_id,
        messages,
        max_tokens,
        stream: true,
        system,
        tools,
        thinking,
        output_config,
        service_tier: request.service_tier_id.as_deref(),
    }
}

/// Marks the end of what the nodes of one product and profile share: the
/// system prompt, or the last tool when the prompt is blank. Its entry serves
/// a conversation's first request and each request after a summary.
fn mark_shared_prefix<'a>(system: &mut [Content<'a>], tools: &mut [Tool<'a>], mark: CacheControl<'a>) {
    if let Some(prompt) = system.last_mut() {
        prompt.cache_control = Some(mark);
    } else if let Some(tool) = tools.last_mut() {
        tool.cache_control = Some(mark);
    }
}

/// Marks the block at `position`, or the nearest block before it that can
/// carry a mark.
fn mark_at<'a>(messages: &mut [Message<'a>], position: Position, mark: CacheControl<'a>) {
    let (last_message, last_block) = position;
    for index in (0..=last_message).rev() {
        let content = &mut messages[index].content;
        let end = if index == last_message {
            last_block + 1
        } else {
            content.len()
        };
        if let Some(block) = content[..end]
            .iter_mut()
            .rev()
            .find(|block| block.can_mark())
        {
            block.cache_control = Some(mark);
            return;
        }
    }
}

/// The position of the last block of `messages`; every message holds one.
fn last_position(messages: &[Message<'_>]) -> Option<Position> {
    let last = messages.last()?;
    Some((messages.len() - 1, last.content.len() - 1))
}

/// The thinking setting as the Messages API takes it.
///
/// - A budget is a budget, kept at least the API's minimum and below
///   `max_tokens`.
/// - An effort or an adaptive setting is adaptive thinking at that effort,
///   which streams a summary unless the setting turns summaries off. For a
///   model whose form is a budget, it is the effort's budget.
/// - Off or no setting is no thinking field.
///
/// The newest Claude models refuse a token budget, and adaptive thinking and
/// `output_config` are Anthropic's own, so the model's form decides.
fn thinking(
    config: Option<&ThinkingConfig>,
    max_tokens: u32,
    form: ThinkingForm,
) -> (Option<Thinking>, Option<OutputConfig<'_>>) {
    let budget = |budget_tokens: u32| {
        let ceiling = MIN_THINKING_BUDGET.max(max_tokens.saturating_sub(MIN_THINKING_BUDGET));
        let budget_tokens = budget_tokens.min(ceiling).max(MIN_THINKING_BUDGET);
        (Some(Thinking::Enabled { budget_tokens }), None)
    };
    match config {
        None | Some(ThinkingConfig::Disabled {}) => (None, None),
        Some(ThinkingConfig::Budget { budget_tokens }) => budget(*budget_tokens),
        Some(ThinkingConfig::Adaptive { effort } | ThinkingConfig::Effort { effort, .. })
            if form == ThinkingForm::Budget =>
        {
            budget(effort_budget(effort))
        }
        Some(ThinkingConfig::Adaptive { effort }) => (
            Some(Thinking::Adaptive {
                display: Some(Display::Summarized),
                block_binding: None,
            }),
            Some(OutputConfig { effort }),
        ),
        Some(ThinkingConfig::Effort { effort, summary }) => {
            let display = match summary {
                Some(ThinkingSummary::Off) => Display::Omitted,
                _ => Display::Summarized,
            };
            (
                Some(Thinking::Adaptive {
                    display: Some(display),
                    block_binding: None,
                }),
                Some(OutputConfig { effort }),
            )
        }
    }
}

/// The transcript as messages: consecutive items of one role share a message.
///
/// So a turn's text, thinking and tool uses form one assistant message, and the
/// tool results that answer them one user message. Also the positions of the
/// last blocks of the first `shared` items and the first `answered` items,
/// none while either has no block.
fn messages(
    items: &[InferenceItem],
    shared: usize,
    answered: usize,
) -> (Vec<Message<'_>>, Option<Position>, Option<Position>) {
    let mut messages: Vec<Message<'_>> = Vec::new();
    let mut shared_end = None;
    let mut answered_end = None;
    for (count, item) in (1..).zip(items) {
        if let Some((role, content)) = item_content(item) {
            append(&mut messages, role, content);
        }
        if count == shared {
            shared_end = last_position(&messages);
        }
        if count == answered {
            answered_end = last_position(&messages);
        }
    }
    (messages, shared_end, answered_end)
}

/// What one item adds to the messages: its role and blocks, or nothing for
/// reasoning this provider cannot send back.
fn item_content(item: &InferenceItem) -> Option<(Role, Vec<Content<'_>>)> {
    let (role, blocks) = match item {
        InferenceItem::UserMessage { content } | InferenceItem::UserSteer { content } => {
            (Role::User, user_content(content))
        }
        InferenceItem::DeveloperContext { text } => (
            Role::User,
            vec![Block::Text {
                text: Cow::Borrowed(text),
            }],
        ),
        InferenceItem::ReasoningUpdate { .. } => return None,
        InferenceItem::AssistantText { text, .. } => (
            Role::Assistant,
            vec![Block::Text {
                text: Cow::Borrowed(text),
            }],
        ),
        InferenceItem::AssistantThinking {
            text,
            signature,
            kept_past_summary,
            ..
        } => {
            // Unsigned thinking and another vendor's signature cannot be sent
            // back; the vendor needs only its own.
            //
            // The vendor's newest models check each replayed thinking block
            // against the history before it. After compaction the latest
            // answer's reasoning follows a summary instead of that history, so
            // reasoning kept past a summary is left out (leaving blocks out at
            // the start of the history is allowed).
            if *kept_past_summary {
                return None;
            }
            let signature = signature.as_deref().and_then(own)?;
            (
                Role::Assistant,
                vec![Block::Thinking {
                    thinking: text,
                    signature,
                }],
            )
        }
        // The vendor's steps are its redacted reasoning, which is left out
        // past a summary as signed reasoning is.
        InferenceItem::Opaque {
            entries,
            kept_past_summary,
            ..
        } => {
            if *kept_past_summary {
                return None;
            }
            let blocks: Vec<_> = entries
                .iter()
                .filter(|entry| entry.owner() == SIGNATURE_TAG)
                .map(|entry| Block::Recorded(entry.value()))
                .collect();
            (Role::Assistant, blocks)
        }
        InferenceItem::ToolUse {
            tool_use_id,
            tool_name,
            input,
            ..
        } => {
            let input = match input {
                serde_json::Value::Null => {
                    Cow::Owned(serde_json::Value::Object(Default::default()))
                }
                input => Cow::Borrowed(input),
            };
            (
                Role::Assistant,
                vec![Block::ToolUse {
                    id: messages::tool_use_id(tool_use_id),
                    name: tool_name,
                    input,
                }],
            )
        }
        InferenceItem::ToolResult {
            tool_use_id,
            output,
            is_error,
        } => (
            Role::User,
            vec![Block::ToolResult {
                tool_use_id: messages::tool_use_id(tool_use_id),
                content: tool_result_content(output),
                is_error: *is_error,
            }],
        ),
    };
    let content = blocks.into_iter().map(Content::from).collect();
    Some((role, content))
}

fn append<'a>(messages: &mut Vec<Message<'a>>, role: Role, mut content: Vec<Content<'a>>) {
    if content.is_empty() {
        return;
    }
    match messages.last_mut() {
        Some(last) if last.role == role => last.content.append(&mut content),
        _ => messages.push(Message { role, content }),
    }
}

/// A signature this provider received, without its tag.
fn own(tagged: &str) -> Option<&str> {
    tagged.strip_prefix(SIGNATURE_TAG)
}

/// A message's content: text as text, images and PDFs inline, and an image
/// by URL as a text that names it. The API has no video or audio block, and
/// replay gives the model neither (`RequestLimits::anthropic_messages`), so
/// one becomes a placeholder.
fn user_content(content: &[UserPart]) -> Vec<Block<'_>> {
    content
        .iter()
        .map(|part| match part {
            UserPart::Text(text) => Block::Text {
                text: Cow::Borrowed(text),
            },
            UserPart::Video(medium) => Block::Text {
                text: Cow::Owned(medium.unsent_text(ModelMediaKind::Video)),
            },
            UserPart::Audio(bytes) => Block::Text {
                text: Cow::Owned(bytes.unsent_text()),
            },
            UserPart::Image(Medium::Bytes(bytes)) => Block::Image {
                source: Base64::from(bytes),
            },
            UserPart::Image(Medium::Url(url)) => Block::Text {
                text: Cow::Owned(format!("[image:{url}]")),
            },
            UserPart::Document { bytes, file_name } => Block::Document {
                source: Base64::from(bytes),
                title: file_name,
            },
        })
        .collect()
}

/// A tool result's content: text, images and documents
/// (`crates/provider-common/src/contract.rs`).
///
/// A video or a recording becomes a placeholder that names its type.
fn tool_result_content(output: &[ResultPart]) -> Vec<ResultBlock<'_>> {
    output
        .iter()
        .map(|part| match part {
            ResultPart::Text(text) => ResultBlock::Text {
                text: Cow::Borrowed(text),
            },
            ResultPart::Video(bytes) | ResultPart::Audio(bytes) => ResultBlock::Text {
                text: Cow::Owned(bytes.unsent_text()),
            },
            ResultPart::Image(bytes) => ResultBlock::Image {
                source: Base64::from(bytes),
            },
            ResultPart::Document { bytes, file_name } => ResultBlock::Document {
                source: Base64::from(bytes),
                title: file_name,
            },
        })
        .collect()
}
