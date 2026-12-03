//! From the control schema whose requests were permissions, devices and
//! credentials, with the grants the user allowed: an agent asks no
//! permission, so only the credential requests remain, in a table of their
//! own.
//!
//! None is copied: every credential request is withdrawn as the backend
//! starts, since the command that waited for it ended with the run before,
//! and the permission requests and grants have no meaning left. A
//! subscription's switch for the permission requests becomes the one for the
//! credential requests, which it covered too.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql(CONTROL_FROM_0_1_65_DEV_CREDENTIAL_REQUESTS);

const CONTROL_FROM_0_1_65_DEV_CREDENTIAL_REQUESTS: &str = "
DROP TABLE permission_requests;
DROP TABLE permission_grants;
CREATE TABLE credential_requests (
  id              TEXT PRIMARY KEY,
  conversation_id TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  name            TEXT NOT NULL,
  ask             TEXT NOT NULL,
  created_at      INTEGER NOT NULL,
  read            INTEGER NOT NULL DEFAULT 0 CHECK (read IN (0, 1))
) STRICT;
CREATE INDEX credential_requests_of_conversation ON credential_requests (conversation_id, created_at);
ALTER TABLE push_subscriptions RENAME COLUMN needs_permission TO asks_for_credential;
";
