//! From the conversation schema the SDK's release 0.3.6551 shipped: pinned
//! documents, Persistent mode's guidance and the messages between
//! conversations are plugins of Jush's server, and the blocks they wrote as the
//! core's are theirs.
//!
//! Blocks are written in transcript block format 26, which says how a request
//! sends a `context` block, holds what its source told the page as `facts`, and
//! names the plugin that sent a message; checkpoints in checkpoint state format
//! 17, whose waiting messages do. A record of format 25 still reads as 26
//! (`crates/core-store/src/records.rs`), so none is rewritten. The step renames
//! the sources in the column queries read, and rewrites the waiting messages of
//! each node's state.

use rusqlite::Transaction;
use serde_json::Value;

use super::Migration;
use super::super::{ReadBlob, corrupt_text};
use crate::records::conversations_sent;

pub(super) const MIGRATION: Migration = Migration::Code(conversation_from_0_3_6551);

fn conversation_from_0_3_6551(transaction: &Transaction<'_>, _: &dyn ReadBlob) -> rusqlite::Result<()> {
    transaction.execute(
        "UPDATE blocks SET source = CASE source WHEN 'pinned_documents' THEN 'pins'
                                                WHEN 'project_peers' THEN 'conversations' ELSE 'persistent-mode' END
         WHERE type = 'context' AND source IN ('pinned_documents', 'persistent_mode', 'project_peers')",
        [],
    )?;
    let states: Vec<(String, String)> = transaction
        .prepare("SELECT id, state FROM nodes")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut update = transaction.prepare("UPDATE nodes SET state = ?1 WHERE id = ?2")?;
    for (id, state) in states {
        let mut value: Value = serde_json::from_str(&state)
            .map_err(|error| corrupt_text(&format!("a node's state is not JSON: {error}")))?;
        let mut changed = false;
        if let Some(Value::Array(inputs)) = value.get_mut("agentInputs") {
            for input in inputs {
                changed |= super::from_0_3_6551_dev_plugins::identify(input)?;
                if let Some(message) = input.get_mut("message") {
                    changed |= conversations_sent(message);
                }
            }
        }
        if changed {
            update.execute(rusqlite::params![value.to_string(), id])?;
        }
    }
    Ok(())
}
