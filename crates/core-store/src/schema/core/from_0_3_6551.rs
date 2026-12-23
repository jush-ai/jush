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
//! - So are the messages between conversations, whose waiting wakes go.
//! - `jush conversation history` is `jush history` now, the only command left
//!   of its group: a conversation that names the commands its agents have
//!   names it so, also in a Fork that is under way.
//! - A conversation may have a context limit of its own, which no
//!   conversation kept had.
//! - The list of conversations is Jush's server's: titles, workspaces,
//!   projects with their worktrees, archives, pins, the order, what the user
//!   read, drafts, messages saved for later and suggested replies go. A
//!   conversation in a project works in the project's directory, or in its
//!   worktree, and an archived one is released. A skill source of a
//!   workspace, of which a program's core had one, is every conversation's.
//! - What a request beside a conversation is for is the name its program
//!   gives.
//! - The preferences only the web app reads are Jush's server's: they go. The
//!   locale a browser reported becomes the one commands run in, unless a
//!   program named that one.
//! - A device is an id with its program's settings of it and its runner's
//!   last report, which is one document: how a person paired it, the number
//!   beside its logo, when a Cloud booted and whether it is ephemeral are its
//!   program's. A conversation runs on a device and in a directory there, none
//!   for its home; no program's core had a Cloud.
//! - The devices attached to a conversation, with their directories, and the
//!   port forwards are Jush's server's. The core keeps only on which devices
//!   a conversation left something, so it lets go of them.
//! - The machines of subscription accounts and what each device keeps on it
//!   are Jush's server's: a device's record says neither, and an account names
//!   the device its sign-in is on, which may be another core's. No program's
//!   core had an account with a CLI. The rules for what Jush keeps on devices
//!   are whoever runs the core's: the preference `storage` goes.

use super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql(
    "ALTER TABLE conversations DROP COLUMN notifications_card;
ALTER TABLE conversations DROP COLUMN project_instructions;
DROP TABLE user_instructions;
DROP TABLE conversation_pins;
DROP TABLE conversation_board_rows;
DROP TABLE conversation_boards;
DROP TABLE device_workflows;
DROP TABLE pending_wakes;
ALTER TABLE conversations DROP COLUMN workflow_worktree;
ALTER TABLE conversations DROP COLUMN workflow_id;
ALTER TABLE conversations DROP COLUMN workflow_kind;
ALTER TABLE projects DROP COLUMN last_workflow_id;
ALTER TABLE projects DROP COLUMN last_workflow_kind;
UPDATE user_preferences
SET preferences = json_set(preferences, '$.commandLocale', json_remove(preferences -> '$.locale', '$.language'))
WHERE preferences ->> '$.locale' IS NOT NULL AND preferences ->> '$.commandLocale' IS NULL;
UPDATE user_preferences
SET preferences = json_remove(preferences, '$.lastWorkflow', '$.appearance', '$.shortcuts', '$.lastModel',
  '$.lastProjectDevice', '$.language', '$.locale', '$.sendWhileRunning', '$.enterOnPhone',
  '$.showUnexpectedErrors', '$.multiAccountWarned', '$.suggestedReplies', '$.outputSpeed', '$.taskbarPins',
  '$.fileTree', '$.storage');
UPDATE conversation_fork_operations
SET metadata = json_remove(metadata, '$.pins', '$.projectInstructions', '$.workflow');
UPDATE conversations
SET commands = (
  SELECT json_group_array(
    CASE
      WHEN value = 'conversation' THEN 'history'
      WHEN value = 'conversation history' OR value LIKE 'conversation history %' THEN substr(value, 14)
      ELSE value
    END)
  FROM json_each(conversations.commands))
WHERE commands LIKE '%conversation%';
UPDATE conversation_fork_operations
SET metadata = json_set(metadata, '$.commands', json((
  SELECT json_group_array(
    CASE
      WHEN value = 'conversation' THEN 'history'
      WHEN value = 'conversation history' OR value LIKE 'conversation history %' THEN substr(value, 14)
      ELSE value
    END)
  FROM json_each(metadata, '$.commands'))))
WHERE metadata -> '$.commands' LIKE '%conversation%';
ALTER TABLE conversations ADD COLUMN context_limit INTEGER CHECK (context_limit >= 1);
UPDATE conversation_fork_operations SET metadata = json_remove(metadata, '$.title');
UPDATE conversation_fork_operations
SET metadata = json_set(metadata, '$.target', json(COALESCE(
  (SELECT json_object('device', device_id, 'path', path)
   FROM projects WHERE id = metadata ->> '$.target.projectId'),
  CASE WHEN metadata ->> '$.target.path' IS NULL
    THEN json_object('device', COALESCE(metadata ->> '$.target.deviceId', 'cloud'))
    ELSE json_object('device', COALESCE(metadata ->> '$.target.deviceId', 'cloud'), 'path', metadata ->> '$.target.path')
  END)));
UPDATE plugin_values SET document = json_remove(document, '$.workspace') WHERE plugin = 'skills';
ALTER TABLE plugin_directories ADD COLUMN scope TEXT;
ALTER TABLE plugin_directories DROP COLUMN workspace_id;
DROP TABLE saved_messages;
DROP TABLE saved_sends;
DROP TABLE conversation_drafts;
DROP TABLE conversation_suggested_replies;
DROP TABLE directory_worktrees;
DROP TABLE waits_for_user;
CREATE TABLE conversations_next (
  id                  TEXT PRIMARY KEY COLLATE NOCASE,
  target_device_id    TEXT NOT NULL,
  target_path         TEXT CHECK (target_path <> ''),
  last_switch         TEXT,
  last_switch_revision INTEGER,
  context_version     INTEGER NOT NULL,
  model               TEXT,
  created_at          INTEGER NOT NULL,
  updated_at          INTEGER NOT NULL,
  released            INTEGER NOT NULL DEFAULT 0 CHECK (released IN (0, 1)),
  devices_revision    INTEGER NOT NULL DEFAULT 0 CHECK (devices_revision >= 0),
  browser_profile     TEXT,
  browser_profile_revision INTEGER NOT NULL DEFAULT 0 CHECK (browser_profile_revision >= 0),
  system_prompt       TEXT,
  commands            TEXT,
  plugin_versions     TEXT,
  context_limit       INTEGER CHECK (context_limit >= 1),
  CHECK ((last_switch IS NULL) = (last_switch_revision IS NULL))
) STRICT;
INSERT INTO conversations_next (id, target_device_id, target_path, last_switch,
  last_switch_revision, context_version, model, created_at, updated_at, released,
  devices_revision, browser_profile, browser_profile_revision, system_prompt, commands, plugin_versions, context_limit)
SELECT id, COALESCE(target_device_id, 'cloud'), COALESCE(target_worktree_path, target_path),
  CASE WHEN last_switch IS NOT NULL THEN json_object(
    'from', json_object('device', COALESCE(last_switch ->> '$.from.deviceId', 'cloud'), 'path', last_switch ->> '$.from.path'),
    'to', json_object('device', COALESCE(last_switch ->> '$.to.deviceId', 'cloud'), 'path', last_switch ->> '$.to.path')) END,
  last_switch_revision,
  context_version, model, created_at, updated_at, archived_at IS NOT NULL, devices_revision,
  browser_profile, browser_profile_revision, system_prompt, commands, plugin_versions, context_limit
FROM conversations;
CREATE TABLE running_jobs_kept AS SELECT * FROM running_jobs;
CREATE TABLE conversation_devices_kept AS SELECT * FROM conversation_devices;
CREATE TABLE conversation_work_kept AS SELECT * FROM conversation_work;
CREATE TABLE plugin_reports_kept AS SELECT * FROM plugin_reports;
CREATE TABLE interrupted_turns_kept AS SELECT * FROM interrupted_turns;
CREATE TABLE idle_compactions_kept AS SELECT * FROM idle_compactions;
CREATE TABLE media_jobs_kept AS SELECT * FROM media_jobs;
DELETE FROM conversation_devices;
DROP TABLE conversations;
ALTER TABLE conversations_next RENAME TO conversations;
CREATE INDEX conversations_by_use ON conversations (updated_at);
CREATE INDEX conversations_directory ON conversations (target_device_id, target_path);
DROP TABLE projects;
DROP TABLE workspaces;
INSERT INTO running_jobs SELECT * FROM running_jobs_kept;
DROP TABLE running_jobs_kept;
INSERT INTO conversation_devices SELECT * FROM conversation_devices_kept;
DROP TABLE conversation_devices_kept;
INSERT INTO conversation_work SELECT * FROM conversation_work_kept;
DROP TABLE conversation_work_kept;
INSERT INTO plugin_reports SELECT * FROM plugin_reports_kept;
DROP TABLE plugin_reports_kept;
INSERT INTO interrupted_turns SELECT * FROM interrupted_turns_kept;
DROP TABLE interrupted_turns_kept;
INSERT INTO idle_compactions SELECT * FROM idle_compactions_kept;
DROP TABLE idle_compactions_kept;
INSERT INTO media_jobs SELECT * FROM media_jobs_kept;
DROP TABLE media_jobs_kept;
CREATE TABLE device_notices (
  conversation_id TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  device_id       TEXT NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
  text            TEXT NOT NULL,
  id              TEXT NOT NULL,
  revision        INTEGER NOT NULL CHECK (revision >= 1),
  PRIMARY KEY (conversation_id, device_id, text)
) STRICT, WITHOUT ROWID;
ALTER TABLE devices RENAME COLUMN claimed_at TO added_at;
ALTER TABLE devices ADD COLUMN about TEXT;
ALTER TABLE devices ADD COLUMN report TEXT;
UPDATE devices
SET report = json_object(
  'os', json(os),
  'version', runner_version,
  'instance', CASE WHEN runner_instance IS NOT NULL THEN json(printf('%u', runner_instance)) END,
  'hardware', json(hardware),
  'autostartUnavailable', json(autostart_unavailable),
  'elevation', elevation)
WHERE os IS NOT NULL AND runner_version IS NOT NULL;
DROP INDEX devices_one_machine;
ALTER TABLE devices DROP COLUMN proxy_id;
ALTER TABLE devices DROP COLUMN machine;
ALTER TABLE devices DROP COLUMN storage;
ALTER TABLE devices ADD COLUMN accounts_only INTEGER NOT NULL DEFAULT 0 CHECK (accounts_only IN (0, 1));
CREATE TABLE provider_credentials_next (
  provider_id  TEXT NOT NULL REFERENCES providers (id) ON DELETE CASCADE,
  id           TEXT NOT NULL,
  identity_key TEXT,
  label        TEXT NOT NULL,
  detail       TEXT,
  source       TEXT NOT NULL,
  secret       BLOB,
  version      INTEGER NOT NULL CHECK (version >= 1),
  quota        TEXT,
  updated_at   INTEGER NOT NULL,
  position     INTEGER NOT NULL DEFAULT 0 CHECK (position >= 0),
  signed_out   INTEGER NOT NULL DEFAULT 0 CHECK (signed_out IN (0, 1)),
  device_id    TEXT,
  PRIMARY KEY (provider_id, id)
) STRICT;
INSERT INTO provider_credentials_next (provider_id, id, identity_key, label, detail, source, secret,
  version, quota, updated_at, position, signed_out, device_id)
SELECT provider_id, id, identity_key, label, detail, source, secret,
  version, quota, updated_at, position, signed_out, machine_id
FROM provider_credentials;
DROP TABLE provider_credentials;
ALTER TABLE provider_credentials_next RENAME TO provider_credentials;
CREATE UNIQUE INDEX provider_credentials_identity ON provider_credentials (provider_id, identity_key)
  WHERE identity_key IS NOT NULL;
ALTER TABLE devices DROP COLUMN kind;
ALTER TABLE devices DROP COLUMN os;
ALTER TABLE devices DROP COLUMN runner_version;
ALTER TABLE devices DROP COLUMN runner_instance;
ALTER TABLE devices DROP COLUMN cloud_started_at;
ALTER TABLE devices DROP COLUMN mark_number;
ALTER TABLE devices DROP COLUMN autostart_unavailable;
ALTER TABLE devices DROP COLUMN hardware;
ALTER TABLE devices DROP COLUMN elevation;
ALTER TABLE devices DROP COLUMN ephemeral;
CREATE TABLE waits_for_user (
  plugin          TEXT NOT NULL,
  call            TEXT NOT NULL,
  conversation_id TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  title           TEXT NOT NULL,
  said_at         INTEGER NOT NULL,
  PRIMARY KEY (plugin, call)
) STRICT, WITHOUT ROWID;
CREATE INDEX waits_for_user_of_conversation ON waits_for_user (conversation_id, said_at);
CREATE TABLE usage_ledger_next (
  id                    TEXT PRIMARY KEY,
  conversation_id       TEXT NOT NULL,
  agent                 INTEGER CHECK (agent >= 0),
  turn_id               TEXT,
  purpose               TEXT,
  provider_id           TEXT NOT NULL,
  account_id            TEXT,
  model_id              TEXT NOT NULL,
  request_id            TEXT,
  vendor_id             TEXT,
  input_tokens          INTEGER,
  output_tokens         INTEGER,
  cache_read_tokens     INTEGER,
  cache_write_tokens    INTEGER,
  cache_write_1h_tokens INTEGER,
  outcome               TEXT,
  quota                 TEXT,
  started_at            INTEGER,
  ended_at              INTEGER NOT NULL,
  media_seconds         REAL CHECK (media_seconds >= 0),
  cost                  REAL CHECK (cost >= 0),
  cost_currency         TEXT CHECK (cost_currency IN ('usd', 'cny')),
  api_price_input       REAL CHECK (api_price_input >= 0),
  api_price_cache_write REAL CHECK (api_price_cache_write >= 0),
  api_price_cache_read  REAL CHECK (api_price_cache_read >= 0),
  api_price_output      REAL CHECK (api_price_output >= 0),
  system_hash           TEXT,
  tools_hash            TEXT,
  call_number           INTEGER CHECK (call_number >= 1),
  after_compaction      INTEGER CHECK (after_compaction IN (0, 1)),
  miss                  TEXT CHECK (miss IN ('model_changed', 'tools_changed', 'system_prompt_changed', 'cache_expired', 'not_cached')),
  media_digest          TEXT,
  labels                TEXT,
  assignment_id         TEXT,
  CHECK ((cost IS NULL) = (cost_currency IS NULL))
) STRICT;
INSERT INTO usage_ledger_next (
  id, conversation_id, agent, turn_id, purpose, provider_id, account_id, model_id,
  request_id, vendor_id, input_tokens, output_tokens, cache_read_tokens,
  cache_write_tokens, cache_write_1h_tokens, outcome, quota, started_at, ended_at,
  media_seconds, cost, cost_currency, api_price_input, api_price_cache_write,
  api_price_cache_read, api_price_output, system_hash, tools_hash, call_number,
  after_compaction, miss, media_digest, labels, assignment_id)
SELECT
  id, conversation_id, agent, turn_id, purpose, provider_id, account_id, model_id,
  request_id, vendor_id, input_tokens, output_tokens, cache_read_tokens,
  cache_write_tokens, cache_write_1h_tokens, outcome, quota, started_at, ended_at,
  media_seconds, cost, cost_currency, api_price_input, api_price_cache_write,
  api_price_cache_read, api_price_output, system_hash, tools_hash, call_number,
  after_compaction, miss, media_digest, labels, assignment_id
FROM usage_ledger;
DROP TABLE usage_ledger;
ALTER TABLE usage_ledger_next RENAME TO usage_ledger;
CREATE INDEX usage_ledger_time ON usage_ledger (ended_at);
CREATE INDEX usage_ledger_media_digest ON usage_ledger (media_digest) WHERE media_digest IS NOT NULL;
CREATE INDEX usage_ledger_conversation ON usage_ledger (conversation_id, ended_at);
CREATE INDEX usage_ledger_agent ON usage_ledger (conversation_id, agent);
CREATE INDEX usage_ledger_cache_writes ON usage_ledger (conversation_id, agent, model_id)
  WHERE call_number IS NOT NULL AND cache_write_tokens > 0;
CREATE INDEX usage_ledger_turn ON usage_ledger (conversation_id, turn_id)
  WHERE turn_id IS NOT NULL;
DROP TABLE port_forwards;
ALTER TABLE conversations DROP COLUMN devices_revision;
ALTER TABLE conversation_devices DROP COLUMN cwd;
ALTER TABLE conversation_devices RENAME COLUMN attached_at TO reached_at;
UPDATE conversation_fork_operations SET metadata = json_remove(metadata, '$.attachedDevices');",
);
