//! From the core schema the SDK's release 0.2.6374 shipped: a core takes what
//! a server's user took meanwhile.
//!
//! - A subagent profile has a web search switch, on for every profile kept.
//! - A subscription account may have a machine of its own, which may reach
//!   the network only through one of the server's proxies. The devices
//!   table's CHECK names `account` among the machines, a change of its text
//!   alone, as SQLite's procedure for a change of constraints gives it
//!   (lang_altertable.html § 7), which keeps the rows and every foreign key
//!   to them. A device takes the proxy its machine connects through, the
//!   index that keeps one managed machine of each kind leaves accounts' out,
//!   and an account takes the machine of its own it is on, which none is yet.
//! - A schedule keeps the agent that created it, which it wakes, a run the
//!   agent its message reached, and a wake the agent of the recipient its
//!   message reached. Each is null for the main agent, so what was kept
//!   before the step goes on as it did.
//! - An agent asks no permission: the permission requests and grants go, and
//!   the credential requests have a table of their own. None is copied: every
//!   credential request is withdrawn as the core opens, since the command
//!   that waited for it ended with the process before.
//! - A conversation whose workflow enables a task board keeps its latest
//!   schema and its rows.
//! - Drafts are kept in draft format 3, whose waiting comments name what they
//!   stand on as `on`, a reply's block or a document, where they named the
//!   block as `blockId`.
//!
//! The integrity check, which tests CHECK constraints, proves every row
//! still holds.

use rusqlite::Transaction;
use serde_json::Value;

use super::super::corrupt_text;
use super::Migration;

pub(super) const MIGRATION: Migration = Migration::Code(core_from_0_2_6374);

/// Each piece of the devices table's text that changes, and what it becomes.
const DEVICES_TEXT: [(&str, &str); 2] = [
    (
        "-- (managed-hosts.md § The Subscriptions machine); none for a paired device.",
        "-- (managed-hosts.md § The Subscriptions machine), or the machine of one
  -- subscription account of the user's, which its account names; none for a
  -- paired device.",
    ),
    (
        "CHECK (machine IN ('cloud', 'subscriptions'))",
        "CHECK (machine IN ('cloud', 'subscriptions', 'account'))",
    ),
];

const TABLES: &str = "
ALTER TABLE subagent_profiles ADD COLUMN web_search INTEGER NOT NULL DEFAULT 1 CHECK (web_search IN (0, 1));
ALTER TABLE devices ADD COLUMN proxy_id TEXT CHECK (proxy_id IS NULL OR machine IS 'account');
DROP INDEX devices_one_machine;
CREATE UNIQUE INDEX devices_one_machine ON devices (machine)
  WHERE kind = 'managed' AND machine IS NOT 'account';
ALTER TABLE provider_credentials ADD COLUMN machine_id TEXT REFERENCES devices (id);
CREATE UNIQUE INDEX provider_credentials_machine ON provider_credentials (machine_id)
  WHERE machine_id IS NOT NULL;
ALTER TABLE schedules ADD COLUMN agent_id TEXT;
ALTER TABLE schedule_runs ADD COLUMN agent_id TEXT;
ALTER TABLE pending_wakes ADD COLUMN recipient_node TEXT;
DROP TABLE permission_requests;
DROP TABLE permission_grants;
CREATE TABLE credential_requests (
  id              TEXT PRIMARY KEY,
  conversation_id TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  name            TEXT NOT NULL,
  ask             TEXT NOT NULL,
  created_at      INTEGER NOT NULL,
  read            INTEGER NOT NULL DEFAULT 0 CHECK (read IN (0, 1))
) STRICT;
CREATE INDEX credential_requests_of_conversation ON credential_requests (conversation_id, created_at);
CREATE TABLE conversation_boards (
  conversation_id TEXT PRIMARY KEY COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  schema_json     TEXT NOT NULL,
  updated_at      INTEGER NOT NULL
) STRICT;
CREATE TABLE conversation_board_rows (
  conversation_id TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  row_key         TEXT NOT NULL,
  position        INTEGER NOT NULL CHECK (position >= 1),
  cells_json      TEXT NOT NULL,
  updated_at      INTEGER NOT NULL,
  updated_by_node TEXT,
  PRIMARY KEY (conversation_id, row_key)
) STRICT;
CREATE INDEX conversation_board_rows_order ON conversation_board_rows (conversation_id, position);
";

fn core_from_0_2_6374(transaction: &Transaction<'_>, _: &()) -> rusqlite::Result<()> {
    let version: i64 = transaction.pragma_query_value(None, "schema_version", |row| row.get(0))?;
    transaction.pragma_update(None, "writable_schema", true)?;
    for (before, after) in DEVICES_TEXT {
        transaction.execute(
            "UPDATE sqlite_schema SET sql = replace(sql, ?1, ?2)
               WHERE type = 'table' AND name = 'devices'",
            [before, after],
        )?;
    }
    transaction.pragma_update(None, "schema_version", version + 1)?;
    transaction.pragma_update(None, "writable_schema", false)?;
    transaction.execute_batch(TABLES)?;
    let problems: Vec<String> = transaction
        .prepare("PRAGMA integrity_check")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if problems != ["ok"] {
        return Err(corrupt_text(&format!("the devices' machines fail their check: {problems:?}")));
    }
    comments_on(transaction)
}

/// Each draft's waiting comments name what they stand on as `on`.
fn comments_on(transaction: &Transaction<'_>) -> rusqlite::Result<()> {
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
