//! Even an old job marked unsent might have reached the device. Follow it
//! by job ID. Only a new job can have permission to start.

use rusqlite::Transaction;

use super::Migration;
use super::super::version_of;

pub(super) const MIGRATION: Migration = Migration::Code(migrate);

fn migrate(transaction: &Transaction<'_>, _: &()) -> rusqlite::Result<()> {
    transaction.execute_batch(r#"
UPDATE plugin_values SET document = json_remove(document, '$.ifBusy')
 WHERE plugin = 'schedules' AND key GLOB 'schedule.*' AND json_type(document, '$.ifBusy') IS NOT NULL;
UPDATE plugin_values SET document = json_remove(json_set(document, '$.boards',
    json_object(coalesce(document ->> '$.choice.id', ''), document -> '$.board')), '$.board')
 WHERE plugin = 'workflows' AND key GLOB 'conversation.*' AND json_type(document, '$.board') = 'object';
ALTER TABLE running_jobs DROP COLUMN sent;
ALTER TABLE running_jobs ADD COLUMN command_id TEXT;
ALTER TABLE running_jobs ADD COLUMN dispatch TEXT NOT NULL DEFAULT '{"kind":"sent"}';
CREATE TABLE failure_waits (
  conversation_id TEXT PRIMARY KEY COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  error_id        TEXT NOT NULL,
  retry_at        INTEGER NOT NULL,
  account_id      TEXT
) STRICT;

-- In-process plugins can share an index transaction without sharing the
-- version of the core's schema. An absent plugin keeps its own records.
CREATE TABLE plugin_schemas (
  plugin  TEXT PRIMARY KEY,
  version INTEGER NOT NULL CHECK (version >= 1)
) STRICT;
"#)?;
    // An older conversation may still have children in its own file. Keep
    // the import discoverable even without an explicit profile.
    let used: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM user_subagents) OR EXISTS(SELECT 1 FROM subagent_profiles)
         OR EXISTS(SELECT 1 FROM conversations)",
        [], |row| row.get(0),
    )?;
    if used {
        transaction.execute(
            "INSERT INTO plugin_schemas (plugin, version) VALUES ('subagents', ?1)",
            [version_of(include_str!("profiles_at_restricted.sql"))],
        )?;
    } else {
        transaction.execute_batch("DROP TABLE subagent_profiles; DROP TABLE user_subagents;")?;
    }
    Ok(())
}
