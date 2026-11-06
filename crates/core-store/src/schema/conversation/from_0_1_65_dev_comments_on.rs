//! From the conversation schema whose comments each stood on a reply's
//! block: blocks are written in transcript block format 21 and checkpoints
//! in checkpoint state format 12, whose comments name what they stand on as
//! `on`, a reply's block or a document, where they named the block as
//! `blockId`. A record names its format, and format 20 is still read as 21;
//! the step rewrites each queued message's comments in the nodes' states.

use rusqlite::Transaction;
use serde_json::Value;

use super::Migration;
use super::super::{ReadBlob, corrupt_text};

pub(super) const MIGRATION: Migration = Migration::Code(conversation_from_0_1_65_dev_comments_on);

fn conversation_from_0_1_65_dev_comments_on(transaction: &Transaction<'_>, _: &dyn ReadBlob) -> rusqlite::Result<()> {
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
                if let Some(Value::Array(comments)) = message.get_mut("comments") {
                    for comment in comments {
                        changed |= placed(comment);
                    }
                }
            }
        }
        if changed {
            update.execute(rusqlite::params![value.to_string(), id])?;
        }
    }
    Ok(())
}

/// A comment that names the reply's block it stands on as `on`; false for
/// one that names none.
fn placed(comment: &mut Value) -> bool {
    let Value::Object(fields) = comment else {
        return false;
    };
    let Some(block_id) = fields.remove("blockId") else {
        return false;
    };
    fields.insert("on".to_owned(), serde_json::json!({ "kind": "reply", "blockId": block_id }));
    true
}
