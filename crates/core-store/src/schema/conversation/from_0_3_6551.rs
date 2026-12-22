//! From the conversation schema the SDK's release 0.3.6551 shipped: pinned
//! documents and Persistent mode's guidance are plugins of Jush's server, and
//! the blocks they wrote as sources of the core are theirs. Blocks are written
//! in transcript block format 26, which says how a request sends a `context`
//! block and holds what its source told the page as `facts`. A record of
//! format 25 still reads as 26 (`crates/core-store/src/records.rs`), so none
//! is rewritten; the step renames the sources in the column queries read.

use super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql(
    "UPDATE blocks SET source = CASE source WHEN 'pinned_documents' THEN 'pins' ELSE 'persistent-mode' END
  WHERE type = 'context' AND source IN ('pinned_documents', 'persistent_mode');",
);
