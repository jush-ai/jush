//! From 0.3.6646's control schema: the skills plugin keeps skills of the
//! user's own beside its sources, so each source goes from its bare id to
//! `sources/<id>`, a range of keys of its own. A device may hold two contents
//! of one directory name, so the digest joins the directories' key.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql("
UPDATE plugin_values SET key = 'sources/' || key
  WHERE plugin = 'skills' AND key <> 'device_skills';
CREATE TABLE plugin_directories_next (
  user_id      TEXT NOT NULL REFERENCES users (id),
  plugin       TEXT NOT NULL,
  name         TEXT NOT NULL,
  digest       TEXT NOT NULL,
  files        TEXT NOT NULL,
  workspace_id TEXT REFERENCES workspaces (id),
  PRIMARY KEY (user_id, plugin, name, digest)
) STRICT, WITHOUT ROWID;
INSERT INTO plugin_directories_next SELECT user_id, plugin, name, digest, files, workspace_id FROM plugin_directories;
DROP TABLE plugin_directories;
ALTER TABLE plugin_directories_next RENAME TO plugin_directories;
");
