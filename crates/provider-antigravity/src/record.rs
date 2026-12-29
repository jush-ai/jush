//! `agy`'s own steps kept on Jush's transcript blocks (`antigravity:` entries),
//! and the protobuf helpers that read, write, strip, restore and adjust them.
//!
//! Each live `agy` process reads newly written rows of its `steps` table after
//! every successful run (`Next::Called` or `Next::Answered`) and attaches them
//! to the blocks that produced them (`Recorder`). When a later process opens
//! the conversation, `history.rs` writes those steps back verbatim—never
//! rewriting `cascade_id` or `trajectory_id` inside `step_payload`, because
//! those IDs appear inside truncated tool-output previews (`140.2.1`) and
//! image upload paths (`19.9.5`) that `agy` sends verbatim to Google.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use jush_provider_common::{
    EntriesOf, InferenceItem, InferenceRequest, Medium, OutputBlocks, ProviderEvent, ResultPart,
    UserPart,
};
use jush_provider_subscription_cli::SqliteValue;
use jush_shared_types::{BlobRef, Entry, SearchSource};
use serde::{Deserialize, Serialize};

use crate::{RECORD_OWNER, tools};

/// Step types (`CortexStepType`) as `agy` writes them into `steps`.
pub(crate) const USER_INPUT: u64 = 14;
pub(crate) const PLANNER_RESPONSE: u64 = 15;
/// The step a turn ends with when a model call failed (`failure.rs`).
pub(crate) const ERROR_STEP: u64 = 17;
pub(crate) const CHECKPOINT: u64 = 23;
pub(crate) const SEARCH_WEB: u64 = 33;
pub(crate) const SYSTEM_MESSAGE: u64 = 101;
pub(crate) const GENERIC: u64 = 132;

/// Protobuf `Any.type_url` suffix of `agy`'s `search_web` structured result
/// stored in a `GENERIC` step's `140.2.6` field (`agy` 1.6.1, measured).
const SEARCH_WEB_TYPE_URL_SUFFIX: &str = "/exa.cortex.core.tools.SearchWeb";

/// Step statuses (`CortexStepStatus`) in `agy` 1.5.26.
pub(crate) const RUNNING: u64 = 2;
pub(crate) const DONE: u64 = 3;
const INVALID: u64 = 4;
const CLEARED: u64 = 5;
const CANCELED: u64 = 6;
pub(crate) const ERROR_STATUS: u64 = 7;
const INTERRUPTED: u64 = 12;

/// `CortexComponentSource::CORTEX_COMPONENT_SOURCE_CUSTOMIZATION` (field
/// `5.38`, `CortexStepMetadata.tool_source`), which `agy` 1.5.26 sets on MCP
/// tool steps.
pub(crate) const TOOL_SOURCE_CUSTOMIZATION: u64 = 3;

/// Whether `status` is a terminal `CortexStepStatus` (`DONE`, `INVALID`,
/// `CLEARED`, `CANCELED`, `ERROR`, or `INTERRUPTED`). Non-terminal statuses
/// (`UNSPECIFIED`, `PENDING`, `RUNNING`, `GENERATING`, `WAITING`, `QUEUED`)
/// are re-queried until they finish.
pub(crate) fn is_terminal(status: u64) -> bool {
    matches!(
        status,
        DONE | INVALID | CLEARED | CANCELED | ERROR_STATUS | INTERRUPTED
    )
}

/// One row read from `agy`'s `steps` table.
#[derive(Debug, Clone)]
pub(crate) struct RawStep {
    pub(crate) idx: u64,
    pub(crate) step_type: u64,
    pub(crate) status: u64,
    pub(crate) payload: Vec<u8>,
}

/// One entry of `agy`'s own record stored on a Jush block under `RECORD_OWNER`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum StoredEntry {
    /// One finished row of `agy`'s `steps` table, verbatim except for image
    /// bytes stripped into block blob references.
    Step {
        step_type: u64,
        status: u64,
        payload: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        media: Vec<MediaRef>,
    },
    /// Links a Jush `ToolCall` block to Google's call id inside the preceding
    /// `PLANNER_RESPONSE` step, recorded while the tool is still executing.
    CallLink { agy_call_id: String },
    /// Marks a block whose content was folded into the next block's recorded
    /// step (for example a context block sent in the same prompt as a user
    /// message, or text before a tool call in the same response).
    CoveredByNext,
}

/// One image stripped out of a `USER_INPUT` step's `media[].inline_data`
/// (`19.9.2`) into a Jush `BlobRef`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MediaRef {
    /// Zero-based index among `user_input.media[]` (`19.9`) fields.
    pub(crate) index: usize,
    /// `BlobRef` of the stripped `inline_data` bytes.
    pub(crate) blob: String,
}

impl StoredEntry {
    pub(crate) fn into_entry(self) -> Entry {
        Entry::new(RECORD_OWNER, &self).expect("StoredEntry serializes")
    }

    pub(crate) fn from_entry(entry: &Entry) -> Option<Self> {
        if entry.owner() != RECORD_OWNER {
            return None;
        }
        entry.decode().ok()
    }
}

/// Decodes rows returned by `SELECT idx, step_type, status, step_payload FROM steps ...`.
pub(crate) fn decode_rows(rows: Vec<Vec<SqliteValue>>) -> Result<Vec<RawStep>, String> {
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let [idx, step_type, status, payload]: [SqliteValue; 4] = row
            .try_into()
            .map_err(|_| "unexpected column count from steps query".to_owned())?;
        let idx = as_u64(&idx).ok_or_else(|| "invalid steps.idx value".to_owned())?;
        let step_type = as_u64(&step_type).ok_or_else(|| "invalid steps.step_type value".to_owned())?;
        let status = as_u64(&status).ok_or_else(|| "invalid steps.status value".to_owned())?;
        let payload = decode_blob(payload)?;
        out.push(RawStep {
            idx,
            step_type,
            status,
            payload,
        });
    }
    Ok(out)
}

/// Decodes rows returned by `SELECT step_type, step_payload FROM steps ...`.
pub(crate) fn decode_step_payloads(rows: Vec<Vec<SqliteValue>>) -> Result<Vec<(u64, Vec<u8>)>, String> {
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let [step_type, payload]: [SqliteValue; 2] = row
            .try_into()
            .map_err(|_| "unexpected column count from step_payload query".to_owned())?;
        let step_type = as_u64(&step_type).ok_or_else(|| "invalid steps.step_type value".to_owned())?;
        let payload = decode_blob(payload)?;
        out.push((step_type, payload));
    }
    Ok(out)
}

/// Decodes the row returned by `SELECT step_type, step_payload FROM steps ORDER BY idx DESC LIMIT 1`.
pub(crate) fn decode_last_step(rows: Vec<Vec<SqliteValue>>) -> Result<Option<(u64, Vec<u8>)>, String> {
    Ok(decode_step_payloads(rows)?.into_iter().next())
}

fn decode_blob(value: SqliteValue) -> Result<Vec<u8>, String> {
    match value {
        SqliteValue::Blob(encoded) => STANDARD
            .decode(encoded.as_bytes())
            .map_err(|error| format!("invalid base64 step_payload: {error}")),
        SqliteValue::Null => Ok(Vec::new()),
        _ => Err("unexpected type for steps.step_payload".to_owned()),
    }
}

fn as_u64(value: &SqliteValue) -> Option<u64> {
    match value {
        SqliteValue::Integer(number) => u64::try_from(*number).ok(),
        _ => None,
    }
}

/// Maps every `BlobRef` present in `items` (both user messages and tool
/// results) to its raw bytes.
pub(crate) fn media_map(items: &[InferenceItem]) -> HashMap<String, &[u8]> {
    let mut map = HashMap::new();
    for item in items {
        collect_item_media(item, &mut map);
    }
    map
}

fn collect_item_media<'a>(item: &'a InferenceItem, map: &mut HashMap<String, &'a [u8]>) {
    match item {
        InferenceItem::UserMessage { content } | InferenceItem::UserSteer { content } => {
            for part in content {
                if let UserPart::Image(Medium::Bytes(bytes))
                | UserPart::Video(Medium::Bytes(bytes))
                | UserPart::Audio(bytes)
                | UserPart::Document { bytes, .. } = part
                {
                    let raw: &[u8] = bytes.data.as_ref();
                    map.insert(BlobRef::of(raw).as_str().to_owned(), raw);
                }
            }
        }
        InferenceItem::ToolResult { output, .. } => {
            for part in output {
                if let ResultPart::Image(bytes)
                | ResultPart::Video(bytes)
                | ResultPart::Audio(bytes)
                | ResultPart::Document { bytes, .. } = part
                {
                    let raw: &[u8] = bytes.data.as_ref();
                    map.insert(BlobRef::of(raw).as_str().to_owned(), raw);
                }
            }
        }
        _ => {}
    }
}

/// What a queued `session/prompt` sent to `agy`, so the resulting `USER_INPUT`
/// step attaches to its exact block even if `agy` commits a mailbox prompt on
/// a later run of the same turn.
enum PromptTarget {
    /// Item indices of the user/steer messages sent together in one prompt.
    Users(Vec<usize>),
    /// Jush `tool_use_id` of a tool call whose result carried images alone.
    ToolImages(String),
    /// Jush's own request to go on, which no block holds.
    GoOn,
}

/// Tracks a live `agy` process's step cursor, output blocks, pending prompts,
/// and MCP tool call linkage so each finished `steps` row is attached to its
/// transcript block.
pub(crate) struct Recorder {
    /// Lowest `idx` never read yet; starts at the loaded database's step count.
    high_water: u64,
    /// `idx` of steps seen in a non-terminal status that must be re-queried
    /// until they finish.
    unfinished: BTreeSet<u64>,
    /// `idx` of steps already emitted onto Jush blocks.
    emitted: HashSet<u64>,
    /// `agy` Google call id -> Jush `tool_use_id` for MCP calls started by
    /// this process.
    mcp_calls: HashMap<String, String>,
    /// Remaining call ids declared by the latest recorded `PLANNER_RESPONSE`
    /// that have not yet been paired with a yielded Jush `ToolCall`.
    response_calls: VecDeque<String>,
    /// Output block positions written by the current run's yielded events.
    output: OutputBlocks,
    /// Prompts sent to `agy` whose `USER_INPUT` step has not yet been read.
    pending_prompts: VecDeque<PromptTarget>,
    /// Target block of the most recently attributed `USER_INPUT` step, so an
    /// immediately following `101` restart notice attaches beside it.
    last_user_target: Option<EntriesOf>,
    /// Set after any failed database read on this process so later runs never
    /// misattribute earlier runs' unread rows to the wrong blocks.
    broken: bool,
}

impl Recorder {
    pub(crate) fn new(loaded_steps: u64) -> Self {
        Self {
            high_water: loaded_steps,
            unfinished: BTreeSet::new(),
            emitted: HashSet::new(),
            mcp_calls: HashMap::new(),
            response_calls: VecDeque::new(),
            output: OutputBlocks::default(),
            pending_prompts: VecDeque::new(),
            last_user_target: None,
            broken: false,
        }
    }

    /// Whether recording was disabled after a failed read on this process.
    pub(crate) fn is_broken(&self) -> bool {
        self.broken
    }

    /// Disables further recording for this process after a failed read.
    pub(crate) fn disable(&mut self) {
        self.broken = true;
    }

    /// Resets per-run output tracking and enqueues any prompt sent to `agy`
    /// when a run begins on this process.
    pub(crate) fn begin_run(
        &mut self,
        turn_id: &str,
        prompt_users: Vec<usize>,
        delivered_call: Option<String>,
        prompt_had_result_images: bool,
    ) {
        self.output.begin_run(turn_id);
        if !prompt_users.is_empty() {
            self.pending_prompts.push_back(PromptTarget::Users(prompt_users));
        } else if prompt_had_result_images
            && let Some(tool_use_id) = delivered_call
        {
            self.pending_prompts
                .push_back(PromptTarget::ToolImages(tool_use_id));
        } else if delivered_call.is_none() {
            self.pending_prompts.push_back(PromptTarget::GoOn);
        }
    }

    /// Mirrors the agent's block creation for each output event the run yields.
    pub(crate) fn observe(&mut self, event: &ProviderEvent) {
        self.output.observe(event);
    }

    /// Lowest `idx` to query from `steps` at the end of a run.
    pub(crate) fn query_from(&self) -> u64 {
        self.unfinished
            .first()
            .copied()
            .map_or(self.high_water, |first| first.min(self.high_water))
    }

    /// Attributes newly queried `steps` rows from a successful run (`Next::Called`
    /// or `Next::Answered`) to their transcript blocks.
    pub(crate) fn collect(
        &mut self,
        rows: Vec<RawStep>,
        request: &InferenceRequest,
        called_tool_use_id: Option<&str>,
    ) -> Vec<ProviderEvent> {
        let last_output = self.output.last();
        let mut by_target: Vec<(EntriesOf, Vec<Entry>)> = Vec::new();
        let mut push = |target: EntriesOf, entry: Entry| {
            if let Some((_, list)) = by_target.iter_mut().find(|(of, _)| *of == target) {
                list.push(entry);
            } else {
                by_target.push((target, vec![entry]));
            }
        };

        let mut attributed_output_step = false;
        let mut running_call_id: Option<String> = None;

        for step in rows {
            self.high_water = self.high_water.max(step.idx + 1);
            if self.emitted.contains(&step.idx) {
                continue;
            }
            if !is_terminal(step.status) {
                self.unfinished.insert(step.idx);
                if step.status == RUNNING
                    && running_call_id.is_none()
                    && step_tool_name(&step.payload).as_deref().is_some_and(tools::is_server_tool)
                    && let Some(call_id) = step_call_id(&step.payload)
                    && !self.mcp_calls.contains_key(&call_id)
                {
                    running_call_id = Some(call_id);
                }
                continue;
            }
            self.unfinished.remove(&step.idx);
            match step.step_type {
                USER_INPUT => {
                    let Some(prompt_target) = self.pending_prompts.pop_front() else {
                        continue;
                    };
                    let (target, earlier, media_items): (EntriesOf, Vec<usize>, Vec<usize>) =
                        match prompt_target {
                            PromptTarget::Users(indices) => {
                                let Some((&last_user, earlier)) = indices.split_last() else {
                                    continue;
                                };
                                (EntriesOf::Item(last_user), earlier.to_vec(), indices)
                            }
                            PromptTarget::ToolImages(tool_use_id) => {
                                let Some(item_idx) = tool_block_item(request, &tool_use_id) else {
                                    continue;
                                };
                                let media_indices = tool_result_items(request, &tool_use_id);
                                (EntriesOf::Item(item_idx), Vec::new(), media_indices)
                            }
                            PromptTarget::GoOn => {
                                self.last_user_target = None;
                                self.emitted.insert(step.idx);
                                continue;
                            }
                        };
                    let (stripped, refs) = if has_user_media(&step.payload) {
                        let mut media = HashMap::new();
                        for idx in &media_items {
                            if let Some(item) = request.items.get(*idx) {
                                collect_item_media(item, &mut media);
                            }
                        }
                        strip_user_media(&step.payload, &media)
                    } else {
                        (step.payload, Vec::new())
                    };
                    let entry = StoredEntry::Step {
                        step_type: step.step_type,
                        status: step.status,
                        payload: STANDARD.encode(&stripped),
                        media: refs,
                    }
                    .into_entry();
                    for item_idx in earlier {
                        push(
                            EntriesOf::Item(item_idx),
                            StoredEntry::CoveredByNext.into_entry(),
                        );
                    }
                    push(target, entry);
                    self.last_user_target = Some(target);
                    self.emitted.insert(step.idx);
                }
                SYSTEM_MESSAGE => {
                    if let Some(target) = self.last_user_target {
                        let entry = StoredEntry::Step {
                            step_type: step.step_type,
                            status: step.status,
                            payload: STANDARD.encode(&step.payload),
                            media: Vec::new(),
                        }
                        .into_entry();
                        push(target, entry);
                        self.emitted.insert(step.idx);
                    }
                }
                PLANNER_RESPONSE => {
                    let calls: Vec<String> = planner_tool_calls(&step.payload)
                        .into_iter()
                        .filter(|(_, tc)| {
                            tool_call_name(tc).as_deref().is_some_and(tools::is_server_tool)
                        })
                        .map(|(id, _)| id)
                        .collect();
                    if !calls.is_empty() {
                        self.response_calls.clear();
                        self.response_calls.extend(calls);
                    }
                    if let Some(last) = last_output {
                        let entry = StoredEntry::Step {
                            step_type: step.step_type,
                            status: step.status,
                            payload: STANDARD.encode(&step.payload),
                            media: Vec::new(),
                        }
                        .into_entry();
                        push(EntriesOf::Output(last), entry);
                        attributed_output_step = true;
                        self.emitted.insert(step.idx);
                    }
                }
                ERROR_STEP | CHECKPOINT => {
                    // Errors and agy's own checkpoints are never persisted.
                }
                _ => {
                    // Tool steps (`GENERIC = 132`, `LIST_RESOURCES = 51`,
                    // `READ_RESOURCE = 52`, and any future built-in tool step)
                    // carry `metadata.tool_call.id` in field `5.4.1`.
                    let Some(agy_id) = step_call_id(&step.payload) else {
                        continue;
                    };
                    let entry = StoredEntry::Step {
                        step_type: step.step_type,
                        status: step.status,
                        payload: STANDARD.encode(&step.payload),
                        media: Vec::new(),
                    }
                    .into_entry();
                    let mcp_target = self
                        .mcp_calls
                        .get(&agy_id)
                        .and_then(|jush_id| tool_block_item(request, jush_id));
                    if let Some(item_idx) = mcp_target {
                        push(EntriesOf::Item(item_idx), entry);
                        self.emitted.insert(step.idx);
                    } else if let Some(last) = last_output {
                        push(EntriesOf::Output(last), entry);
                        attributed_output_step = true;
                        self.emitted.insert(step.idx);
                    }
                }
            }
        }

        // Mark earlier output blocks of this run as covered when a recorded
        // response/internal step was attached to the run's last output block.
        if attributed_output_step && let Some(last) = last_output {
            for earlier in 0..last {
                push(
                    EntriesOf::Output(earlier),
                    StoredEntry::CoveredByNext.into_entry(),
                );
            }
        }

        // Link the yielded MCP ToolCall to Google's call id so a subsequent
        // finished tool step—or a crash recovery synthesizer—matches it.
        if let Some(jush_id) = called_tool_use_id
            && let Some(last) = last_output
        {
            let agy_call_id = match running_call_id {
                Some(id) => {
                    if let Some(pos) = self.response_calls.iter().position(|queued| queued == &id) {
                        self.response_calls.remove(pos);
                    }
                    Some(id)
                }
                None => self.response_calls.pop_front(),
            };
            if let Some(agy_call_id) = agy_call_id {
                self.mcp_calls
                    .insert(agy_call_id.clone(), jush_id.to_owned());
                push(
                    EntriesOf::Output(last),
                    StoredEntry::CallLink { agy_call_id }.into_entry(),
                );
            }
        }

        by_target
            .into_iter()
            .map(|(of, entries)| ProviderEvent::Entries { of, entries })
            .collect()
    }
}

/// First item index of the `ToolCall` block for `tool_use_id` in `request`.
pub(crate) fn tool_block_item(request: &InferenceRequest, tool_use_id: &str) -> Option<usize> {
    request.items.iter().position(|item| match item {
        InferenceItem::ToolUse {
            tool_use_id: id, ..
        }
        | InferenceItem::ToolResult {
            tool_use_id: id, ..
        } => id == tool_use_id,
        _ => false,
    })
}

/// All item indices carrying results for `tool_use_id` in `request`.
fn tool_result_items(request: &InferenceRequest, tool_use_id: &str) -> Vec<usize> {
    request
        .items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| match item {
            InferenceItem::ToolResult {
                tool_use_id: id, ..
            } if id == tool_use_id => Some(index),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Protobuf reading, writing, and wire-exact surgical editing
// ---------------------------------------------------------------------------

/// A field of a protobuf message as read: a varint's value or a
/// length-delimited field's bytes (`failure.rs`).
pub(crate) enum Field<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
}

/// The fields of the protobuf message `message` numbered `number`, in order.
/// A message that breaks off gives the fields before the break.
pub(crate) fn fields(message: &[u8], number: u64) -> Vec<Field<'_>> {
    let mut found = Vec::new();
    let mut rest = message;
    while let Some(key) = read_varint(&mut rest) {
        let value = match key & 7 {
            0 => match read_varint(&mut rest) {
                Some(value) => Field::Varint(value),
                None => break,
            },
            1 | 5 => {
                let width = if key & 7 == 1 { 8 } else { 4 };
                let Some(tail) = rest.get(width..) else { break };
                rest = tail;
                continue;
            }
            2 => {
                let Some(length) =
                    read_varint(&mut rest).and_then(|length| usize::try_from(length).ok())
                else {
                    break;
                };
                let Some(bytes) = rest.get(..length) else { break };
                rest = &rest[length..];
                Field::Bytes(bytes)
            }
            _ => break,
        };
        if key >> 3 == number {
            found.push(value);
        }
    }
    found
}

/// A protobuf message being written, field by field (`history.rs`).
#[derive(Default)]
pub(crate) struct Message(pub(crate) Vec<u8>);

impl Message {
    fn key(&mut self, field: u64, wire: u64) {
        write_varint(&mut self.0, (field << 3) | wire);
    }

    pub(crate) fn varint(mut self, field: u64, value: u64) -> Self {
        self.key(field, 0);
        write_varint(&mut self.0, value);
        self
    }

    pub(crate) fn bytes(mut self, field: u64, bytes: &[u8]) -> Self {
        self.key(field, 2);
        write_varint(&mut self.0, bytes.len() as u64);
        self.0.extend_from_slice(bytes);
        self
    }

    pub(crate) fn text(self, field: u64, text: &str) -> Self {
        self.bytes(field, text.as_bytes())
    }

    pub(crate) fn message(self, field: u64, message: Message) -> Self {
        self.bytes(field, &message.0)
    }
}

#[derive(Debug, Clone)]
enum WireValue<'a> {
    Varint(u64),
    Fixed64(&'a [u8]),
    Bytes(&'a [u8]),
    Fixed32(&'a [u8]),
}

#[derive(Debug, Clone)]
struct WireField<'a> {
    number: u64,
    value: WireValue<'a>,
}

fn parse_wire(mut rest: &[u8]) -> Option<Vec<WireField<'_>>> {
    let mut fields = Vec::new();
    while !rest.is_empty() {
        let key = read_varint(&mut rest)?;
        let number = key >> 3;
        let value = match key & 7 {
            0 => WireValue::Varint(read_varint(&mut rest)?),
            1 => {
                let bytes = rest.get(..8)?;
                rest = &rest[8..];
                WireValue::Fixed64(bytes)
            }
            2 => {
                let len = usize::try_from(read_varint(&mut rest)?).ok()?;
                let bytes = rest.get(..len)?;
                rest = &rest[len..];
                WireValue::Bytes(bytes)
            }
            5 => {
                let bytes = rest.get(..4)?;
                rest = &rest[4..];
                WireValue::Fixed32(bytes)
            }
            _ => return None,
        };
        fields.push(WireField { number, value });
    }
    Some(fields)
}

fn encode_wire(fields: &[WireField<'_>]) -> Vec<u8> {
    let mut out = Vec::new();
    for field in fields {
        match field.value {
            WireValue::Varint(value) => {
                write_varint(&mut out, field.number << 3);
                write_varint(&mut out, value);
            }
            WireValue::Fixed64(bytes) => {
                write_varint(&mut out, (field.number << 3) | 1);
                out.extend_from_slice(bytes);
            }
            WireValue::Bytes(bytes) => {
                write_varint(&mut out, (field.number << 3) | 2);
                write_varint(&mut out, bytes.len() as u64);
                out.extend_from_slice(bytes);
            }
            WireValue::Fixed32(bytes) => {
                write_varint(&mut out, (field.number << 3) | 5);
                out.extend_from_slice(bytes);
            }
        }
    }
    out
}

fn read_varint(rest: &mut &[u8]) -> Option<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let (&byte, tail) = rest.split_first()?;
        *rest = tail;
        value |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Some(value);
        }
    }
    None
}

fn write_varint(into: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            into.push(byte);
            return;
        }
        into.push(byte | 0x80);
    }
}

/// All `ChatToolCall` raw protobuf messages inside a `PLANNER_RESPONSE`
/// step's `20.7` repeated field, in order, regardless of whether an `id` is
/// present.
pub(crate) fn planner_raw_tool_calls(step_payload: &[u8]) -> Vec<&[u8]> {
    let Some(fields) = parse_wire(step_payload) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for field in fields {
        if field.number == 20
            && let WireValue::Bytes(planner) = field.value
            && let Some(p_fields) = parse_wire(planner)
        {
            for pf in p_fields {
                if pf.number == 7
                    && let WireValue::Bytes(tc) = pf.value
                {
                    out.push(tc);
                }
            }
        }
    }
    out
}

/// All `ChatToolCall` raw protobuf messages (and their ids) inside a
/// `PLANNER_RESPONSE` step's `20.7` repeated field, in order.
pub(crate) fn planner_tool_calls(step_payload: &[u8]) -> Vec<(String, Vec<u8>)> {
    planner_raw_tool_calls(step_payload)
        .into_iter()
        .filter_map(|tc| tool_call_id(tc).map(|id| (id, tc.to_owned())))
        .collect()
}

/// Whether a `PLANNER_RESPONSE` step carries non-empty assistant text in
/// `20.1` (`response`) or `20.8` (`modified_response`).
pub(crate) fn planner_has_text(step_payload: &[u8]) -> bool {
    let Some(fields) = parse_wire(step_payload) else {
        return false;
    };
    fields.into_iter().any(|field| {
        field.number == 20
            && matches!(field.value, WireValue::Bytes(planner) if parse_wire(planner).is_some_and(|p_fields| {
                p_fields.into_iter().any(|pf| {
                    matches!(pf.number, 1 | 8)
                        && matches!(pf.value, WireValue::Bytes(bytes) if !bytes.is_empty())
                })
            }))
    })
}

/// The `metadata.tool_call` (`5.4`) raw protobuf message of a tool step.
fn step_tool_call(step_payload: &[u8]) -> Option<&[u8]> {
    for field in parse_wire(step_payload)? {
        if field.number == 5
            && let WireValue::Bytes(meta) = field.value
        {
            for mf in parse_wire(meta)? {
                if mf.number == 4
                    && let WireValue::Bytes(tc) = mf.value
                {
                    return Some(tc);
                }
            }
        }
    }
    None
}

/// The `metadata.tool_call.id` (`5.4.1`) of any tool step (`GENERIC = 132`,
/// `LIST_RESOURCES = 51`, `READ_RESOURCE = 52`, etc.).
pub(crate) fn step_call_id(step_payload: &[u8]) -> Option<String> {
    tool_call_id(step_tool_call(step_payload)?)
}

/// The `metadata.tool_call.name` (`5.4.2`) of any tool step.
pub(crate) fn step_tool_name(step_payload: &[u8]) -> Option<String> {
    tool_call_name(step_tool_call(step_payload)?)
}

/// The `id` (field `1`) of a `ChatToolCall` protobuf message.
pub(crate) fn tool_call_id(tc: &[u8]) -> Option<String> {
    string_field(tc, 1)
}

/// The `name` (field `2`) of a `ChatToolCall` protobuf message.
pub(crate) fn tool_call_name(tc: &[u8]) -> Option<String> {
    string_field(tc, 2)
}

/// Formats a `search_web` query with its optional `domain` restriction.
pub(crate) fn format_search_query(query: Option<&str>, domain: Option<&str>) -> Option<String> {
    let query = query.map(str::trim).filter(|text| !text.is_empty());
    let domain = domain.map(str::trim).filter(|text| !text.is_empty());
    match (query, domain) {
        (Some(query), Some(domain)) => {
            if query.to_ascii_lowercase().contains("site:") {
                Some(query.to_owned())
            } else {
                Some(format!("site:{domain} {query}"))
            }
        }
        (Some(query), None) => Some(query.to_owned()),
        (None, Some(domain)) => Some(format!("site:{domain}")),
        (None, None) => None,
    }
}

/// Extracts the formatted query and deduplicated sources from a finished
/// `search_web` step (`GENERIC = 132` field `140.2.6`, or `SEARCH_WEB = 33`
/// field `42`).
pub(crate) fn search_web_sources(
    step_type: u64,
    step_payload: &[u8],
) -> (Option<String>, Vec<SearchSource>) {
    let Some(fields) = parse_wire(step_payload) else {
        return (None, Vec::new());
    };
    if step_type == SEARCH_WEB {
        for field in fields {
            if field.number == 42
                && let WireValue::Bytes(search) = field.value
            {
                return decode_search_web_message(search, 1, 3, 2);
            }
        }
        return (None, Vec::new());
    }
    for field in fields {
        if field.number == 140
            && let WireValue::Bytes(generic) = field.value
            && let Some(g_fields) = parse_wire(generic)
        {
            for gf in g_fields {
                if gf.number == 2
                    && let WireValue::Bytes(result) = gf.value
                    && let Some(r_fields) = parse_wire(result)
                {
                    for rf in r_fields {
                        if rf.number == 6
                            && let WireValue::Bytes(any) = rf.value
                            && string_field(any, 1)
                                .as_deref()
                                .is_some_and(|url| url.ends_with(SEARCH_WEB_TYPE_URL_SUFFIX))
                            && let Some(value) = bytes_field(any, 2)
                        {
                            return decode_search_web_message(value, 1, 2, 3);
                        }
                    }
                }
            }
        }
    }
    (None, Vec::new())
}

/// Decodes a `SearchWeb` (`140.2.6.2`) or `CortexStepSearchWeb` (`42`)
/// message into its formatted query and deduplicated `KnowledgeBaseItem`
/// sources (`url` field `3`, `title` field `4`).
fn decode_search_web_message(
    bytes: &[u8],
    query_field: u64,
    domain_field: u64,
    documents_field: u64,
) -> (Option<String>, Vec<SearchSource>) {
    let Some(fields) = parse_wire(bytes) else {
        return (None, Vec::new());
    };
    let mut query: Option<String> = None;
    let mut domain: Option<String> = None;
    let mut seen = HashSet::new();
    let mut sources = Vec::new();
    for field in fields {
        let WireValue::Bytes(raw) = field.value else {
            continue;
        };
        if field.number == query_field {
            if let Ok(text) = std::str::from_utf8(raw) {
                query = Some(text.to_owned());
            }
        } else if field.number == domain_field {
            if let Ok(text) = std::str::from_utf8(raw) {
                domain = Some(text.to_owned());
            }
        } else if field.number == documents_field
            && let Some(url) = string_field(raw, 3)
        {
            let url = url.trim().to_owned();
            if (url.starts_with("http://") || url.starts_with("https://"))
                && seen.insert(url.clone())
            {
                let title = string_field(raw, 4)
                    .map(|text| text.trim().to_owned())
                    .filter(|text| !text.is_empty());
                sources.push(SearchSource { url, title });
            }
        }
    }
    (format_search_query(query.as_deref(), domain.as_deref()), sources)
}

fn string_field(message: &[u8], number: u64) -> Option<String> {
    let bytes = bytes_field(message, number)?;
    String::from_utf8(bytes.to_owned()).ok()
}

fn bytes_field(message: &[u8], number: u64) -> Option<&[u8]> {
    for field in parse_wire(message)? {
        if field.number == number
            && let WireValue::Bytes(bytes) = field.value
        {
            return Some(bytes);
        }
    }
    None
}

/// Whether a `USER_INPUT` step contains any `user_input.media[]` (`19.9`) field.
fn has_user_media(step_payload: &[u8]) -> bool {
    let Some(fields) = parse_wire(step_payload) else {
        return false;
    };
    fields.into_iter().any(|field| {
        field.number == 19
            && matches!(field.value, WireValue::Bytes(u19) if parse_wire(u19)
                .is_some_and(|u_fields| u_fields.iter().any(|uf| uf.number == 9)))
    })
}

/// Strips `user_input.media[].inline_data` (`19.9.2`) matching any `BlobRef`
/// in `media` into empty bytes in place, returning the stripped payload and
/// the list of `MediaRef`s needed for bit-exact restoration.
pub(crate) fn strip_user_media(
    step_payload: &[u8],
    media: &HashMap<String, &[u8]>,
) -> (Vec<u8>, Vec<MediaRef>) {
    if media.is_empty() {
        return (step_payload.to_owned(), Vec::new());
    }
    let Some(fields) = parse_wire(step_payload) else {
        return (step_payload.to_owned(), Vec::new());
    };
    let mut refs = Vec::new();
    let mut rewritten_u19: Vec<Vec<u8>> = Vec::new();
    let mut out_fields = Vec::with_capacity(fields.len());
    let mut u19_slot: Vec<Option<usize>> = Vec::with_capacity(fields.len());
    let mut media_index = 0usize;

    for field in &fields {
        if field.number == 19
            && let WireValue::Bytes(u19) = field.value
            && let Some(u_fields) = parse_wire(u19)
        {
            let mut m_bufs: Vec<Vec<u8>> = Vec::new();
            let mut u_slots: Vec<Option<usize>> = Vec::with_capacity(u_fields.len());
            let mut changed = false;
            for uf in &u_fields {
                if uf.number == 9
                    && let WireValue::Bytes(med) = uf.value
                {
                    let idx = media_index;
                    media_index += 1;
                    if let Some(m_fields) = parse_wire(med) {
                        let mut m_changed = false;
                        let new_mf: Vec<WireField<'_>> = m_fields
                            .into_iter()
                            .map(|mut mf| {
                                if mf.number == 2
                                    && let WireValue::Bytes(raw) = mf.value
                                    && !raw.is_empty()
                                {
                                    let blob = BlobRef::of(raw);
                                    if media.contains_key(blob.as_str()) {
                                        refs.push(MediaRef {
                                            index: idx,
                                            blob: blob.as_str().to_owned(),
                                        });
                                        mf.value = WireValue::Bytes(&[]);
                                        m_changed = true;
                                    }
                                }
                                mf
                            })
                            .collect();
                        if m_changed {
                            changed = true;
                            u_slots.push(Some(m_bufs.len()));
                            m_bufs.push(encode_wire(&new_mf));
                            continue;
                        }
                    }
                }
                u_slots.push(None);
            }
            if changed {
                let rebuilt: Vec<WireField<'_>> = u_fields
                    .iter()
                    .zip(u_slots)
                    .map(|(uf, slot)| match slot {
                        Some(pos) => WireField {
                            number: uf.number,
                            value: WireValue::Bytes(&m_bufs[pos]),
                        },
                        None => uf.clone(),
                    })
                    .collect();
                u19_slot.push(Some(rewritten_u19.len()));
                rewritten_u19.push(encode_wire(&rebuilt));
                continue;
            }
        }
        u19_slot.push(None);
    }

    if refs.is_empty() {
        return (step_payload.to_owned(), Vec::new());
    }
    for (field, slot) in fields.iter().zip(u19_slot) {
        match slot {
            Some(pos) => out_fields.push(WireField {
                number: field.number,
                value: WireValue::Bytes(&rewritten_u19[pos]),
            }),
            None => out_fields.push(field.clone()),
        }
    }
    (encode_wire(&out_fields), refs)
}

/// Restores stripped `media[].inline_data` (`19.9.2`) bytes using `refs` and
/// `media`. Returns `None` if any referenced blob is missing or the protobuf
/// cannot be restored cleanly.
pub(crate) fn restore_user_media(
    step_payload: &[u8],
    refs: &[MediaRef],
    media: &HashMap<String, &[u8]>,
) -> Option<Vec<u8>> {
    if refs.is_empty() {
        return Some(step_payload.to_owned());
    }
    let mut by_index: BTreeMap<usize, &[u8]> = BTreeMap::new();
    for reference in refs {
        let bytes = *media.get(&reference.blob)?;
        by_index.insert(reference.index, bytes);
    }
    let fields = parse_wire(step_payload)?;
    let mut rewritten_u19: Vec<Vec<u8>> = Vec::new();
    let mut u19_slot: Vec<Option<usize>> = Vec::with_capacity(fields.len());
    let mut media_index = 0usize;
    let mut restored_count = 0usize;

    for field in &fields {
        if field.number == 19
            && let WireValue::Bytes(u19) = field.value
        {
            let u_fields = parse_wire(u19)?;
            let mut m_bufs: Vec<Vec<u8>> = Vec::new();
            let mut u_slots: Vec<Option<usize>> = Vec::with_capacity(u_fields.len());
            let mut changed = false;
            for uf in &u_fields {
                if uf.number == 9
                    && let WireValue::Bytes(med) = uf.value
                {
                    let idx = media_index;
                    media_index += 1;
                    if let Some(&blob_bytes) = by_index.get(&idx) {
                        let m_fields = parse_wire(med)?;
                        let mut replaced = false;
                        let mut new_mf: Vec<WireField<'_>> = m_fields
                            .into_iter()
                            .map(|mut mf| {
                                if mf.number == 2 && matches!(mf.value, WireValue::Bytes(_)) {
                                    mf.value = WireValue::Bytes(blob_bytes);
                                    replaced = true;
                                }
                                mf
                            })
                            .collect();
                        if !replaced {
                            new_mf.push(WireField {
                                number: 2,
                                value: WireValue::Bytes(blob_bytes),
                            });
                        }
                        restored_count += 1;
                        changed = true;
                        u_slots.push(Some(m_bufs.len()));
                        m_bufs.push(encode_wire(&new_mf));
                        continue;
                    }
                }
                u_slots.push(None);
            }
            if changed {
                let rebuilt: Vec<WireField<'_>> = u_fields
                    .iter()
                    .zip(u_slots)
                    .map(|(uf, slot)| match slot {
                        Some(pos) => WireField {
                            number: uf.number,
                            value: WireValue::Bytes(&m_bufs[pos]),
                        },
                        None => uf.clone(),
                    })
                    .collect();
                u19_slot.push(Some(rewritten_u19.len()));
                rewritten_u19.push(encode_wire(&rebuilt));
                continue;
            }
        }
        u19_slot.push(None);
    }

    if restored_count != by_index.len() {
        return None;
    }
    let out_fields: Vec<WireField<'_>> = fields
        .iter()
        .zip(u19_slot)
        .map(|(field, slot)| match slot {
            Some(pos) => WireField {
                number: field.number,
                value: WireValue::Bytes(&rewritten_u19[pos]),
            },
            None => field.clone(),
        })
        .collect();
    Some(encode_wire(&out_fields))
}

/// Updates `metadata.source_trajectory_step_info.step_index` (`5.20.2`) to
/// `new_idx` if present and different. Returns `payload` unchanged when the
/// index already matches or is absent, leaving all other fields untouched.
pub(crate) fn align_step_index(payload: Vec<u8>, new_idx: u64) -> Vec<u8> {
    let Some(fields) = parse_wire(&payload) else {
        return payload;
    };
    let mut rewritten_meta: Option<(usize, Vec<u8>)> = None;
    for (pos, field) in fields.iter().enumerate() {
        if field.number == 5
            && let WireValue::Bytes(meta) = field.value
            && let Some(m_fields) = parse_wire(meta)
        {
            let mut rewritten_20: Option<(usize, Vec<u8>)> = None;
            for (mpos, mf) in m_fields.iter().enumerate() {
                if mf.number == 20
                    && let WireValue::Bytes(info) = mf.value
                    && let Some(i_fields) = parse_wire(info)
                {
                    let mut changed = false;
                    let new_if: Vec<WireField<'_>> = i_fields
                        .into_iter()
                        .map(|mut inf| {
                            if inf.number == 2
                                && let WireValue::Varint(old) = inf.value
                                && old != new_idx
                            {
                                inf.value = WireValue::Varint(new_idx);
                                changed = true;
                            }
                            inf
                        })
                        .collect();
                    if changed {
                        rewritten_20 = Some((mpos, encode_wire(&new_if)));
                        break;
                    }
                }
            }
            if let Some((mpos, new_20)) = rewritten_20 {
                let new_mf: Vec<WireField<'_>> = m_fields
                    .iter()
                    .enumerate()
                    .map(|(i, mf)| {
                        if i == mpos {
                            WireField {
                                number: mf.number,
                                value: WireValue::Bytes(&new_20),
                            }
                        } else {
                            mf.clone()
                        }
                    })
                    .collect();
                rewritten_meta = Some((pos, encode_wire(&new_mf)));
                break;
            }
        }
    }
    let Some((pos, new_meta)) = rewritten_meta else {
        return payload;
    };
    let out_fields: Vec<WireField<'_>> = fields
        .iter()
        .enumerate()
        .map(|(i, f)| {
            if i == pos {
                WireField {
                    number: f.number,
                    value: WireValue::Bytes(&new_meta),
                }
            } else {
                f.clone()
            }
        })
        .collect();
    encode_wire(&out_fields)
}

