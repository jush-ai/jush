//! From the conversation schema the SDK's release 0.2.6483 shipped: a
//! message a schedule sent names the plugin that sent it, schedules being a
//! plugin of Jush's server now. Blocks are written in transcript block
//! format 25 and checkpoints in checkpoint state format 16, whose `user`
//! blocks and queued messages name it as `sentBy`, with the schedule's run
//! as the schedules plugin's facts, where they named the run as `schedule`.
//! A record of format 24 still reads as 25, so none is rewritten; the step
//! rewrites the queued messages of each node's state.

use rusqlite::Transaction;
use serde_json::Value;

use super::Migration;
use super::super::{ReadBlob, corrupt_text};

pub(super) const MIGRATION: Migration = Migration::Code(conversation_from_0_2_6483);

fn conversation_from_0_2_6483(transaction: &Transaction<'_>, _: &dyn ReadBlob) -> rusqlite::Result<()> {
    let states: Vec<(String, String)> = transaction
        .prepare("SELECT id, state FROM nodes")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut update = transaction.prepare("UPDATE nodes SET state = ?1 WHERE id = ?2")?;
    for (id, state) in states {
        let mut value: Value = serde_json::from_str(&state)
            .map_err(|error| corrupt_text(&format!("a node's state is not JSON: {error}")))?;
        let mut changed = false;
        if let Some(Value::Array(queue)) = value.get_mut("queue") {
            for message in queue {
                changed |= sent_by_schedule(message);
            }
        }
        if changed {
            update.execute(rusqlite::params![value.to_string(), id])?;
        }
    }
    Ok(())
}

/// `message` naming the schedule's run that sent it as the schedules
/// plugin's facts; false for one no schedule sent.
fn sent_by_schedule(message: &mut Value) -> bool {
    let Value::Object(fields) = message else {
        return false;
    };
    let Some(run) = fields.remove("schedule") else {
        return false;
    };
    fields.insert("sentBy".to_owned(), serde_json::json!({ "plugin": "schedules", "facts": run }));
    true
}
