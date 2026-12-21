//! From the core schema the SDK's release 0.2.6483 shipped:
//!
//! - A conversation says whether its agents read the instruction files of
//!   their working directories, which every conversation kept did.
//! - A device says whether it is ephemeral, which no device kept was.
//! - A provider entry says whether its models read its CLI's own system
//!   prompt, which no entry kept did.
//! - A program's core keeps no credentials or credential requests, which
//!   are a plugin of Jush's server now: they go. A plugin's call that waits
//!   for the user is kept instead, and none waits as the core opens.
//! - Nor does it keep schedules, their runs or their waiting calls, which
//!   are a plugin of Jush's server now too: they go.

use super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql(
    "ALTER TABLE conversations ADD COLUMN project_instructions INTEGER NOT NULL DEFAULT 1
       CHECK (project_instructions IN (0, 1));

ALTER TABLE devices ADD COLUMN ephemeral INTEGER NOT NULL DEFAULT 0 CHECK (ephemeral IN (0, 1));

ALTER TABLE providers ADD COLUMN cli_system_prompt INTEGER NOT NULL DEFAULT 0
       CHECK (cli_system_prompt IN (0, 1));

DROP TABLE credential_requests;
DROP TABLE user_credentials;

DROP TABLE schedule_calls;
DROP TABLE schedule_runs;
DROP TABLE schedules;

CREATE TABLE waits_for_user (
  plugin          TEXT NOT NULL,
  call            TEXT NOT NULL,
  conversation_id TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  title           TEXT NOT NULL,
  created_at      INTEGER NOT NULL,
  read            INTEGER NOT NULL CHECK (read IN (0, 1)),
  PRIMARY KEY (plugin, call)
) STRICT, WITHOUT ROWID;

CREATE INDEX waits_for_user_of_conversation ON waits_for_user (conversation_id, created_at);",
);
