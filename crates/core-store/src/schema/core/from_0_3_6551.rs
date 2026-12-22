//! From the core schema the SDK's release 0.3.6551 shipped:
//!
//! - A conversation no longer says whether it shows the card that asks the
//!   user to turn notifications on, which is a plugin of Jush's server now:
//!   it goes.
//! - The user's instructions and the pinned documents are plugins of Jush's
//!   server too, and so is the choice whether agents read a project's
//!   instruction files: they go, also from a Fork that is under way.
//! - A conversation may have a context limit of its own, which no
//!   conversation kept had.

use super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql(
    "ALTER TABLE conversations DROP COLUMN notifications_card;
ALTER TABLE conversations DROP COLUMN project_instructions;
DROP TABLE user_instructions;
DROP TABLE conversation_pins;
UPDATE conversation_fork_operations SET metadata = json_remove(metadata, '$.pins', '$.projectInstructions');
ALTER TABLE conversations ADD COLUMN context_limit INTEGER CHECK (context_limit >= 1);",
);
