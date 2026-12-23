//! The `jush board` group: every agent of a conversation fills the task board
//! its workflow has, and lists it.
//!
//! A `set` changes only the columns it names, in one change of the
//! conversation's value, so parallel subagents never overwrite one another.
//! Rows of an earlier workflow stay readable once the board is off.

use std::collections::{BTreeMap, HashSet};

use jush_device_interface::{GroupBuilder, LeafBuilder, RpcInvocation};
use jush_plugin_interface::{PluginError, PluginPort, PortHandled, Scope, decode_args};
use jush_shared_types::output::{Cell, Table};
use jush_shared_types::{MAX_SAFE_INTEGER, Timestamp};
use jush_web_api_protocol::ids::ConversationId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::board::{BoardAutoStamp, BoardCellValue, BoardColumn, BoardColumnType, BoardRow, BoardSchema, ConversationBoard};
use crate::page::{Lists, board, now};
use crate::protocol::WorkflowChoice;
use crate::store::{KeptBoard, KeptConversation, Store};
use crate::{offer, refused};

const SUMMARY: &str = "Read and update this conversation's workflow-defined task board. Available to both the main agent and every subagent while the active workflow enables a board. Row updates are atomic per column so parallel agents do not overwrite each other. Place `<board />` on its own line in a reply to embed the live board directly in chat.";

const SET_SUMMARY: &str = "Create a row or patch specific columns on an existing row; unspecified columns stay unchanged. Pass `col=value` pairs (`col=` clears a cell). `self` in `<row>` or a `subagent` column resolves to your agent number; `now` stamps UTC time for `datetime` and `elapsed`; `stop` freezes an `elapsed` timer.";

const REMOVE_SUMMARY: &str = "Remove one or more rows from this conversation's task board by key (`self` names your agent number). --json takes one row.";

const CLEAR_SUMMARY: &str = "Remove all rows from this conversation's task board.";

const LIST_SUMMARY: &str = "List the task board's columns and rows as a table, or with --json as its full schema and rows.";

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetArgs {
    /// Row key (1 to 64 printable non-whitespace characters), or `self` for your agent number
    #[schemars(length(min = 1, max = 64))]
    row: String,
    /// One or more `col=value` assignments (`col=` clears that cell)
    #[schemars(length(min = 1))]
    fields: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RemoveArgs {
    /// Row keys to remove (`self` names your agent number)
    #[schemars(length(min = 1))]
    row: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct SetAnswer {
    created: bool,
    row: BoardRow,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct RemovedAnswer {
    row: String,
    removed: bool,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ClearedAnswer {
    removed: u64,
}

pub(crate) fn group() -> GroupBuilder {
    GroupBuilder::new("board", SUMMARY)
        .omitted_from_index()
        .leaf(
            LeafBuilder::rpc("set", SET_SUMMARY)
                .input::<SetArgs>()
                .positionals(["row", "fields"])
                .json_output::<SetAnswer>()
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("remove", REMOVE_SUMMARY)
                .input::<RemoveArgs>()
                .positionals(["row"])
                .json_output::<RemovedAnswer>()
                .bind(PortHandled),
        )
        .leaf(LeafBuilder::rpc("clear", CLEAR_SUMMARY).input::<NoArgs>().json_output::<ClearedAnswer>().bind(PortHandled))
        .leaf(LeafBuilder::rpc("list", LIST_SUMMARY).input::<NoArgs>().json_output::<ConversationBoard>().bind(PortHandled))
}

/// One call of the group, with what each command needs of it.
struct Call<'a> {
    store: &'a Store,
    lists: &'a Lists,
    invocation: &'a RpcInvocation,
    conversation: &'a ConversationId,
    port: &'a PluginPort,
}

/// Runs the leaf `invocation` names, which the plugin checked.
pub(crate) async fn run(
    store: &Store,
    lists: &Lists,
    invocation: &RpcInvocation,
    conversation: &ConversationId,
    port: &PluginPort,
) -> Result<u8, PluginError> {
    let call = Call { store, lists, invocation, conversation, port };
    match invocation.path.last().map(String::as_str).unwrap_or_default() {
        "set" => set(&call, decode_args(invocation)?).await,
        "remove" => remove(&call, decode_args(invocation)?).await,
        "clear" => {
            let NoArgs {} = decode_args(invocation)?;
            clear(&call).await
        }
        "list" => {
            let NoArgs {} = decode_args(invocation)?;
            list(&call).await
        }
        leaf => Err(PluginError::failed(format!("the plugin has no command \"{leaf}\""))),
    }
}

/// How one cell changes.
enum CellPatch {
    Set(BoardCellValue),
    Clear,
    /// Freezes a started timer.
    StopElapsed,
}

/// The columns `choice`'s workflow gives the board now; none while it has
/// no board, or why its file cannot be used.
async fn schema(call: &Call<'_>, choice: &WorkflowChoice) -> Result<Result<Option<BoardSchema>, String>, PluginError> {
    let WorkflowChoice::Workflow { id, worktree } = choice else {
        return Ok(Ok(None));
    };
    Ok(offer::found(call.port)
        .await?
        .and_then(|found| found.of(*worktree).usable(id).map(|(_, workflow)| workflow.board_schema())))
}

impl Call<'_> {
    /// The conversation's choice and its workflow's columns, for a command
    /// that changes the board.
    async fn active(&self) -> Result<(WorkflowChoice, BoardSchema), PluginError> {
        let choice = self.store.conversation(self.port, self.conversation).await?.choice;
        let WorkflowChoice::Workflow { id, .. } = &choice else {
            return Err(PluginError::failed(
                "this conversation's workflow does not enable a task board; pick a project workflow with `board` configured",
            ));
        };
        match schema(self, &choice).await? {
            Ok(Some(schema)) => Ok((choice, schema)),
            Ok(None) => Err(PluginError::failed(format!("workflow \"{id}\" does not enable a task board"))),
            Err(reason) => {
                Err(PluginError::failed(format!("this conversation's workflow \"{id}\" is unavailable: {reason}")))
            }
        }
    }

    /// Applies `change` to the conversation's rows while it still has the
    /// workflow `choice`, and shows the pages the board when it changed.
    async fn change<R>(
        &self,
        choice: &WorkflowChoice,
        change: impl FnOnce(&mut Option<KeptBoard>) -> R,
    ) -> Result<R, PluginError> {
        let (answer, changed) = self
            .store
            .change_conversation(self.port, self.conversation, |kept: &mut KeptConversation| {
                (kept.choice == *choice).then(|| change(&mut kept.board))
            })
            .await?;
        if changed {
            self.port.changed(Scope::Conversation).await?;
        }
        answer.ok_or_else(|| PluginError::failed("this conversation's workflow changed while updating the task board"))
    }

    /// The calling agent's number, 0 for the main agent.
    async fn caller_number(&self) -> Result<u64, PluginError> {
        let caller = self
            .invocation
            .caller
            .as_ref()
            .ok_or_else(|| PluginError::failed("`self` requires an agent caller"))?;
        self.port
            .agents(self.conversation.clone())
            .await?
            .into_iter()
            .find(|agent| agent.id == caller.node)
            .map(|agent| agent.number)
            .ok_or_else(|| PluginError::failed("could not resolve the calling agent's number"))
    }

    /// Verifies that the conversation has an agent `number`.
    async fn check_agent(&self, number: u64) -> Result<(), PluginError> {
        if number != 0 && !self.port.agents(self.conversation.clone()).await?.iter().any(|agent| agent.number == number) {
            return Err(PluginError::failed(format!("no subagent {number} in this conversation")));
        }
        Ok(())
    }

    async fn row_key(&self, raw: &str) -> Result<String, PluginError> {
        if raw == "self" {
            return Ok(self.caller_number().await?.to_string());
        }
        if raw.is_empty()
            || raw.chars().count() > 64
            || raw.chars().any(|ch| ch.is_whitespace() || ch.is_control())
        {
            return Err(refused("row key must be 1 to 64 printable non-whitespace characters (or `self`)"));
        }
        Ok(raw.to_owned())
    }

    async fn out(&self, text: String) -> Result<(), PluginError> {
        Ok(self.port.rpc().stdout(text).await?)
    }

    async fn json(&self, answer: &impl Serialize) -> Result<u8, PluginError> {
        let answer = serde_json::to_string(answer).expect("the answer encodes as JSON");
        self.out(format!("{answer}\n")).await?;
        Ok(0)
    }
}

async fn set(call: &Call<'_>, SetArgs { row, fields }: SetArgs) -> Result<u8, PluginError> {
    let (choice, schema) = call.active().await?;
    let key = call.row_key(&row).await?;
    let now = now();

    let mut seen_columns = HashSet::with_capacity(fields.len());
    let mut patches = Vec::with_capacity(fields.len());
    for raw in &fields {
        let Some((col_id, raw_value)) = raw.split_once('=') else {
            return Err(refused(format!("expected `col=value` assignment, got {raw:?}")));
        };
        if !seen_columns.insert(col_id) {
            return Err(refused(format!("column \"{col_id}\" given twice")));
        }
        let Some(column) = schema.column(col_id) else {
            let valid: Vec<&str> = schema.columns.iter().map(|c| c.id.as_str()).collect();
            return Err(refused(format!("unknown column \"{col_id}\"; valid columns: {}", valid.join(", "))));
        };
        let patch = match raw_value.is_empty() {
            true => CellPatch::Clear,
            false => parse_cell_patch(call, column, raw_value, now).await?,
        };
        patches.push((col_id.to_owned(), patch));
    }

    let set = call
        .change(&choice, |board| {
            let rows = board.as_ref().map(|board| board.rows.as_slice()).unwrap_or_default();
            let at = rows.iter().position(|row| row.key == key);
            let cells = at.map(|at| rows[at].cells.clone());
            let created = cells.is_none();
            let cells = patched(cells, patches, &schema, now)?;
            let row = BoardRow { key: key.clone(), cells, updated_at: now };
            let board = board.get_or_insert_with(|| KeptBoard { schema: schema.clone(), rows: Vec::new() });
            board.schema = schema;
            match at {
                Some(at) => board.rows[at] = row.clone(),
                None => board.rows.push(row.clone()),
            }
            Ok(SetAnswer { created, row })
        })
        .await?;
    let answer = set.map_err(|column: String| {
        PluginError::failed(format!("column \"{column}\" on row \"{key}\" has no started timer to stop"))
    })?;
    if call.invocation.json {
        return call.json(&answer).await;
    }
    let verb = if answer.created { "Created" } else { "Updated" };
    call.out(format!("{verb} row \"{key}\".\n")).await?;
    Ok(0)
}

/// The cells of a row, `cells` before, or none for a new one, with `patches`
/// and the columns that stamp themselves; the column of a timer to stop that
/// was never started fails.
fn patched(
    cells: Option<BTreeMap<String, BoardCellValue>>,
    patches: Vec<(String, CellPatch)>,
    schema: &BoardSchema,
    now: Timestamp,
) -> Result<BTreeMap<String, BoardCellValue>, String> {
    let is_new = cells.is_none();
    let mut cells = cells.unwrap_or_default();
    let mut touched = HashSet::with_capacity(patches.len());
    for (column, patch) in patches {
        touched.insert(column.clone());
        match patch {
            CellPatch::Set(value) => {
                cells.insert(column, value);
            }
            CellPatch::Clear => {
                cells.remove(&column);
            }
            CellPatch::StopElapsed => match cells.get_mut(&column) {
                Some(BoardCellValue::Elapsed { since, until }) => {
                    until.get_or_insert(now.max(*since));
                }
                _ => return Err(column),
            },
        }
    }
    for column in schema.columns.iter().filter(|column| !touched.contains(&column.id)) {
        let value = match (column.kind, column.auto) {
            (BoardColumnType::Datetime, Some(BoardAutoStamp::Updated)) => BoardCellValue::Datetime { at: now },
            (BoardColumnType::Datetime, Some(BoardAutoStamp::Created)) if is_new => BoardCellValue::Datetime { at: now },
            (BoardColumnType::Elapsed, Some(BoardAutoStamp::Created)) if is_new => {
                BoardCellValue::Elapsed { since: now, until: None }
            }
            _ => continue,
        };
        cells.insert(column.id.clone(), value);
    }
    Ok(cells)
}

async fn remove(call: &Call<'_>, RemoveArgs { row }: RemoveArgs) -> Result<u8, PluginError> {
    if call.invocation.json && row.len() > 1 {
        return Err(refused("--json takes one row; remove the others in separate calls"));
    }
    let (choice, _) = call.active().await?;
    // Every key is resolved before the first row goes.
    let mut keys = Vec::with_capacity(row.len());
    for raw in &row {
        keys.push(call.row_key(raw).await?);
    }
    let results = call
        .change(&choice, |board| {
            let mut results = Vec::with_capacity(keys.len());
            for key in keys {
                let at = board.as_ref().and_then(|board| board.rows.iter().position(|row| row.key == key));
                if let (Some(at), Some(board)) = (at, board.as_mut()) {
                    board.rows.remove(at);
                }
                results.push((key, at.is_some()));
            }
            results
        })
        .await?;

    let mut any_failed = false;
    for (key, removed) in results {
        if !removed {
            any_failed = true;
            call.port.rpc().stderr(format!("jush board remove: {key}: no such row\n")).await?;
        } else if call.invocation.json {
            return call.json(&RemovedAnswer { row: key, removed }).await;
        } else {
            call.out(format!("Removed row \"{key}\".\n")).await?;
        }
    }
    Ok(u8::from(any_failed))
}

async fn clear(call: &Call<'_>) -> Result<u8, PluginError> {
    let (choice, _) = call.active().await?;
    let removed = call
        .change(&choice, |board| {
            board.as_mut().map(|board| std::mem::take(&mut board.rows).len() as u64).unwrap_or_default()
        })
        .await?;
    if call.invocation.json {
        return call.json(&ClearedAnswer { removed }).await;
    }
    call.out(match removed {
        0 => "Board is already empty.\n".to_owned(),
        1 => "Cleared 1 row.\n".to_owned(),
        removed => format!("Cleared {removed} rows.\n"),
    })
    .await?;
    Ok(0)
}

async fn list(call: &Call<'_>) -> Result<u8, PluginError> {
    let kept = call.store.conversation(call.port, call.conversation).await?;
    let schema = schema(call, &kept.choice).await?;
    let why = match &schema {
        Ok(Some(_)) => None,
        Ok(None) => Some("does not enable a task board".to_owned()),
        Err(reason) => Some(format!("is unavailable ({reason})")),
    };
    let (shown, why) = match schema {
        Ok(schema) => (board(schema, kept.board), why),
        // While its device does not run, the board is what the page shows.
        Err(_) => {
            let shown = call.lists.state(call.store, call.port, call.conversation).await?.board;
            let enabled = shown.as_ref().is_some_and(|board| board.enabled);
            (shown, why.filter(|_| !enabled))
        }
    };
    let Some(board) = shown else {
        return Err(PluginError::failed(format!("this conversation's workflow {}", why.unwrap_or_default())));
    };
    if call.invocation.json {
        return call.json(&board).await;
    }
    if let Some(why) = why {
        call.port
            .rpc()
            .stderr(format!("jush board list: note: the current workflow {why}; showing existing rows read-only\n"))
            .await?;
    }

    let now = now();
    let mut headers: Vec<&str> = Vec::with_capacity(board.columns.len() + 1);
    headers.push("row");
    headers.extend(board.columns.iter().map(|column| column.id.as_str()));
    let mut table = Table::new(headers);
    for row in &board.rows {
        let mut cells: Vec<Cell> = Vec::with_capacity(board.columns.len() + 1);
        cells.push(row.key.as_str().into());
        for column in &board.columns {
            let formatted = match row.cells.get(&column.id) {
                None => "-".to_owned(),
                Some(value) => format_cell_for_cli(value, column, now),
            };
            cells.push(formatted.into());
        }
        table.row(cells);
    }
    let mut rendered = table.render();
    if board.rows.is_empty() {
        rendered.push_str("(no rows)\n");
    }
    call.out(rendered).await?;
    Ok(0)
}

async fn parse_cell_patch(
    call: &Call<'_>,
    column: &BoardColumn,
    raw: &str,
    now: Timestamp,
) -> Result<CellPatch, PluginError> {
    let col = &column.id;
    match column.kind {
        BoardColumnType::Subagent => {
            let number = if raw == "self" {
                call.caller_number().await?
            } else {
                let parsed: u64 = raw.parse().map_err(|_| {
                    refused(format!(
                        "invalid value {raw:?} for subagent column \"{col}\"; expected a non-negative agent number or `self`"
                    ))
                })?;
                if parsed > MAX_SAFE_INTEGER {
                    return Err(refused(format!("agent number {parsed} is out of range")));
                }
                call.check_agent(parsed).await?;
                parsed
            };
            Ok(CellPatch::Set(BoardCellValue::Subagent { number }))
        }
        BoardColumnType::String => {
            if raw.contains(['\n', '\r']) {
                return Err(refused(format!(
                    "column \"{col}\" must be single-line text"
                )));
            }
            Ok(CellPatch::Set(BoardCellValue::String {
                value: raw.to_owned(),
            }))
        }
        BoardColumnType::Number => {
            let value = parse_json_number(raw).ok_or_else(|| {
                refused(format!(
                    "invalid value {raw:?} for number column \"{col}\"; expected a finite JSON number"
                ))
            })?;
            Ok(CellPatch::Set(BoardCellValue::Number { value }))
        }
        BoardColumnType::Boolean => match raw {
            "true" => Ok(CellPatch::Set(BoardCellValue::Boolean { value: true })),
            "false" => Ok(CellPatch::Set(BoardCellValue::Boolean { value: false })),
            _ => Err(refused(format!(
                "invalid value {raw:?} for boolean column \"{col}\"; expected `true` or `false`"
            ))),
        },
        BoardColumnType::Enum => {
            let options = column.options.as_deref().unwrap_or(&[]);
            if options.iter().any(|opt| opt.value == raw) {
                Ok(CellPatch::Set(BoardCellValue::Enum {
                    value: raw.to_owned(),
                }))
            } else {
                let valid: Vec<&str> = options.iter().map(|opt| opt.value.as_str()).collect();
                Err(refused(format!(
                    "invalid value {raw:?} for enum column \"{col}\"; expected one of: {}",
                    valid.join(", ")
                )))
            }
        }
        BoardColumnType::Datetime => {
            let at = parse_timestamp(raw, now).map_err(|reason| {
                refused(format!(
                    "invalid value {raw:?} for datetime column \"{col}\": {reason}"
                ))
            })?;
            Ok(CellPatch::Set(BoardCellValue::Datetime { at }))
        }
        BoardColumnType::Duration => {
            let ms = parse_duration_ms(raw).map_err(|reason| {
                refused(format!(
                    "invalid value {raw:?} for duration column \"{col}\": {reason}"
                ))
            })?;
            Ok(CellPatch::Set(BoardCellValue::Duration { ms }))
        }
        BoardColumnType::Elapsed => {
            if raw == "now" {
                return Ok(CellPatch::Set(BoardCellValue::Elapsed {
                    since: now,
                    until: None,
                }));
            }
            if raw == "stop" {
                return Ok(CellPatch::StopElapsed);
            }
            if let Some((start_raw, end_raw)) = raw.split_once("..") {
                let since = parse_timestamp(start_raw, now).map_err(|reason| {
                    refused(format!(
                        "invalid start time {start_raw:?} for elapsed column \"{col}\": {reason}"
                    ))
                })?;
                let until = parse_timestamp(end_raw, now).map_err(|reason| {
                    refused(format!(
                        "invalid end time {end_raw:?} for elapsed column \"{col}\": {reason}"
                    ))
                })?;
                if until < since {
                    return Err(refused(format!(
                        "end time cannot be earlier than start time for elapsed column \"{col}\""
                    )));
                }
                return Ok(CellPatch::Set(BoardCellValue::Elapsed {
                    since,
                    until: Some(until),
                }));
            }
            let since = parse_timestamp(raw, now).map_err(|reason| {
                refused(format!(
                    "invalid value {raw:?} for elapsed column \"{col}\": {reason} (use `now`, `stop`, an RFC 3339 timestamp, or `<start>..<end>`)"
                ))
            })?;
            Ok(CellPatch::Set(BoardCellValue::Elapsed {
                since,
                until: None,
            }))
        }
    }
}

/// Parses a strict finite JSON number (rejecting Rust-only forms like `+1` or `.5`).
fn parse_json_number(raw: &str) -> Option<f64> {
    if raw.is_empty() || raw.trim() != raw {
        return None;
    }
    serde_json::from_str::<serde_json::Number>(raw)
        .ok()
        .and_then(|number| number.as_f64())
        .filter(|value| value.is_finite())
}

/// Parses `now` or an RFC 3339 timestamp whose UTC year fits the 4-digit wire
/// contract (`0000`–`9999`), truncating sub-millisecond digits.
fn parse_timestamp(raw: &str, now: Timestamp) -> Result<Timestamp, String> {
    if raw == "now" {
        return Ok(now);
    }
    let parsed: jiff::Timestamp = raw
        .parse()
        .map_err(|_| "expected `now` or an RFC 3339 timestamp such as 2026-10-18T08:00:00Z".to_owned())?;
    let truncated = Timestamp::truncate(parsed);
    let wire = truncated.to_string();
    if wire.len() != 24 || !wire.as_bytes()[..4].iter().all(u8::is_ascii_digit) {
        return Err("timestamp year must be between 0000 and 9999".to_owned());
    }
    Ok(truncated)
}

/// Parses a non-negative duration such as `500ms`, `45s`, `2m14s`, `1h 5m`, or
/// plain seconds (`134`) into whole milliseconds.
fn parse_duration_ms(raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("expected a duration such as 45s, 2m14s, 1h5m, or seconds".to_owned());
    }
    if trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
        let secs: u64 = trimmed.parse().map_err(|_| "duration is too large".to_owned())?;
        let ms = secs
            .checked_mul(1000)
            .filter(|&ms| ms <= MAX_SAFE_INTEGER)
            .ok_or_else(|| "duration is too large".to_owned())?;
        return Ok(ms);
    }
    let bytes = trimmed.as_bytes();
    let mut index = 0;
    let mut total_ms: u64 = 0;
    let mut parts = 0;
    while index < bytes.len() {
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index >= bytes.len() {
            break;
        }
        let num_start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if num_start == index {
            return Err("expected a duration such as 500ms, 45s, 2m14s, 1h5m".to_owned());
        }
        let amount: u64 = trimmed[num_start..index]
            .parse()
            .map_err(|_| "duration is too large".to_owned())?;
        let unit_start = index;
        while index < bytes.len() && bytes[index].is_ascii_alphabetic() {
            index += 1;
        }
        let unit = &trimmed[unit_start..index];
        let factor: u64 = match unit.to_ascii_lowercase().as_str() {
            "ms" => 1,
            "s" => 1_000,
            "m" => 60_000,
            "h" => 3_600_000,
            "d" => 86_400_000,
            _ => {
                return Err(format!(
                    "unknown unit {unit:?}; use ms, s, m, h, or d"
                ));
            }
        };
        let add = amount
            .checked_mul(factor)
            .ok_or_else(|| "duration is too large".to_owned())?;
        total_ms = total_ms
            .checked_add(add)
            .filter(|&ms| ms <= MAX_SAFE_INTEGER)
            .ok_or_else(|| "duration is too large".to_owned())?;
        parts += 1;
    }
    if parts == 0 {
        return Err("expected a duration such as 45s, 2m14s, 1h5m".to_owned());
    }
    Ok(total_ms)
}

fn format_span_cli(ms: u64) -> String {
    let secs = ms / 1000;
    if secs < 60 {
        return format!("{secs}s");
    }
    let mins = secs / 60;
    if mins < 60 {
        let rem = secs % 60;
        return if rem == 0 {
            format!("{mins}m")
        } else {
            format!("{mins}m {rem}s")
        };
    }
    let hours = mins / 60;
    let rem = mins % 60;
    if rem == 0 {
        format!("{hours}h")
    } else {
        format!("{hours}h {rem}m")
    }
}

/// Lossless CLI formatting for a fixed `duration` value, preserving
/// sub-second precision and seconds within hours.
fn format_duration_cli(ms: u64) -> String {
    if ms == 0 {
        return "0s".to_owned();
    }
    if ms < 1000 {
        return format!("{ms}ms");
    }
    let rem_ms = ms % 1000;
    let total_secs = ms / 1000;
    if total_secs < 60 {
        if rem_ms == 0 {
            return format!("{total_secs}s");
        }
        let frac = format!("{rem_ms:03}");
        return format!("{total_secs}.{}s", frac.trim_end_matches('0'));
    }
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    let mut parts = Vec::new();
    if hours > 0 {
        parts.push(format!("{hours}h"));
    }
    if mins > 0 {
        parts.push(format!("{mins}m"));
    }
    if secs > 0 {
        parts.push(format!("{secs}s"));
    }
    if rem_ms > 0 {
        parts.push(format!("{rem_ms}ms"));
    }
    parts.join(" ")
}

fn format_cell_for_cli(value: &BoardCellValue, column: &BoardColumn, now: Timestamp) -> String {
    match value {
        BoardCellValue::Subagent { number } => format!("#{number}"),
        BoardCellValue::String { value } => value.clone(),
        BoardCellValue::Number { value } => match &column.unit {
            Some(unit) if unit == "%" => format!("{value}%"),
            Some(unit) => format!("{value} {unit}"),
            None => value.to_string(),
        },
        BoardCellValue::Boolean { value } => if *value { "true" } else { "false" }.to_owned(),
        BoardCellValue::Enum { value } => value.clone(),
        BoardCellValue::Datetime { at } => at.to_string(),
        BoardCellValue::Duration { ms } => format_duration_cli(*ms),
        BoardCellValue::Elapsed { since, until } => {
            let end = until.unwrap_or(now);
            let ms = (end.as_millisecond() - since.as_millisecond()).max(0) as u64;
            let span = format_span_cli(ms);
            if until.is_some() {
                format!("{span} (stopped)")
            } else {
                format!("{span} (running)")
            }
        }
    }
}
