//! From the control schema whose drafts' comments each stood on a reply's
//! block: drafts are kept in draft format 3, whose waiting comments name
//! what they stand on as `on`, a reply's block or a document, where they
//! named the block as `blockId`. The step rewrites each draft's comments.

use rusqlite::Transaction;
use serde_json::Value;

use super::super::{ControlSteps, Migration, corrupt_text};

pub(super) const MIGRATION: Migration = Migration::Code(control_from_0_1_65_dev_comments_on);

fn control_from_0_1_65_dev_comments_on(transaction: &Transaction<'_>, _: &dyn ControlSteps) -> rusqlite::Result<()> {
    let drafts: Vec<(String, String)> = transaction
        .prepare("SELECT conversation_id, document FROM conversation_drafts")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut update = transaction.prepare("UPDATE conversation_drafts SET document = ?1 WHERE conversation_id = ?2")?;
    for (id, document) in drafts {
        let mut value: Value = serde_json::from_str(&document)
            .map_err(|error| corrupt_text(&format!("a draft is not JSON: {error}")))?;
        let mut changed = false;
        if let Some(Value::Array(comments)) = value.get_mut("comments") {
            for comment in comments {
                if let Value::Object(fields) = comment
                    && let Some(block_id) = fields.remove("blockId")
                {
                    fields.insert("on".to_owned(), serde_json::json!({ "kind": "reply", "blockId": block_id }));
                    changed = true;
                }
            }
        }
        if changed {
            update.execute(rusqlite::params![value.to_string(), id])?;
        }
    }
    Ok(())
}
