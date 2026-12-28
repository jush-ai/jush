//! An old run has no message to reconstruct. An accepted subscription
//! still has its original source and end, even if it already has a run.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql("
ALTER TABLE schedule_runs ADD COLUMN input TEXT CHECK (input IS NULL OR (state = 'running' AND turn_id IS NOT NULL));
CREATE INDEX schedule_runs_running ON schedule_runs (schedule_id, at) WHERE state = 'running';
ALTER TABLE schedule_calls ADD COLUMN run_id TEXT REFERENCES schedule_runs (id) ON DELETE CASCADE;
CREATE INDEX schedule_calls_by_run ON schedule_calls (run_id) WHERE run_id IS NOT NULL;

-- A crash could interrupt the cleanup after a pause, archive or stop.
-- An active pool worker doesn't inherit its dispatcher's archive.
UPDATE schedule_calls SET state = 'held', method = NULL, headers = NULL, body = NULL
 WHERE state = 'pending' AND schedule_id IN (
    SELECT s.id FROM schedules s JOIN conversations c ON c.id = s.conversation_id
    LEFT JOIN subagent_conversations m ON m.conversation_id = c.id
    LEFT JOIN projects p ON p.id = m.project_id AND p.deleted_at IS NULL AND p.pool_workflow_id = m.workflow_id
    LEFT JOIN conversations root ON root.id = m.root_conversation_id AND p.id IS NULL
    WHERE s.paused OR c.archived_at IS NOT NULL OR root.archived_at IS NOT NULL OR m.outcome = 'aborted'
 );

-- An old subscription kept its reference until the conversation took
-- the input. Move it to the run, without charging the day's limit again.
UPDATE schedule_runs AS r SET input = json_object(
    'since', strftime('%Y-%m-%dT%H:%M:%fZ', f.since / 1000.0, 'unixepoch'),
    'name', s.name, 'unread', json(CASE s.unread WHEN 1 THEN 'true' ELSE 'false' END),
    'body', json_object('kind', 'finish', 'prompt', s.prompt, 'zone', s.time_zone,
                        'source', f.source_id, 'end', f.end_id))
  FROM pending_finishes f JOIN schedules s ON s.id = f.schedule_id
 WHERE r.id = f.run_id AND r.schedule_id = f.schedule_id
   AND r.cause = 'done' AND r.state = 'running' AND r.turn_id IS NOT NULL;
DELETE FROM pending_finishes WHERE EXISTS (SELECT 1 FROM schedule_runs WHERE id = run_id);
");
