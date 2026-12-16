//! From the conversation schema the SDK's release 0.2.6374 shipped: a core
//! of that release takes what a server's conversation took meanwhile.
//!
//! - A subagent keeps its web search setting, on for every agent kept.
//! - A queued message's comments name what they stand on as `on`, a reply's
//!   block or a document, where they named the block as `blockId`; blocks
//!   are read so as they are, and the step rewrites the nodes' states.
//!
//! A database that came through the server's steps already holds both, and
//! the step leaves it as it is.

use rusqlite::Transaction;
use serde_json::Value;

use super::Migration;
use super::super::{ReadBlob, corrupt_text};

pub(super) const MIGRATION: Migration = Migration::Code(conversation_from_0_2_6374);

fn conversation_from_0_2_6374(transaction: &Transaction<'_>, _: &dyn ReadBlob) -> rusqlite::Result<()> {
    let web_search: bool = transaction.query_row(
        "SELECT count(*) > 0 FROM pragma_table_info('nodes') WHERE name = 'web_search'",
        [],
        |row| row.get(0),
    )?;
    if !web_search {
        transaction.execute_batch(
            "ALTER TABLE nodes ADD COLUMN web_search INTEGER NOT NULL DEFAULT 1 CHECK (web_search IN (0, 1));",
        )?;
    }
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
