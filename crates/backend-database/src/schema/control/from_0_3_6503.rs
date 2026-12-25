//! From the control schema before subagents became independent conversations:
//! adds project and conversation agent-number counters, wake kind tagging, and
//! the `subagent_conversations` metadata table.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql(CONTROL_FROM_0_3_6503);

const CONTROL_FROM_0_3_6503: &str = "
ALTER TABLE projects ADD COLUMN next_agent_number INTEGER NOT NULL DEFAULT 1 CHECK (next_agent_number >= 1);
ALTER TABLE conversations ADD COLUMN next_agent_number INTEGER NOT NULL DEFAULT 1 CHECK (next_agent_number >= 1);
ALTER TABLE pending_wakes ADD COLUMN wake_kind TEXT NOT NULL DEFAULT 'conversation' CHECK (wake_kind IN ('conversation', 'subagent'));
ALTER TABLE server_settings ADD COLUMN legacy_subagents_extracted INTEGER NOT NULL DEFAULT 0 CHECK (legacy_subagents_extracted IN (0, 1));
CREATE TABLE subagent_conversations (
  conversation_id         TEXT PRIMARY KEY COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  root_conversation_id    TEXT COLLATE NOCASE REFERENCES conversations (id) ON DELETE SET NULL,
  spawner_conversation_id TEXT COLLATE NOCASE REFERENCES conversations (id) ON DELETE SET NULL,
  project_id              TEXT COLLATE NOCASE REFERENCES projects (id) ON DELETE SET NULL,
  workflow_id             TEXT,
  number                  INTEGER NOT NULL CHECK (number >= 1),
  started_by_block_id     TEXT,
  forked_from_number      INTEGER CHECK (forked_from_number >= 1),
  profile                 TEXT,
  can_spawn               INTEGER NOT NULL DEFAULT 0 CHECK (can_spawn IN (0, 1)),
  web_search              INTEGER NOT NULL DEFAULT 1 CHECK (web_search IN (0, 1)),
  context_limit           INTEGER CHECK (context_limit >= 1),
  instructions            TEXT,
  round                   INTEGER NOT NULL DEFAULT 1 CHECK (round >= 1),
  started_at              INTEGER NOT NULL,
  ended_at                INTEGER,
  outcome                 TEXT CHECK (outcome IN ('completed', 'aborted', 'error')),
  error                   TEXT,
  CHECK ((ended_at IS NULL) = (outcome IS NULL)),
  CHECK (error IS NULL OR outcome = 'error')
) STRICT;
CREATE UNIQUE INDEX subagent_conversations_root_number
  ON subagent_conversations (root_conversation_id, number)
  WHERE root_conversation_id IS NOT NULL;
CREATE INDEX subagent_conversations_project_number
  ON subagent_conversations (project_id, number)
  WHERE project_id IS NOT NULL;
CREATE INDEX subagent_conversations_project_workflow
  ON subagent_conversations (project_id, workflow_id, ended_at, number)
  WHERE project_id IS NOT NULL;
CREATE INDEX subagent_conversations_spawner_live
  ON subagent_conversations (spawner_conversation_id)
  WHERE ended_at IS NULL AND spawner_conversation_id IS NOT NULL;
CREATE INDEX subagent_conversations_live
  ON subagent_conversations (ended_at)
  WHERE ended_at IS NULL;
";
