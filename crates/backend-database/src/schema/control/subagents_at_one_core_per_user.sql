CREATE TABLE user_subagents (
  id             INTEGER PRIMARY KEY CHECK (id = 1),
  enabled             INTEGER NOT NULL CHECK (enabled IN (0, 1)),
  max_live            INTEGER NOT NULL CHECK (max_live >= 1),
  max_live_unlimited  INTEGER NOT NULL CHECK (max_live_unlimited IN (0, 1)),
  max_depth           INTEGER NOT NULL CHECK (max_depth >= 1),
  max_depth_unlimited INTEGER NOT NULL CHECK (max_depth_unlimited IN (0, 1))
) STRICT;

CREATE TABLE subagent_profiles (
  id           TEXT PRIMARY KEY,
  name         TEXT NOT NULL,
  description  TEXT NOT NULL,
  model        TEXT,
  instructions TEXT,
  can_spawn    INTEGER NOT NULL CHECK (can_spawn IN (0, 1)),
  enabled      INTEGER NOT NULL CHECK (enabled IN (0, 1)),
  -- The profile's own Context in tokens, its model's full window or a
  -- limit; null for the user's limit, and always without a model.
  context_limit INTEGER CHECK (context_limit >= 1),
  web_search   INTEGER NOT NULL DEFAULT 1 CHECK (web_search IN (0, 1)),
  UNIQUE (name)
) STRICT;

-- A number is never handed out twice, even after a member is deleted.
CREATE TABLE subagent_counters (
  root_id TEXT PRIMARY KEY COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  next    INTEGER NOT NULL CHECK (next >= 1)
) STRICT;

CREATE TABLE subagent_conversations (
  conversation_id         TEXT PRIMARY KEY COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  root_conversation_id    TEXT COLLATE NOCASE REFERENCES conversations (id) ON DELETE SET NULL,
  private_parent_id       TEXT COLLATE NOCASE REFERENCES conversations (id) ON DELETE SET NULL,
  description             TEXT NOT NULL,
  number                  INTEGER NOT NULL CHECK (number >= 1),
  private_origin          TEXT,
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
  -- A stopped turn can leave its round running, and several rounds can
  -- continue the same requests. Only the same generation may answer.
  reply_generation INTEGER NOT NULL DEFAULT 1 CHECK (reply_generation >= 1),
  CHECK ((ended_at IS NULL) = (outcome IS NULL)),
  CHECK (error IS NULL OR outcome = 'error')
) STRICT;
CREATE UNIQUE INDEX subagent_conversations_root_number
  ON subagent_conversations (root_conversation_id, number)
  WHERE root_conversation_id IS NOT NULL;
CREATE INDEX subagent_conversations_private_parent
  ON subagent_conversations (private_parent_id) WHERE private_parent_id IS NOT NULL;
CREATE INDEX subagent_conversations_live
  ON subagent_conversations (ended_at)
  WHERE ended_at IS NULL;

-- A return address outlives its caller's current assignment. The initial
-- message stays here until the assignment ends. A direct round has no
-- caller; an unproven legacy address is for inspection only.
CREATE TABLE subagent_rounds (
  conversation_id TEXT NOT NULL COLLATE NOCASE REFERENCES subagent_conversations (conversation_id) ON DELETE CASCADE,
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

-- A runner can repeat an invocation while its job is outstanding. One job
-- can issue several commands, even from the very same shell call.
CREATE TABLE delegation_receipts (
  job_id          TEXT NOT NULL REFERENCES running_jobs (job_id) ON DELETE CASCADE,
  invocation_id   TEXT NOT NULL,
  -- Deleting the target must not let a retry create its replacement.
  target_id       TEXT NOT NULL COLLATE NOCASE,
  number          INTEGER NOT NULL,
  operation       TEXT NOT NULL CHECK (operation IN ('spawn', 'reopen', 'appending', 'append', 'abort')),
  target_round    INTEGER CHECK (target_round >= 1),
  PRIMARY KEY (job_id, invocation_id)
) STRICT;

-- The job and this address are registered in the same transaction. Not
-- having an address never grants a job authority over a member.
CREATE TABLE subagent_jobs (
  job_id           TEXT PRIMARY KEY REFERENCES running_jobs (job_id) ON DELETE CASCADE,
  round            INTEGER CHECK (round >= 1),
  delegation       TEXT NOT NULL CHECK (delegation IN ('current', 'expired', 'unproven')),
  reply_generation INTEGER CHECK (reply_generation >= 1)
) STRICT;

-- A closed round has at most one addressed report. A later round of the
-- same member does not change this one's destination or dispatch site.
CREATE TABLE subagent_reports (
  child_id      TEXT NOT NULL COLLATE NOCASE REFERENCES subagent_conversations (conversation_id) ON DELETE CASCADE,
  message_id    TEXT NOT NULL,
  caller_id     TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  caller_round  INTEGER CHECK (caller_round >= 1),
  dispatch_site TEXT,
  notice        TEXT,
  report        TEXT NOT NULL CHECK (report IN ('prepare', 'ready', 'unproven')),
  PRIMARY KEY (child_id, message_id)
) STRICT;
CREATE INDEX subagent_reports_by_caller ON subagent_reports (caller_id, caller_round);

-- A crash can leave a child file ready but the original nodes still in
-- their parent's file. Retire this row only after both sides agree.
CREATE TABLE subagent_imports (
  conversation_id TEXT PRIMARY KEY COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE
) STRICT;
