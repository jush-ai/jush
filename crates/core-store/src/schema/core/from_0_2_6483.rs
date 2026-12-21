//! From the core schema the SDK's release 0.2.6483 shipped:
//!
//! - A conversation says whether its agents read the instruction files of
//!   their working directories, which every conversation kept did.
//! - A device says whether it is ephemeral, which no device kept was.
//! - A provider entry says whether its models read its CLI's own system
//!   prompt, which no entry kept did.

use super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql(
    "ALTER TABLE conversations ADD COLUMN project_instructions INTEGER NOT NULL DEFAULT 1
       CHECK (project_instructions IN (0, 1));

ALTER TABLE devices ADD COLUMN ephemeral INTEGER NOT NULL DEFAULT 0 CHECK (ephemeral IN (0, 1));

ALTER TABLE providers ADD COLUMN cli_system_prompt INTEGER NOT NULL DEFAULT 0
       CHECK (cli_system_prompt IN (0, 1));",
);
