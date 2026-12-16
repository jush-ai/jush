//! From the conversation schema the SDK's releases 0.2.6247 to 0.2.6332
//! shipped: a message names its sender. Blocks are written in transcript
//! block format 22 and checkpoints in checkpoint state format 13, whose
//! `user` and `steer` blocks and queued messages may name who sent them; a
//! record of format 21 still reads as 22 and a state of format 12 as 13, each
//! naming no one, so neither is rewritten. A running command keeps whom its
//! call's command is counted for, and an ended one whom its work was for,
//! null for every command recorded before.

use super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql(
    "ALTER TABLE running_commands ADD COLUMN sender_id TEXT;
     ALTER TABLE command_outputs ADD COLUMN sender_id TEXT;",
);
