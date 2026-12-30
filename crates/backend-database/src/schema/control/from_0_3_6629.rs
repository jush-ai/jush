//! Keep the old assignment addresses, including unproven ones. A missing
//! link is not permission to take a worker. Only the last known profile
//! and model are available as defaults before the first transfer.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql("
ALTER TABLE running_jobs ADD COLUMN shell_turn TEXT;
ALTER TABLE projects ADD COLUMN pool_activation TEXT;
UPDATE projects SET pool_activation = lower(hex(randomblob(16))) WHERE pool_workflow_id IS NOT NULL;
-- A conversation can leave and rejoin a team between rounds. Neither
-- that nor a reused conversation ID may bring an old address back to life.
CREATE TABLE conversation_roles (
  conversation_id TEXT PRIMARY KEY COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  lifetime TEXT NOT NULL DEFAULT (lower(hex(randomblob(16)))),
  revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
  round INTEGER NOT NULL DEFAULT 0 CHECK (round >= 0),
  reply_generation INTEGER NOT NULL DEFAULT 1 CHECK (reply_generation >= 1),
  stopped INTEGER NOT NULL DEFAULT 0 CHECK (stopped IN (0, 1)),
  -- A failure remains visible in history after its timer loses authority.
  retired_failure TEXT
) STRICT;
CREATE TRIGGER conversation_lifetime AFTER INSERT ON conversations BEGIN
  -- Totals are a cache of the current lifetime. Never erase the ledger or
  -- the charges attributed to another conversation.
  DELETE FROM usage_costs WHERE conversation_id = NEW.id;
  INSERT INTO conversation_roles (conversation_id) VALUES (NEW.id);
END;

INSERT INTO conversation_roles (conversation_id, round, reply_generation, stopped)
  SELECT c.id, coalesce(sc.round, 0), coalesce(sc.reply_generation, 1), sc.outcome IS 'aborted'
    FROM conversations c LEFT JOIN subagent_conversations sc ON sc.conversation_id = c.id;

CREATE TEMP TABLE previous_rounds AS SELECT * FROM subagent_rounds;
DROP TABLE subagent_rounds;
CREATE TEMP TABLE previous_members AS SELECT * FROM subagent_conversations;
DROP TABLE subagent_conversations;
CREATE TABLE subagent_conversations (
  conversation_id         TEXT PRIMARY KEY COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  root_conversation_id    TEXT COLLATE NOCASE REFERENCES conversations (id) ON DELETE SET NULL,
  private_parent_id       TEXT COLLATE NOCASE REFERENCES conversations (id) ON DELETE SET NULL,
  project_id              TEXT COLLATE NOCASE REFERENCES projects (id) ON DELETE SET NULL,
  workflow_id             TEXT,
  home_kind               TEXT NOT NULL CHECK (home_kind IN ('native', 'adopted', 'independent', 'unproven')),
  private_profile         TEXT,
  own_model               TEXT,
  number                  INTEGER NOT NULL CHECK (number >= 1),
  private_origin          TEXT,
  forked_from_number      INTEGER CHECK (forked_from_number >= 1),
  profile                 TEXT,
  can_spawn               INTEGER NOT NULL DEFAULT 0 CHECK (can_spawn IN (0, 1)),
  web_search              INTEGER NOT NULL DEFAULT 1 CHECK (web_search IN (0, 1)),
  context_limit           INTEGER CHECK (context_limit >= 1),
  instructions            TEXT,
  started_at              INTEGER,
  ended_at                INTEGER,
  outcome                 TEXT CHECK (outcome IN ('completed', 'aborted', 'error')),
  error                   TEXT,
  CHECK (started_at IS NOT NULL OR ended_at IS NULL),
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
CREATE INDEX subagent_conversations_private_parent
  ON subagent_conversations (private_parent_id) WHERE private_parent_id IS NOT NULL;
CREATE INDEX subagent_conversations_live
  ON subagent_conversations (ended_at)
  WHERE started_at IS NOT NULL AND ended_at IS NULL;

-- Only actual enrollments, never a match on workflow alone. Closing
-- the pool retires all of its enrollments before the next activation.
CREATE TABLE pool_enrollments (
  conversation_id TEXT PRIMARY KEY COLLATE NOCASE REFERENCES subagent_conversations (conversation_id) ON DELETE CASCADE,
  profile TEXT
) STRICT;
CREATE TRIGGER conversation_authority AFTER UPDATE OF workspace_id, target_project_id,
  workflow_kind, workflow_id, workflow_worktree ON conversations
WHEN OLD.workspace_id IS NOT NEW.workspace_id OR (
  NOT EXISTS (SELECT 1 FROM subagent_conversations WHERE conversation_id = NEW.id)
  AND (OLD.target_project_id IS NOT NEW.target_project_id OR OLD.workflow_kind != NEW.workflow_kind
    OR OLD.workflow_id IS NOT NEW.workflow_id OR OLD.workflow_worktree != NEW.workflow_worktree))
BEGIN
  UPDATE conversation_roles SET revision = revision + 1 WHERE conversation_id = NEW.id;
END;
CREATE TRIGGER member_project AFTER UPDATE OF project_id ON subagent_conversations
WHEN OLD.project_id IS NOT NEW.project_id BEGIN
  UPDATE conversation_roles SET revision = revision + 1 WHERE conversation_id = NEW.conversation_id;
  UPDATE running_jobs SET delegation = 'expired' WHERE conversation_id = NEW.conversation_id;
END;
CREATE VIEW members AS
  WITH bindings AS (
    SELECT sc.*, cr.lifetime, cr.revision, cr.round, cr.reply_generation, cr.stopped,
           e.conversation_id IS NOT NULL AS enrolled,
           (WITH RECURSIVE path(id) AS (
              SELECT sc.conversation_id UNION
              SELECT m.private_parent_id FROM path JOIN subagent_conversations m ON m.conversation_id = path.id
               WHERE m.private_parent_id IS NOT NULL
                 AND NOT EXISTS (SELECT 1 FROM pool_enrollments w WHERE w.conversation_id = path.id)
            ) SELECT id FROM path WHERE NOT EXISTS (SELECT 1 FROM subagent_conversations m WHERE m.conversation_id = path.id)
                 OR EXISTS (SELECT 1 FROM pool_enrollments w WHERE w.conversation_id = path.id)) AS private_root,
           CASE WHEN e.conversation_id IS NULL THEN sc.private_profile ELSE e.profile END AS default_profile,
           CASE WHEN e.conversation_id IS NULL THEN sc.workflow_id ELSE p.pool_workflow_id END AS effective_workflow_id
      FROM subagent_conversations sc JOIN conversation_roles cr USING (conversation_id)
      LEFT JOIN pool_enrollments e USING (conversation_id)
      LEFT JOIN projects p ON p.id = sc.project_id
  )
  SELECT bindings.*, CASE WHEN started_at IS NULL THEN default_profile ELSE profile END AS effective_profile
    FROM bindings;

-- A return address outlives its caller's current assignment. The initial
-- message stays here until the assignment ends. A direct round has no
-- caller; an unproven legacy address is for inspection only.
CREATE TABLE subagent_rounds (
  conversation_id TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  round           INTEGER NOT NULL CHECK (round >= 1),
  caller_id       TEXT COLLATE NOCASE REFERENCES conversations (id) ON DELETE SET NULL,
  caller_round    INTEGER CHECK (caller_round >= 1),
  origin          TEXT,
  first_input     TEXT,
  prompt          TEXT,
  source          TEXT NOT NULL CHECK (source IN ('dispatch', 'direct', 'wake', 'unproven')),
  PRIMARY KEY (conversation_id, round)
) STRICT;
CREATE INDEX subagent_rounds_by_caller ON subagent_rounds (caller_id, caller_round)
  WHERE caller_id IS NOT NULL;

INSERT INTO subagent_conversations
  SELECT sc.conversation_id, sc.root_conversation_id, sc.private_parent_id, sc.project_id, sc.workflow_id,
         CASE WHEN sc.private_parent_id IS NOT NULL THEN 'native' ELSE 'unproven' END,
         sc.profile, c.model, sc.number, sc.private_origin, sc.forked_from_number,
         sc.profile, sc.can_spawn, sc.web_search, sc.context_limit, sc.instructions,
         sc.started_at, sc.ended_at, sc.outcome, sc.error
    FROM previous_members sc JOIN conversations c ON c.id = sc.conversation_id;
INSERT INTO pool_enrollments (conversation_id, profile)
  SELECT sc.conversation_id, sc.profile FROM subagent_conversations sc JOIN projects p ON p.id = sc.project_id
    WHERE p.deleted_at IS NULL AND p.pool_workflow_id = sc.workflow_id;
INSERT INTO subagent_rounds SELECT * FROM previous_rounds;
DROP TABLE previous_members;
DROP TABLE previous_rounds;

ALTER TABLE delegation_receipts RENAME TO previous_receipts;
-- A runner can repeat an invocation while its job is outstanding. One job
-- can issue several commands, even from the very same shell call.
CREATE TABLE delegation_receipts (
  job_id          TEXT NOT NULL REFERENCES running_jobs (job_id) ON DELETE CASCADE,
  invocation_id   TEXT NOT NULL,
  -- Deleting the target must not let a retry create its replacement.
  target_id       TEXT NOT NULL COLLATE NOCASE,
  number          INTEGER,
  operation       TEXT NOT NULL CHECK (operation IN ('spawn', 'reopen', 'appending', 'append', 'abort', 'move')),
  target_round    INTEGER CHECK (target_round >= 1),
  arguments       TEXT,
  result          TEXT,
  CHECK ((number IS NULL) = (operation = 'move')),
  CHECK ((arguments IS NOT NULL) = (operation = 'move')),
  CHECK ((result IS NOT NULL) = (operation = 'move')),
  PRIMARY KEY (job_id, invocation_id)
) STRICT;
INSERT INTO delegation_receipts (job_id, invocation_id, target_id, number, operation, target_round)
  SELECT job_id, invocation_id, target_id, number, operation, target_round FROM previous_receipts;
DROP TABLE previous_receipts;

ALTER TABLE usage_ledger ADD COLUMN own_lifetime TEXT;
ALTER TABLE usage_ledger ADD COLUMN home_id TEXT;
ALTER TABLE usage_ledger ADD COLUMN home_lifetime TEXT;
ALTER TABLE usage_ledger ADD COLUMN home_number INTEGER CHECK (home_number >= 1);
ALTER TABLE usage_ledger ADD COLUMN member_profile TEXT;
UPDATE usage_ledger SET own_lifetime = cr.lifetime FROM conversation_roles cr
  WHERE usage_ledger.conversation_id = cr.conversation_id;
DROP INDEX usage_ledger_conversation;
DROP INDEX usage_ledger_agent;
CREATE INDEX usage_ledger_conversation ON usage_ledger (conversation_id, own_lifetime, ended_at);
CREATE INDEX usage_ledger_agent ON usage_ledger (conversation_id, own_lifetime, agent);
-- The old private root was immutable. The last profile was not.
UPDATE usage_ledger SET home_id = sc.root_conversation_id, home_lifetime = cr.lifetime, home_number = sc.number
  FROM subagent_conversations sc JOIN conversation_roles cr ON cr.conversation_id = sc.root_conversation_id
  WHERE usage_ledger.conversation_id = sc.conversation_id AND usage_ledger.agent = 0 AND sc.home_kind = 'native';
CREATE INDEX usage_ledger_home ON usage_ledger (home_lifetime, ended_at) WHERE home_lifetime IS NOT NULL;

ALTER TABLE usage_costs ADD COLUMN home_lifetime TEXT;
ALTER TABLE usage_costs ADD COLUMN member_profile TEXT;
DROP INDEX usage_costs_by_agent;
CREATE UNIQUE INDEX usage_costs_by_agent ON usage_costs
  (conversation_id, ifnull(home_lifetime, ''), ifnull(agent, -1), ifnull(member_profile, ''));
INSERT INTO usage_costs
  SELECT sc.root_conversation_id, sc.number, input_tokens, cache_write_tokens, cache_read_tokens, output_tokens,
        price_total, price_input, price_cache_write, price_cache_read, price_output, calls, cr.lifetime, NULL
    FROM usage_costs u JOIN subagent_conversations sc ON sc.conversation_id = u.conversation_id
    JOIN conversation_roles cr ON cr.conversation_id = sc.root_conversation_id
   WHERE sc.home_kind = 'native' AND u.agent = 0 AND u.home_lifetime IS NULL;
");
