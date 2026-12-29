//! A session's history, written into the database of a session `agy` made
//! (`live.rs`), so that a new process loads the conversation as Jush's
//! transcript holds it.
//!
//! `agy` keeps a session in an SQLite database of its own, one row of `steps`
//! per step, each a protobuf message. A database built by hand loads, but its
//! session runs `agy`'s default agent, so `agy` makes the session, with Jush's
//! agent, and the provider adds the steps:
//!
//! - blocks carrying recorded `antigravity:` entries (`record.rs`) replay
//!   their `agy` steps verbatim (with stripped image bytes restored from the
//!   request's media), preserving timestamps, `<USER_SETTINGS_CHANGE>`,
//!   thinking signatures, truncated previews, error statuses and restart
//!   notices so Google's prompt cache hits across restarts; a request with
//!   web search off leaves out their `search_web` steps, which would
//!   otherwise offer the tool again;
//! - blocks without recorded entries—such as older conversations, turns from
//!   another provider, post-compaction summaries, edited messages, or a tool
//!   result that arrived after a mid-turn crash—are synthesized into `agy`'s
//!   step protobufs.
//!
//! The format is `agy`'s own and undocumented (`agy` 1.5.26).

use std::collections::{HashMap, HashSet};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use jush_provider_common::{InferenceItem, Medium, RequestBlock, ResultPart, UserPart};
use jush_shared_types::{ModelMediaKind, text_tokens};
use rusqlite::{Connection, MAIN_DB};
use serde_json::Value;

use crate::record::{
    self, DONE, ERROR_STATUS, GENERIC, Message, PLANNER_RESPONSE, SEARCH_WEB, SYSTEM_MESSAGE,
    StoredEntry, TOOL_SOURCE_CUSTOMIZATION, USER_INPUT,
};
use crate::{WEB_SEARCH, tools};

/// The bytes of an SQLite header that name its journal: 2 for WAL, which
/// `agy` uses, and 1 for a rollback journal, which an in-memory copy needs.
const JOURNAL_VERSIONS: std::ops::Range<usize> = 18..20;
const WAL: u8 = 2;
const ROLLBACK: u8 = 1;

/// Counts of steps written into a fresh session database, for logging.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct FillStats {
    pub(crate) total: u64,
    pub(crate) recorded: u64,
    pub(crate) synthesized: u64,
}

/// `database`, the one `agy` made for a session, filled with the history of
/// `items[..input]` using recorded `antigravity:` entries on `blocks` when
/// `use_recorded` is true, and synthesized steps for everything else.
pub(crate) fn fill(
    database: &[u8],
    items: &[InferenceItem],
    input: usize,
    blocks: &[RequestBlock],
    use_recorded: bool,
    web_search: bool,
) -> Result<(Bytes, FillStats), String> {
    let (steps, recorded, synthesized) = build_steps(items, input, blocks, use_recorded, web_search);
    let mut image = database.to_vec();
    let wal = image.get(JOURNAL_VERSIONS) == Some(&[WAL, WAL][..]);
    if wal {
        image[JOURNAL_VERSIONS].fill(ROLLBACK);
    }
    let unreadable = |error: rusqlite::Error| format!("Antigravity's session cannot be written: {error}");
    let mut connection = Connection::open_in_memory().map_err(unreadable)?;
    connection
        .deserialize_read_exact(MAIN_DB, image.as_slice(), image.len(), false)
        .map_err(unreadable)?;
    let total = {
        let transaction = connection.transaction().map_err(unreadable)?;
        let first: i64 = transaction
            .query_row("SELECT COALESCE(MAX(idx) + 1, 0) FROM steps", [], |row| row.get(0))
            .map_err(unreadable)?;
        let total = u64::try_from(first).unwrap_or(0) + steps.len() as u64;
        {
            let mut insert = transaction
                .prepare("INSERT INTO steps (idx, step_type, status, step_payload) VALUES (?1, ?2, ?3, ?4)")
                .map_err(unreadable)?;
            for (index, step) in (first..).zip(steps) {
                let payload = if step.from_record {
                    record::align_step_index(step.payload, u64::try_from(index).unwrap_or(0))
                } else {
                    step.payload
                };
                insert
                    .execute(rusqlite::params![index, step.kind as i64, step.status as i64, payload])
                    .map_err(unreadable)?;
            }
        }
        transaction.commit().map_err(unreadable)?;
        total
    };
    let mut filled = connection.serialize(MAIN_DB).map_err(unreadable)?.to_vec();
    if wal && filled.len() >= JOURNAL_VERSIONS.end {
        filled[JOURNAL_VERSIONS].fill(WAL);
    }
    Ok((
        Bytes::from(filled),
        FillStats {
            total,
            recorded,
            synthesized,
        },
    ))
}

/// The estimate of the tokens `agy` counts for the steps of `items`: their
/// words, a token for each 4 bytes, as Jush's estimates count text.
pub(crate) fn tokens(items: &[InferenceItem]) -> u64 {
    items
        .iter()
        .map(|item| match item {
            InferenceItem::UserMessage { content } | InferenceItem::UserSteer { content } => {
                text_tokens(&user_text(content))
            }
            InferenceItem::DeveloperContext { text } => text_tokens(text),
            InferenceItem::ReasoningUpdate { .. } => 0,
            InferenceItem::AssistantText { text, .. } => text_tokens(text),
            InferenceItem::ToolUse { tool_name, input, .. } => {
                text_tokens(tool_name) + text_tokens(&input.to_string())
            }
            InferenceItem::ToolResult { output, .. } => text_tokens(&result_text(output)),
            InferenceItem::AssistantThinking { .. } | InferenceItem::Opaque { .. } => 0,
        })
        .sum()
}

/// One step to insert into `steps`.
struct BuiltStep {
    kind: u64,
    status: u64,
    payload: Vec<u8>,
    from_record: bool,
}

/// What Pass 1 resolved for one `RequestBlock` inside `items[..input]`.
struct ResolvedBlock {
    range: std::ops::Range<usize>,
    steps: Vec<(u64, u64, Vec<u8>)>,
    /// Recorded `USER_INPUT` media steps (tool-result images) retained when a
    /// mixed `search_web` block falls back to synthesis.
    preserved_media_steps: Vec<(u64, u64, Vec<u8>)>,
    call_link: Option<String>,
    covered_by_next: bool,
    is_user: bool,
}

/// Builds the step sequence for `items[..input]` from `blocks`, returning
/// `(steps, recorded_count, synthesized_count)`.
fn build_steps(
    items: &[InferenceItem],
    input: usize,
    blocks: &[RequestBlock],
    use_recorded: bool,
    web_search: bool,
) -> (Vec<BuiltStep>, u64, u64) {
    let history = &items[..input];
    let alone: Vec<RequestBlock>;
    let blocks: &[RequestBlock] = if blocks.is_empty() {
        alone = (0..history.len())
            .map(|index| RequestBlock {
                items: index..index + 1,
                entries: Vec::new(),
                kept_past_summary: false,
                context: None,
            })
            .collect();
        &alone
    } else {
        blocks
    };

    let mut media: Option<HashMap<String, &[u8]>> = None;
    let mut resolved = Vec::new();
    for block in blocks {
        if block.items.start >= input {
            break;
        }
        let end = block.items.end.min(input);
        if block.items.start >= end {
            continue;
        }
        let range = block.items.start..end;
        let slice = &items[range.clone()];
        let is_user = !slice.is_empty()
            && slice.iter().all(|item| {
                matches!(
                    item,
                    InferenceItem::UserMessage { .. }
                        | InferenceItem::UserSteer { .. }
                        | InferenceItem::DeveloperContext { .. }
                )
            });
        let has_tool = slice.iter().any(|item| {
            matches!(
                item,
                InferenceItem::ToolUse { .. } | InferenceItem::ToolResult { .. }
            )
        });

        let mut steps = Vec::new();
        let mut call_link = None;
        let mut covered_by_next = false;
        let mut usable = use_recorded && !block.kept_past_summary;
        if usable {
            let stored_entries: Vec<StoredEntry> = block
                .entries
                .iter()
                .filter_map(StoredEntry::from_entry)
                .collect();
            // Retry and Regenerate retain user, steer and context blocks while
            // entries are append-only; keep only the latest recording
            // generation so earlier attempts do not duplicate user steps.
            let active = if is_user {
                let start = stored_entries
                    .iter()
                    .rposition(|entry| {
                        matches!(
                            entry,
                            StoredEntry::CoveredByNext
                                | StoredEntry::Step {
                                    step_type: USER_INPUT,
                                    ..
                                }
                        )
                    })
                    .unwrap_or(0);
                &stored_entries[start..]
            } else {
                &stored_entries[..]
            };
            for stored in active {
                match stored {
                    StoredEntry::Step {
                        step_type,
                        status,
                        payload,
                        media: refs,
                    } => {
                        let Ok(raw) = STANDARD.decode(payload.as_bytes()) else {
                            usable = false;
                            break;
                        };
                        let restored = if refs.is_empty() {
                            raw
                        } else {
                            let map = media.get_or_insert_with(|| record::media_map(items));
                            let Some(restored) = record::restore_user_media(&raw, refs, map) else {
                                usable = false;
                                break;
                            };
                            restored
                        };
                        steps.push((*step_type, *status, restored));
                    }
                    StoredEntry::CallLink { agy_call_id } => {
                        call_link = Some(agy_call_id.clone());
                    }
                    StoredEntry::CoveredByNext => {
                        covered_by_next = true;
                    }
                }
            }
        }
        let mut preserved_media_steps = Vec::new();
        if usable && !web_search {
            strip_web_searches(
                &mut steps,
                &mut preserved_media_steps,
                &mut call_link,
                &mut covered_by_next,
            );
        }
        // A ToolCall block whose tool was later removed from `request.tools`
        // replays as assistant text instead of ToolUse/ToolResult; drop its
        // tool-linked recorded steps so synthesis writes the text cleanly.
        if !usable || (call_link.is_some() && !has_tool) {
            steps.clear();
            preserved_media_steps.clear();
            call_link = None;
            covered_by_next = false;
        }

        resolved.push(ResolvedBlock {
            range,
            steps,
            preserved_media_steps,
            call_link,
            covered_by_next,
            is_user,
        });
    }

    let mut out = Vec::new();
    let mut recorded_count = 0u64;
    let mut synthesized_count = 0u64;
    let mut synth_response: Option<Response> = None;
    let mut synth_calls: HashMap<&str, (Vec<u8>, &Value)> = HashMap::new();
    let mut recorded_calls: HashMap<String, Vec<u8>> = HashMap::new();
    let mut pending_recorded_calls: Vec<String> = Vec::new();

    for (pos, block) in resolved.iter().enumerate() {
        // Honor `CoveredByNext` only when the target block after any chain of
        // covered blocks actually carries a usable recorded step of the same
        // role (so editing the later block cleanly re-synthesizes both).
        if block.covered_by_next && block.steps.is_empty() && block.call_link.is_none() {
            let expected = if block.is_user {
                USER_INPUT
            } else {
                PLANNER_RESPONSE
            };
            let covered = resolved[pos + 1..]
                .iter()
                .find(|next| !(next.covered_by_next && next.steps.is_empty()))
                .is_some_and(|target| target.steps.iter().any(|(kind, _, _)| *kind == expected));
            if covered {
                continue;
            }
        }

        let block_items = &items[block.range.clone()];
        // If this block carries tool result steps without a PLANNER_RESPONSE
        // of its own and its call's PLANNER_RESPONSE was not replayed (for
        // example an earlier block fell back to synthesis), do not emit an
        // orphan result; let synthesis write the ToolUse/ToolResult pair.
        let orphan_tool_block = !block.steps.is_empty()
            && !block
                .steps
                .iter()
                .any(|(kind, _, _)| *kind == PLANNER_RESPONSE)
            && block.steps.iter().any(|(kind, _, payload)| {
                !matches!(*kind, USER_INPUT | PLANNER_RESPONSE | SYSTEM_MESSAGE)
                    && record::step_call_id(payload)
                        .is_some_and(|agy_id| !recorded_calls.contains_key(&agy_id))
            });
        if !block.steps.is_empty() && !orphan_tool_block {
            end_response(&mut synth_response, &mut out, &mut synthesized_count);
            let mut emitted_tool_ids = Vec::new();
            for (step_pos, (kind, status, payload)) in block.steps.iter().enumerate() {
                if !matches!(*kind, USER_INPUT | PLANNER_RESPONSE | SYSTEM_MESSAGE) {
                    if let Some(agy_id) = record::step_call_id(payload) {
                        if !recorded_calls.contains_key(&agy_id) {
                            continue;
                        }
                        pending_recorded_calls.retain(|id| id != &agy_id);
                        emitted_tool_ids.push(agy_id);
                    }
                } else if matches!(*kind, USER_INPUT | PLANNER_RESPONSE) {
                    flush_unanswered_recorded_calls(
                        &mut pending_recorded_calls,
                        &recorded_calls,
                        &block.steps[step_pos + 1..],
                        &resolved[pos + 1..],
                        items,
                        &mut out,
                        &mut synthesized_count,
                    );
                }
                if *kind == PLANNER_RESPONSE {
                    for (agy_id, tc_bytes) in record::planner_tool_calls(payload) {
                        recorded_calls.insert(agy_id.clone(), tc_bytes);
                        pending_recorded_calls.push(agy_id);
                    }
                }
                out.push(BuiltStep {
                    kind: *kind,
                    status: *status,
                    payload: payload.clone(),
                    from_record: true,
                });
                recorded_count += 1;
            }
            // Mid-turn crash recovery: this block recorded `PLANNER_RESPONSE`
            // and `CallLink`, and now has a `ToolResult`, but `agy` died
            // before writing its finished tool step.
            if let Some(agy_id) = block.call_link.as_deref()
                && !emitted_tool_ids.iter().any(|id| id == agy_id)
                && let Some(tc_bytes) = recorded_calls.get(agy_id)
                && let Some(step) = synthesize_linked_result(block_items, tc_bytes)
            {
                pending_recorded_calls.retain(|id| id != agy_id);
                out.push(step);
                synthesized_count += 1;
            }
            continue;
        }

        // Parallel tool call whose `PLANNER_RESPONSE` lives on an earlier
        // block, linked via `CallLink`, that crashed before its `GENERIC` step
        // was recorded.
        if let Some(agy_id) = block.call_link.as_deref()
            && let Some(tc_bytes) = recorded_calls.get(agy_id)
        {
            end_response(&mut synth_response, &mut out, &mut synthesized_count);
            if let Some(step) = synthesize_linked_result(block_items, tc_bytes) {
                pending_recorded_calls.retain(|id| id != agy_id);
                out.push(step);
                synthesized_count += 1;
            }
            continue;
        }

        // Synthesize blocks without recorded entries.
        for item in block_items {
            match item {
                InferenceItem::UserMessage { content } | InferenceItem::UserSteer { content } => {
                    end_response(&mut synth_response, &mut out, &mut synthesized_count);
                    flush_unanswered_recorded_calls(
                        &mut pending_recorded_calls,
                        &recorded_calls,
                        &[],
                        &resolved[pos + 1..],
                        items,
                        &mut out,
                        &mut synthesized_count,
                    );
                    let text = user_text(content);
                    let input_msg = Message::default()
                        .text(2, &text)
                        .message(3, Message::default().text(1, &text));
                    out.push(BuiltStep {
                        kind: USER_INPUT,
                        status: DONE,
                        payload: step(USER_INPUT, DONE).message(19, input_msg).0,
                        from_record: false,
                    });
                    synthesized_count += 1;
                }
                InferenceItem::AssistantText { text, .. } => {
                    flush_unanswered_recorded_calls(
                        &mut pending_recorded_calls,
                        &recorded_calls,
                        &[],
                        &resolved[pos + 1..],
                        items,
                        &mut out,
                        &mut synthesized_count,
                    );
                    // Calls come after text in a response step, so text after a
                    // call opens a new step.
                    if synth_response
                        .as_ref()
                        .is_some_and(|open| !open.calls.is_empty())
                    {
                        end_response(&mut synth_response, &mut out, &mut synthesized_count);
                    }
                    let open = synth_response.get_or_insert_default();
                    if !open.text.is_empty() {
                        open.text.push('\n');
                    }
                    open.text.push_str(text);
                }
                InferenceItem::ToolUse {
                    tool_use_id,
                    tool_name,
                    input: call_input,
                    ..
                } => {
                    flush_unanswered_recorded_calls(
                        &mut pending_recorded_calls,
                        &recorded_calls,
                        &[],
                        &resolved[pos + 1..],
                        items,
                        &mut out,
                        &mut synthesized_count,
                    );
                    let call = Message::default()
                        .text(1, tool_use_id)
                        .text(2, &tools::agy_name(tool_name))
                        .text(3, &call_input.to_string())
                        .0;
                    synth_calls.insert(tool_use_id, (call.clone(), call_input));
                    synth_response.get_or_insert_default().calls.push(call);
                }
                InferenceItem::ToolResult {
                    tool_use_id,
                    output,
                    is_error,
                } => {
                    end_response(&mut synth_response, &mut out, &mut synthesized_count);
                    // A result whose call is not in the history, as one a summary
                    // cut off from it, has no call to name.
                    let Some((call, call_input)) = synth_calls.get(tool_use_id.as_str()) else {
                        continue;
                    };
                    out.push(synthesize_generic(call, call_input, &result_text(output), *is_error));
                    synthesized_count += 1;
                }
                InferenceItem::DeveloperContext { text } => {
                    end_response(&mut synth_response, &mut out, &mut synthesized_count);
                    flush_unanswered_recorded_calls(
                        &mut pending_recorded_calls,
                        &recorded_calls,
                        &[],
                        &resolved[pos + 1..],
                        items,
                        &mut out,
                        &mut synthesized_count,
                    );
                    let input_msg = Message::default()
                        .text(2, text)
                        .message(3, Message::default().text(1, text));
                    out.push(BuiltStep {
                        kind: USER_INPUT,
                        status: DONE,
                        payload: step(USER_INPUT, DONE).message(19, input_msg).0,
                        from_record: false,
                    });
                    synthesized_count += 1;
                }
                InferenceItem::AssistantThinking { .. }
                | InferenceItem::Opaque { .. }
                | InferenceItem::ReasoningUpdate { .. } => {}
            }
        }
        if !block.preserved_media_steps.is_empty() {
            end_response(&mut synth_response, &mut out, &mut synthesized_count);
            for (kind, status, payload) in &block.preserved_media_steps {
                out.push(BuiltStep {
                    kind: *kind,
                    status: *status,
                    payload: payload.clone(),
                    from_record: true,
                });
                recorded_count += 1;
            }
        }
    }

    end_response(&mut synth_response, &mut out, &mut synthesized_count);
    flush_unanswered_recorded_calls(
        &mut pending_recorded_calls,
        &recorded_calls,
        &[],
        &[],
        items,
        &mut out,
        &mut synthesized_count,
    );
    (out, recorded_count, synthesized_count)
}

/// Whether a `PLANNER_RESPONSE` step calls only `search_web` (even if a call
/// entry omits its id) and carries no assistant text.
fn is_pure_search_planner(payload: &[u8]) -> bool {
    let calls = record::planner_raw_tool_calls(payload);
    !calls.is_empty()
        && calls
            .iter()
            .all(|tc| record::tool_call_name(tc).as_deref() == Some(WEB_SEARCH))
        && !record::planner_has_text(payload)
}

/// Removes recorded `search_web` steps when web search is off so `agy` does
/// not re-expose `search_web` from loaded history.
///
/// A `PLANNER_RESPONSE` that calls only `search_web` with no text is dropped
/// together with its `search_web` tool steps, keeping surrounding recorded
/// steps intact. A `PLANNER_RESPONSE` that mixes `search_web` with text or
/// another tool clears the block's recorded steps so it falls back to
/// synthesis without mutating signed protobufs, while preserving any recorded
/// tool-result image `USER_INPUT` steps attached to that block.
fn strip_web_searches(
    steps: &mut Vec<(u64, u64, Vec<u8>)>,
    preserved_media_steps: &mut Vec<(u64, u64, Vec<u8>)>,
    call_link: &mut Option<String>,
    covered_by_next: &mut bool,
) {
    let mut dropped_calls = HashSet::new();
    let mut mixed = false;
    for (kind, _, payload) in steps.iter() {
        if *kind != PLANNER_RESPONSE {
            continue;
        }
        let calls = record::planner_raw_tool_calls(payload);
        let has_search = calls
            .iter()
            .any(|tc| record::tool_call_name(tc).as_deref() == Some(WEB_SEARCH));
        if !has_search {
            continue;
        }
        if is_pure_search_planner(payload) {
            for tc in calls {
                if let Some(id) = record::tool_call_id(tc) {
                    dropped_calls.insert(id);
                }
            }
        } else {
            mixed = true;
            break;
        }
    }
    if mixed {
        for (kind, status, payload) in steps.drain(..) {
            if kind == USER_INPUT {
                preserved_media_steps.push((kind, status, payload));
            }
        }
        *call_link = None;
        *covered_by_next = false;
        return;
    }
    steps.retain(|(kind, _, payload)| {
        if *kind == PLANNER_RESPONSE {
            return !is_pure_search_planner(payload);
        }
        if *kind == SEARCH_WEB {
            return false;
        }
        if !matches!(*kind, USER_INPUT | SYSTEM_MESSAGE) {
            if record::step_tool_name(payload).as_deref() == Some(WEB_SEARCH) {
                return false;
            }
            if record::step_call_id(payload).is_some_and(|id| dropped_calls.contains(&id)) {
                return false;
            }
        }
        true
    });
}

/// Synthesizes a `GENERIC` step for the `ToolResult` in `block_items`, bound
/// to `tc_bytes` (the raw `ChatToolCall` from a recorded `PLANNER_RESPONSE`).
fn synthesize_linked_result(block_items: &[InferenceItem], tc_bytes: &[u8]) -> Option<BuiltStep> {
    let (output, is_error) = block_items.iter().find_map(|item| match item {
        InferenceItem::ToolResult {
            output, is_error, ..
        } => Some((output.as_slice(), *is_error)),
        _ => None,
    })?;
    let empty = Value::Object(Default::default());
    let call_input = block_items
        .iter()
        .find_map(|item| match item {
            InferenceItem::ToolUse { input, .. } => Some(input),
            _ => None,
        })
        .unwrap_or(&empty);
    Some(synthesize_generic(
        tc_bytes,
        call_input,
        &result_text(output),
        is_error,
    ))
}

/// Whether `agy_id` is answered by a remaining recorded tool step in the
/// current block or by a later resolved block (recorded tool step or
/// `CallLink` with a `ToolResult`).
fn is_call_answered_later(
    agy_id: &str,
    remaining_steps: &[(u64, u64, Vec<u8>)],
    later_blocks: &[ResolvedBlock],
    items: &[InferenceItem],
) -> bool {
    if remaining_steps.iter().any(|(kind, _, payload)| {
        !matches!(*kind, USER_INPUT | PLANNER_RESPONSE | SYSTEM_MESSAGE)
            && record::step_call_id(payload).as_deref() == Some(agy_id)
    }) {
        return true;
    }
    later_blocks.iter().any(|block| {
        if block.steps.iter().any(|(kind, _, payload)| {
            !matches!(*kind, USER_INPUT | PLANNER_RESPONSE | SYSTEM_MESSAGE)
                && record::step_call_id(payload).as_deref() == Some(agy_id)
        }) {
            return true;
        }
        block.call_link.as_deref() == Some(agy_id)
            && items[block.range.clone()]
                .iter()
                .any(|item| matches!(item, InferenceItem::ToolResult { .. }))
    })
}

/// Closes any calls declared by a recorded `PLANNER_RESPONSE` that are not
/// answered by any remaining step or later block (for example a second
/// parallel call interrupted by a crash before running) with an `ERROR` step
/// so every `functionCall` stays paired with a `functionResponse`. Calls whose
/// results arrive after an interleaved steer or tool-result image stay pending
/// until their block replays them.
fn flush_unanswered_recorded_calls(
    pending: &mut Vec<String>,
    recorded_calls: &HashMap<String, Vec<u8>>,
    remaining_steps: &[(u64, u64, Vec<u8>)],
    later_blocks: &[ResolvedBlock],
    items: &[InferenceItem],
    out: &mut Vec<BuiltStep>,
    synthesized_count: &mut u64,
) {
    let empty = Value::Object(Default::default());
    let mut still_pending = Vec::new();
    for agy_id in pending.drain(..) {
        if is_call_answered_later(&agy_id, remaining_steps, later_blocks, items) {
            still_pending.push(agy_id);
        } else if let Some(tc_bytes) = recorded_calls.get(&agy_id) {
            out.push(synthesize_generic(
                tc_bytes,
                &empty,
                "Interrupted before execution",
                true,
            ));
            *synthesized_count += 1;
        }
    }
    *pending = still_pending;
}

/// Builds a `GENERIC` (132) step for `call` (`ChatToolCall` bytes) with
/// `call_input` arguments and `text` as its result (`DONE`) or error (`ERROR`).
fn synthesize_generic(call: &[u8], call_input: &Value, text: &str, is_error: bool) -> BuiltStep {
    let mut arguments = Message::default();
    for (name, value) in call_input.as_object().into_iter().flatten() {
        let value = match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        arguments = arguments.message(1, Message::default().text(1, name).text(2, &value));
    }
    let meta = Message::default()
        .bytes(4, call)
        .varint(38, TOOL_SOURCE_CUSTOMIZATION);
    if is_error {
        let err = Message::default().text(2, text).text(3, text);
        let payload = step(GENERIC, ERROR_STATUS)
            .message(5, meta)
            .message(31, err)
            .message(140, arguments)
            .0;
        BuiltStep {
            kind: GENERIC,
            status: ERROR_STATUS,
            payload,
            from_record: false,
        }
    } else {
        let generic = arguments.message(2, Message::default().text(1, text));
        let payload = step(GENERIC, DONE)
            .message(5, meta)
            .message(140, generic)
            .0;
        BuiltStep {
            kind: GENERIC,
            status: DONE,
            payload,
            from_record: false,
        }
    }
}

/// A response step being written: the model's text and the calls after it.
#[derive(Default)]
struct Response {
    text: String,
    calls: Vec<Vec<u8>>,
}

/// Writes the response being written, if any, as a step.
fn end_response(
    response: &mut Option<Response>,
    out: &mut Vec<BuiltStep>,
    synthesized_count: &mut u64,
) {
    let Some(Response { text, calls }) = response.take() else {
        return;
    };
    let mut body = Message::default().text(1, &text);
    for call in &calls {
        body = body.bytes(7, call);
    }
    out.push(BuiltStep {
        kind: PLANNER_RESPONSE,
        status: DONE,
        payload: step(PLANNER_RESPONSE, DONE).message(20, body).0,
        from_record: false,
    });
    *synthesized_count += 1;
}

/// The common fields of a step of `kind` with `status`.
fn step(kind: u64, status: u64) -> Message {
    Message::default().varint(1, kind).varint(4, status)
}

/// A user message's content as one text, a medium named in it.
fn user_text(content: &[UserPart]) -> String {
    content.iter().map(part_text).collect::<Vec<_>>().join("\n")
}

/// A part of a user message as text: its text, or a medium named as a tool's
/// result names one (`MediaBytes::unsent_text`), or by its URL.
pub(crate) fn part_text(part: &UserPart) -> String {
    match part {
        UserPart::Text(text) => text.clone(),
        UserPart::Image(Medium::Bytes(bytes))
        | UserPart::Video(Medium::Bytes(bytes))
        | UserPart::Audio(bytes)
        | UserPart::Document { bytes, .. } => bytes.unsent_text(),
        UserPart::Image(Medium::Url(url)) => format!("[{url}]"),
        // `agy` fetches no address; the model reads that it was not sent.
        UserPart::Video(medium @ Medium::Url(_)) => medium.unsent_text(ModelMediaKind::Video),
    }
}

/// A tool's result as one text, a medium named in it.
pub(crate) fn result_text(output: &[ResultPart]) -> String {
    output
        .iter()
        .map(|part| match part {
            ResultPart::Text(text) => text.clone(),
            ResultPart::Image(bytes)
            | ResultPart::Video(bytes)
            | ResultPart::Audio(bytes)
            | ResultPart::Document { bytes, .. } => bytes.unsent_text(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

