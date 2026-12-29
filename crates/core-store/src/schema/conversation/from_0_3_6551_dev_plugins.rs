//! The SDK and server kept different parts of a running job. Preserve the
//! command and its script here, never permission to send it. A server may
//! already have withdrawals and a Skydive counter.

use rusqlite::Transaction;
use serde_json::{Value, json};

use super::Migration;
use super::super::{ReadBlob, corrupt_text};

pub(super) const MIGRATION: Migration = Migration::Code(migrate);

fn migrate(transaction: &Transaction<'_>, _: &dyn ReadBlob) -> rusqlite::Result<()> {
    let kept_start: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('running_commands') WHERE name = 'unsent')",
        [], |row| row.get(0),
    )?;
    if kept_start {
        transaction.execute_batch("
UPDATE running_commands SET script = coalesce(json_extract(unsent, '$.script'), script)
 WHERE unsent IS NOT NULL AND script = '';
ALTER TABLE running_commands DROP COLUMN unsent;
")?;
    }
    transaction.execute_batch("
CREATE TABLE sequences_next (
  name TEXT PRIMARY KEY CHECK (name IN ('command', 'agent', 'tab', 'attachment', 'device', 'skydive')),
  next INTEGER NOT NULL CHECK (next >= 1)
) STRICT;
INSERT INTO sequences_next (name, next) SELECT name, next FROM sequences;
DROP TABLE sequences;
ALTER TABLE sequences_next RENAME TO sequences;
CREATE TABLE IF NOT EXISTS schedule_withdrawals (
  node_id  TEXT NOT NULL REFERENCES nodes (id) ON DELETE CASCADE,
  input_id TEXT NOT NULL,
  PRIMARY KEY (node_id, input_id)
) STRICT, WITHOUT ROWID;
")?;
    // An SDK checkpoint can already name the conversations plugin. A
    // server checkpoint took the earlier step with the original sender.
    let states = transaction.prepare("SELECT id, state FROM nodes WHERE json_array_length(state, '$.agentInputs') > 0
            OR json_type(state, '$.assignmentProgress') IS NOT NULL")?
        .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut update = transaction.prepare("UPDATE nodes SET state = ?1 WHERE id = ?2")?;
    for (id, state) in states {
        let mut state: Value = serde_json::from_str(&state).map_err(super::super::corrupt)?;
        let mut changed = false;
        if let Some(mut progress) = state.as_object_mut().and_then(|state| state.remove("assignmentProgress")) {
            if !progress.is_null() {
                let fields = progress.as_object_mut().ok_or_else(|| corrupt_text("invalid execution progress"))?;
                let address = fields.remove("address").ok_or_else(|| corrupt_text("missing execution address"))?;
                fields.insert("guard".to_owned(), guard(address)?);
                state["progress"] = progress;
            }
            changed = true;
        }
        if let Some(Value::Array(inputs)) = state.get_mut("agentInputs") {
            for input in inputs {
                changed |= identify(input)?;
            }
        }
        if changed && update.execute(rusqlite::params![state.to_string(), id])? != 1 {
            return Err(corrupt_text("the node did not keep its waiting input"));
        }
    }
    Ok(())
}

/// Identify a request before replacing its sender. The SDK's conversations
/// plugin already recorded the outcome in structured facts. Neither a lead
/// nor a continuation flag identifies a requested reply.
pub(super) fn identify(input: &mut Value) -> rusqlite::Result<bool> {
    if input.get("purpose").is_some() {
        return Ok(false);
    }
    let message = &input["message"];
    let event = &message["event"];
    let requested = (event["type"] == "completion" && message["sender"]["conversation"].is_object())
        || (event["type"] == "plugin" && event["sentBy"]["plugin"] == "conversations"
            && event["sentBy"]["facts"]["ended"].is_string());
    let mut purpose = if requested {
        json!({"kind": "requested"})
    } else if event["type"] == "completion" {
        json!({"kind": "report"})
    } else if event["type"] == "message" && message["id"].as_str().is_some_and(|id| id.starts_with("agent:")) {
        json!({"kind": "append"})
    } else {
        json!({"kind": "message"})
    };
    let fields = input.as_object_mut().ok_or_else(|| corrupt_text("an agent input is not an object"))?;
    if let Some(address) = fields.remove("replyTo").filter(|value| !value.is_null()) {
        if !requested { return Err(corrupt_text("address without a requested reply")) }
        purpose["guard"] = guard(address)?;
    }
    fields.insert("purpose".to_owned(), purpose);
    Ok(true)
}

fn guard(address: Value) -> rusqlite::Result<Value> {
    if !["round", "generation"].iter().all(|key| address[*key].as_u64().is_some_and(|n| n > 0)) {
        return Err(corrupt_text("invalid execution address"));
    }
    Ok(json!({ "owner": "subagents", "address": address }))
}
