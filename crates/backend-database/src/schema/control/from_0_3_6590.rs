//! The previous format overwrote the dispatch on a loan, and kept it
//! through direct input. Only the first assignment is unambiguous. Keep
//! doubtful addresses for inspection, not as permission to send or reopen.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql("
ALTER TABLE pending_wakes ADD COLUMN sender_round INTEGER CHECK (sender_round >= 1);
ALTER TABLE pending_wakes ADD COLUMN report TEXT CHECK (report IN ('prepare', 'ready', 'unproven'));
ALTER TABLE pending_wakes ADD COLUMN dispatch_site TEXT;
ALTER TABLE running_jobs ADD COLUMN round INTEGER CHECK (round >= 1);
ALTER TABLE running_jobs ADD COLUMN delegation TEXT NOT NULL DEFAULT 'current' CHECK (delegation IN ('current', 'expired', 'unproven'));
ALTER TABLE running_jobs ADD COLUMN command_id TEXT;
CREATE INDEX running_jobs_of_round ON running_jobs (conversation_id, round);
DROP INDEX subagent_conversations_spawner_live;
ALTER TABLE subagent_conversations RENAME COLUMN spawner_conversation_id TO private_parent_id;
ALTER TABLE subagent_conversations RENAME COLUMN started_by_block_id TO private_origin;
CREATE INDEX subagent_conversations_private_parent
  ON subagent_conversations (private_parent_id) WHERE private_parent_id IS NOT NULL;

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

INSERT INTO subagent_rounds (conversation_id, round, caller_id, caller_round, origin, source)
SELECT child.conversation_id, child.round, child.private_parent_id, parent.round, child.private_origin,
       CASE WHEN child.round = 1 AND child.private_parent_id IS NOT NULL
                  AND (parent.round IS NULL OR parent.round = 1)
            THEN 'dispatch' ELSE 'unproven' END
  FROM subagent_conversations child
  LEFT JOIN subagent_conversations parent ON parent.conversation_id = child.private_parent_id;

-- Only pool members could change parents. A private-only member keeps its
-- parent, but a call site overwritten on reopening isn't its original branch.
UPDATE subagent_conversations SET private_origin = NULL WHERE round > 1;
UPDATE subagent_conversations SET private_parent_id = NULL
 WHERE round > 1 AND project_id IS NOT NULL AND workflow_id IS NOT NULL;

-- The old notice kept the child's call site even when addressed to an
-- ancestor. Keep that notice intact for receipt comparison. Find the site
-- in the actual recipient, following only provable edges. UNION also ends
-- a malformed cycle. No row without a proven path gains a new address.
WITH RECURSIVE path(child, message, target, caller, site) AS (
  SELECT w.recipient_id, w.message_id, w.sender_id, r.caller_id, r.origin
    FROM pending_wakes w JOIN subagent_rounds r ON r.conversation_id = w.recipient_id
   WHERE w.wake_kind = 'subagent' AND r.source = 'dispatch'
     AND w.message_id = 'subagent:' || r.conversation_id || ':' || r.round
  UNION
  SELECT path.child, path.message, path.target, r.caller_id, r.origin
    FROM path JOIN subagent_rounds r ON r.conversation_id = path.caller
   WHERE path.caller != path.target AND r.source = 'dispatch'
)
UPDATE pending_wakes AS w SET
  sender_round = (SELECT round FROM subagent_conversations WHERE conversation_id = w.sender_id),
  report = CASE WHEN EXISTS (SELECT 1 FROM path WHERE child = w.recipient_id
                 AND message = w.message_id AND caller = target) THEN 'ready' ELSE 'unproven' END,
  dispatch_site = (SELECT site FROM path WHERE child = w.recipient_id
                   AND message = w.message_id AND caller = target)
 WHERE wake_kind = 'subagent';
UPDATE running_jobs AS j SET
  round = (SELECT round FROM subagent_conversations WHERE conversation_id = j.conversation_id),
  delegation = CASE WHEN EXISTS (SELECT 1 FROM subagent_conversations
                                  WHERE conversation_id = j.conversation_id AND round > 1)
                    THEN 'unproven' ELSE 'current' END;
");
