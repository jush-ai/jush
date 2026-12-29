-- The server supplies the project of a root. A member keeps its own
-- home even when the directory it works in changes.
CREATE TABLE workflow_members (
  conversation_id TEXT PRIMARY KEY COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  project_id      TEXT,
  workflow_id     TEXT
) STRICT;
CREATE INDEX workflow_members_in_project ON workflow_members (project_id, workflow_id);

CREATE TABLE workflow_projects (
  project_id       TEXT PRIMARY KEY,
  next_agent_number INTEGER NOT NULL DEFAULT 1 CHECK (next_agent_number >= 1),
  pool_workflow_id TEXT
) STRICT;

-- A product change can span the product store and this index. The server
-- holds admission across the read and commit; this row protects a restart.
CREATE TABLE workflow_changes (
  operation TEXT PRIMARY KEY,
  change    TEXT NOT NULL
) STRICT;
