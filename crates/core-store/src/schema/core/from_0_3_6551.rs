//! From the core schema the SDK's release 0.3.6551 shipped:
//!
//! - A conversation no longer says whether it shows the card that asks the
//!   user to turn notifications on, which is a plugin of Jush's server now:
//!   it goes.
//! - The user's instructions and the pinned documents are plugins of Jush's
//!   server too, and so is the choice whether agents read a project's
//!   instruction files: they go, also from a Fork that is under way.
//! - So are workflows and the task board: a conversation's choice, a
//!   project's and the user's last ones, the workflows kept of each directory
//!   and the boards go.
//! - A conversation may have a context limit of its own, which no
//!   conversation kept had.

use super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql(
    "ALTER TABLE conversations DROP COLUMN notifications_card;
ALTER TABLE conversations DROP COLUMN project_instructions;
DROP TABLE user_instructions;
DROP TABLE conversation_pins;
DROP TABLE conversation_board_rows;
DROP TABLE conversation_boards;
DROP TABLE device_workflows;
ALTER TABLE conversations DROP COLUMN workflow_worktree;
ALTER TABLE conversations DROP COLUMN workflow_id;
ALTER TABLE conversations DROP COLUMN workflow_kind;
ALTER TABLE projects DROP COLUMN last_workflow_id;
ALTER TABLE projects DROP COLUMN last_workflow_kind;
UPDATE user_preferences SET preferences = json_remove(preferences, '$.lastWorkflow');
UPDATE conversation_fork_operations
SET metadata = json_remove(metadata, '$.pins', '$.projectInstructions', '$.workflow');
ALTER TABLE conversations ADD COLUMN context_limit INTEGER CHECK (context_limit >= 1);",
);
