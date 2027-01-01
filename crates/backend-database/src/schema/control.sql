
-- Identity. One master: two concurrent setups cannot both create one.
CREATE TABLE users (
  id            TEXT PRIMARY KEY,
  email         TEXT NOT NULL UNIQUE COLLATE NOCASE,
  nickname      TEXT NOT NULL,
  password_hash TEXT NOT NULL,
  role          TEXT NOT NULL CHECK (role IN ('master', 'admin', 'user')),
  created_at    INTEGER NOT NULL,
  -- A disabled account is signed out and refused every sign-in; nothing of it is removed.
  disabled      INTEGER NOT NULL DEFAULT 0 CHECK (disabled IN (0, 1)),
  -- True until the owner of an account an administrator made or reset chooses its own password.
  chooses_password INTEGER NOT NULL DEFAULT 0 CHECK (chooses_password IN (0, 1)),
  -- Written with a session's last activity, so it outlives the sessions; none before the first sign-in.
  last_active_at INTEGER,
  -- The size of the account's Cloud disks in whole GB, which its Cloud's next start takes.
  cloud_system_gb INTEGER NOT NULL DEFAULT 16 CHECK (cloud_system_gb BETWEEN 1 AND 1024),
  cloud_home_gb   INTEGER NOT NULL DEFAULT 16 CHECK (cloud_home_gb BETWEEN 1 AND 1024)
) STRICT;
CREATE UNIQUE INDEX users_one_master ON users (role) WHERE role = 'master';

-- A signed-in browser: the SHA-256 of its cookie's token, and its id in the
-- account's list. Its last activity is written at most once an hour; it was
-- verified when its user last proved it was them on it; a handoff code that
-- made it is named, though the code's row is replaced by the next one; the
-- administrator whose sign-in code made it is named too.
CREATE TABLE web_sessions (
  token_hash     TEXT PRIMARY KEY,
  id             TEXT NOT NULL UNIQUE,
  user_id        TEXT NOT NULL REFERENCES users (id),
  expires_at     INTEGER NOT NULL,
  name           TEXT NOT NULL,
  created_at     INTEGER NOT NULL,
  last_active_at INTEGER NOT NULL,
  verified_at    INTEGER,
  handoff_id     TEXT,
  issued_by      TEXT REFERENCES users (id)
) STRICT;
CREATE INDEX web_sessions_expiry ON web_sessions (expires_at);
CREATE INDEX web_sessions_of_user ON web_sessions (user_id, created_at);

-- A browser's push subscription of a user (turns.md § Notifications), one
-- per session, which it serves and which takes it along when it ends: its
-- push service's endpoint, which names the browser's subscription, its two
-- keys, the events it chose and whether it stays quiet while the user is
-- on another device, which has no default: a subscription says it.
CREATE TABLE push_subscriptions (
  session_id       TEXT PRIMARY KEY REFERENCES web_sessions (id) ON DELETE CASCADE,
  endpoint         TEXT NOT NULL UNIQUE,
  user_id          TEXT NOT NULL REFERENCES users (id),
  p256dh           TEXT NOT NULL,
  auth             TEXT NOT NULL,
  turn_finishes    INTEGER NOT NULL CHECK (turn_finishes IN (0, 1)),
  turn_fails       INTEGER NOT NULL CHECK (turn_fails IN (0, 1)),
  asks_for_credential INTEGER NOT NULL CHECK (asks_for_credential IN (0, 1)),
  agent_notifies   INTEGER NOT NULL CHECK (agent_notifies IN (0, 1)),
  created_at       INTEGER NOT NULL,
  quiet_while_elsewhere INTEGER NOT NULL CHECK (quiet_while_elsewhere IN (0, 1))
) STRICT;
CREATE INDEX push_subscriptions_of_user ON push_subscriptions (user_id);

-- Each user's one handoff code and one sign-in code, by the SHA-256 of the
-- code, with the path it opens; a sign-in code is made by an administrator
-- for the account, who is named. A spent one stays until the next of its
-- kind replaces it.
CREATE TABLE handoff_codes (
  user_id    TEXT NOT NULL REFERENCES users (id),
  kind       TEXT NOT NULL CHECK (kind IN ('handoff', 'sign_in')),
  issued_by  TEXT REFERENCES users (id),
  id         TEXT NOT NULL UNIQUE,
  code_hash  TEXT NOT NULL UNIQUE,
  to_path    TEXT NOT NULL,
  expires_at INTEGER NOT NULL,
  spent      INTEGER NOT NULL CHECK (spent IN (0, 1)),
  PRIMARY KEY (user_id, kind),
  CHECK ((kind = 'sign_in') = (issued_by IS NOT NULL))
) STRICT;

-- One pending address change per user.
CREATE TABLE email_challenges (
  user_id       TEXT PRIMARY KEY REFERENCES users (id),
  id            TEXT NOT NULL UNIQUE,
  email         TEXT NOT NULL,
  password_hash TEXT NOT NULL,
  code_hash     TEXT NOT NULL,
  expires_at    INTEGER NOT NULL,
  sent_at       INTEGER NOT NULL,
  attempts      INTEGER NOT NULL
) STRICT;

-- Each user's passkeys, by credential id in base64url; a public key is no
-- secret, so it is stored as it is.
CREATE TABLE passkeys (
  id           TEXT PRIMARY KEY,
  user_id      TEXT NOT NULL REFERENCES users (id),
  name         TEXT NOT NULL,
  -- passkeys.credential: webauthn-rs 0.5's Passkey
  credential   TEXT NOT NULL,
  created_at   INTEGER NOT NULL,
  last_used_at INTEGER
) STRICT;
CREATE INDEX passkeys_of_user ON passkeys (user_id, created_at);

-- The challenges of passkey sign-ins and additions, until used or expired;
-- an addition's is the user's.
CREATE TABLE passkey_challenges (
  id         TEXT PRIMARY KEY,
  kind       TEXT NOT NULL CHECK (kind IN ('sign_in', 'registration')),
  user_id    TEXT REFERENCES users (id),
  -- passkey_challenges.state: webauthn-rs 0.5's DiscoverableAuthentication
  -- for a sign-in, PasskeyRegistration for a registration
  state      TEXT NOT NULL,
  expires_at INTEGER NOT NULL,
  CHECK ((kind = 'registration') = (user_id IS NOT NULL))
) STRICT;
CREATE INDEX passkey_challenges_expiry ON passkey_challenges (expires_at);

-- user_preferences.preferences: preferences format 4, the `Preferences` of
-- the web contract, whose shortcuts are two sets, `mac` and `pc`, each of
-- overrides in its own notation (format 1 held one set, format 2 named the
-- last project device `lastProjectHost`, format 3 held the switch
-- `suggestedReplies` in place of `quickReplies`).
CREATE TABLE user_preferences (
  user_id     TEXT PRIMARY KEY REFERENCES users (id),
  preferences TEXT NOT NULL
) STRICT;

-- Each user's personal instructions (`instructions.md` § Personal
-- instructions): a user with no row has none.
CREATE TABLE user_instructions (
  user_id TEXT PRIMARY KEY REFERENCES users (id),
  text    TEXT NOT NULL
) STRICT;

-- Each user's Subagents switch and limits (`subagents.md` § Profiles,
-- § Limits): a user with no row has subagents on, at most 10 live and 1
-- level deep. Each limit is the number last set and whether it is lifted
-- (Unlimited), which keeps the number.
CREATE TABLE user_subagents (
  user_id             TEXT PRIMARY KEY REFERENCES users (id),
  enabled             INTEGER NOT NULL CHECK (enabled IN (0, 1)),
  max_live            INTEGER NOT NULL CHECK (max_live >= 1),
  max_live_unlimited  INTEGER NOT NULL CHECK (max_live_unlimited IN (0, 1)),
  max_depth           INTEGER NOT NULL CHECK (max_depth >= 1),
  max_depth_unlimited INTEGER NOT NULL CHECK (max_depth_unlimited IN (0, 1))
) STRICT;

-- Each user's subagent profiles: the model settings as JSON, null for the
-- parent's model, and the instructions added to a child's system prompt
-- after the product's, null for none. A name is unique among its user's
-- profiles.
CREATE TABLE subagent_profiles (
  id           TEXT PRIMARY KEY,
  user_id      TEXT NOT NULL REFERENCES users (id),
  name         TEXT NOT NULL,
  description  TEXT NOT NULL,
  model        TEXT,
  instructions TEXT,
  can_spawn    INTEGER NOT NULL CHECK (can_spawn IN (0, 1)),
  enabled      INTEGER NOT NULL CHECK (enabled IN (0, 1)),
  -- The profile's own Context in tokens, its model's full window or a
  -- limit; null for the user's limit, and always without a model.
  context_limit INTEGER CHECK (context_limit >= 1),
  web_search   INTEGER NOT NULL DEFAULT 1 CHECK (web_search IN (0, 1)),
  UNIQUE (user_id, name)
) STRICT;

-- A way out to the internet that a subscription account's machine reaches
-- the network through alone, which the master and administrators add in
-- Settings › Proxies. Its configuration is sealed: how to reach the proxy,
-- with its password or the sing-box outbound, of which a part may be
-- missing until it is complete. Only a complete one is offered to accounts.
CREATE TABLE proxies (
  id         TEXT PRIMARY KEY,
  name       TEXT NOT NULL UNIQUE COLLATE NOCASE,
  config     BLOB NOT NULL,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
) STRICT;

-- Devices and projects. The token hash is absent until the backend issues
-- a token; one managed device per user of each machine but an account's.
CREATE TABLE devices (
  id           TEXT PRIMARY KEY,
  user_id      TEXT NOT NULL REFERENCES users (id),
  kind         TEXT NOT NULL CHECK (kind IN ('user', 'managed')),
  name         TEXT NOT NULL,
  platform     TEXT NOT NULL,
  token_hash   TEXT UNIQUE,
  claimed_at   INTEGER NOT NULL,
  last_seen_at INTEGER,
  installed    TEXT NOT NULL DEFAULT '[]',
  -- The operating system its runner last reported, JSON, and the runner
  -- release it reported with it; none before its runner first connected.
  os           TEXT,
  runner_version TEXT,
  -- Whether the backend's last shutdown ended its runner's connection; the
  -- next start reads it and clears it.
  ended_by_shutdown INTEGER NOT NULL DEFAULT 0 CHECK (ended_by_shutdown IN (0, 1)),
  -- How pages reach it: Automatic, Prefer Direct or Server Only, which the
  -- user picks on the device's page.
  route        TEXT NOT NULL DEFAULT 'automatic' CHECK (route IN ('automatic', 'direct', 'server')),
  -- The instance its runner last named, a number each start of the runner
  -- draws; none before its runner first connected.
  runner_instance INTEGER,
  -- When a Cloud's latest boot completed, as its runner connected; the
  -- lifetime cap counts from it. None for a paired device and a Cloud that
  -- never booted.
  cloud_started_at INTEGER,
  -- A paired device's number among its user's devices of the same logo
  -- (conversations.md § Conversations and projects), given when its runner first
  -- reports its system and again when its logo changes; none before, and
  -- for a Cloud.
  mark_number INTEGER CHECK (mark_number > 0),
  -- Which managed machine a managed device is: the user's Cloud, the
  -- Subscriptions machine, which only the instance's master holds
  -- (managed-hosts.md § The Subscriptions machine), or the machine of one
  -- subscription account of the user's, which its account names; none for a
  -- paired device.
  machine      TEXT CHECK (machine IN ('cloud', 'subscriptions', 'account')),
  -- The home its runner last reported (sessions-and-targets.md § Resolve a
  -- target); none before its runner first reported one since the release
  -- that began keeping it.
  home TEXT,
  -- Why the device will not start its runner by itself after a restart, as
  -- its runner last reported it, JSON, autostart reason format 1, the
  -- runner wire's `AutostartUnavailable` (runner.md § Starting with the
  -- computer); none when it does, or before its runner first said.
  autostart_unavailable TEXT,
  -- The machine its runner last reported, JSON, the runner wire's
  -- `Hardware`: its processor, memory, home volume's size and GPUs; none
  -- before its runner first reported it since the release that began
  -- keeping it.
  hardware TEXT,
  -- What Jush keeps on it, as its runner last measured, JSON, the web
  -- contract's `DeviceStorageReport`; none before its runner first measured.
  storage TEXT,
  -- Whether its Windows runner runs elevated, as it last reported; none on
  -- another system, or before its runner first said.
  elevation TEXT CHECK (elevation IN ('elevated', 'elevatable', 'unavailable')),
  -- The proxy an account's machine reaches the network through alone, from
  -- its next start; none for one that connects from the server, and for
  -- every other machine. A proxy a machine names can't be removed.
  proxy_id TEXT REFERENCES proxies (id) CHECK (proxy_id IS NULL OR machine IS 'account'),
  -- Whether a paired device is revoked automatically after staying offline
  -- past the ephemeral grace window.
  ephemeral INTEGER NOT NULL DEFAULT 0 CHECK (ephemeral IN (0, 1)),
  -- Whether a paired device is restricted: attach-only, with no backend RPC
  -- commands, outbound port forwards, synced skills, skill fetching, or
  -- provider request routing.
  restricted INTEGER NOT NULL DEFAULT 0 CHECK (restricted IN (0, 1))
) STRICT;
CREATE UNIQUE INDEX devices_one_machine ON devices (user_id, machine)
  WHERE kind = 'managed' AND machine IS NOT 'account';

-- A workspace: a part of the user's account with conversations and
-- projects of its own, which the sidebar shows one at a time. Its name is
-- null while it keeps the one an account starts with, which each page says
-- in its language. Its tile is `icon` of the workspace icons on `color` of
-- the workspace colors, and the user orders them. A user has at least one.
CREATE TABLE workspaces (
  id         TEXT PRIMARY KEY,
  user_id    TEXT NOT NULL REFERENCES users (id),
  name       TEXT CHECK (name <> ''),
  icon       TEXT NOT NULL,
  color      TEXT NOT NULL,
  sort_order INTEGER NOT NULL,
  created_at INTEGER NOT NULL
) STRICT;
CREATE INDEX workspaces_order ON workspaces (user_id, sort_order);

-- A project: a directory on a device in one of the user's workspaces,
-- named by its last component. A deleted one keeps its row, with what it
-- kept, until its directory is a project of its workspace again.
CREATE TABLE projects (
  id         TEXT PRIMARY KEY,
  user_id    TEXT NOT NULL REFERENCES users (id),
  device_id  TEXT NOT NULL REFERENCES devices (id),
  path       TEXT NOT NULL,
  sort_order INTEGER NOT NULL,
  created_at INTEGER NOT NULL,
  -- What the project's next conversation starts with (web-api.md § User
  -- preferences), as the user last chose it there: model settings as JSON,
  -- and a Workflow menu choice typed as a conversation's; each none before
  -- its first choice.
  last_model TEXT,
  last_workflow_kind TEXT
    CHECK (last_workflow_kind IN ('default', 'none', 'workflow')),
  last_workflow_id TEXT
    CHECK ((last_workflow_kind IS 'workflow') = (last_workflow_id IS NOT NULL)),
  -- Whose list a message saved for later in one of its conversations joins:
  -- the conversation's own, or the project's, which all of them share.
  saved_scope TEXT NOT NULL DEFAULT 'conversation' CHECK (saved_scope IN ('conversation', 'project')),
  -- When the user deleted it; null for a project in the sidebar.
  deleted_at INTEGER,
  workspace_id TEXT NOT NULL REFERENCES workspaces (id),
  -- Next 1-based agent number to allocate for subagents spawned in this project.
  next_agent_number INTEGER NOT NULL DEFAULT 1 CHECK (next_agent_number >= 1),
  -- Active project-wide worker pool workflow id; null while the project uses
  -- per-conversation workflows.
  pool_workflow_id TEXT,
  pool_activation TEXT
) STRICT;
CREATE INDEX projects_order ON projects (user_id, sort_order);
CREATE UNIQUE INDEX projects_directory ON projects (workspace_id, device_id, path);
-- The key a conversation names its project and workspace by together.
CREATE UNIQUE INDEX projects_of_workspace ON projects (id, workspace_id);

-- The linked worktrees of the repository at a directory of a device, by
-- git's name and their directory, as the device last reported them
-- for a project there; every project of the directory, in any workspace,
-- reads them (`crates/backend-database/src/selection.rs` § Worktrees).
CREATE TABLE directory_worktrees (
  device_id     TEXT NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
  path          TEXT NOT NULL,
  name          TEXT NOT NULL,
  worktree_path TEXT NOT NULL,
  PRIMARY KEY (device_id, path, name)
) STRICT;
CREATE INDEX directory_worktrees_path ON directory_worktrees (device_id, worktree_path);

-- Each user's port forwards: the Listen On device and its port there, the
-- Connect To device, none until the user chooses one, and the `host:port`
-- it connects to, and whether the forward is on.
CREATE TABLE port_forwards (
  id                TEXT PRIMARY KEY,
  user_id           TEXT NOT NULL REFERENCES users (id),
  listen_device_id  TEXT NOT NULL REFERENCES devices (id),
  listen_port       INTEGER NOT NULL CHECK (listen_port BETWEEN 1 AND 65535),
  connect_device_id TEXT REFERENCES devices (id),
  connect_address   TEXT NOT NULL,
  enabled           INTEGER NOT NULL CHECK (enabled IN (0, 1)),
  created_at        INTEGER NOT NULL
) STRICT;
CREATE INDEX port_forwards_of_user ON port_forwards (user_id, created_at);

-- The workflows of each directory of a device as the backend last read them,
-- in the Workflow menu's form, with when (`crates/backend-device-access/src/kept.rs`):
-- what a page reads at once, also after a restart while the device is
-- offline. The revision rises when a read differs from what was kept; the
-- rows of a device go with it.
-- device_workflows.list: conversation workflows format 1
CREATE TABLE device_workflows (
  device_id TEXT NOT NULL,
  directory TEXT NOT NULL,
  list      TEXT NOT NULL,
  read_at   INTEGER NOT NULL,
  revision  INTEGER NOT NULL CHECK (revision >= 1),
  PRIMARY KEY (device_id, directory)
) STRICT;

-- Each choice a user made about a plugin (`plugins.md` § A user's plugins):
-- a plugin with no row is on.
CREATE TABLE user_plugins (
  user_id TEXT NOT NULL REFERENCES users (id),
  plugin  TEXT NOT NULL,
  enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
  PRIMARY KEY (user_id, plugin)
) STRICT, WITHOUT ROWID;

-- Each choice a user made about a feature of a plugin
-- (`crates/plugin-host/src/user.rs`): a feature with no row takes its
-- manifest's default.
CREATE TABLE user_plugin_features (
  user_id TEXT NOT NULL REFERENCES users (id),
  plugin  TEXT NOT NULL,
  feature TEXT NOT NULL,
  enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
  PRIMARY KEY (user_id, plugin, feature)
) STRICT, WITHOUT ROWID;

-- Each plugin's values for a user (`plugins.md` § The contract): a JSON
-- document its plugin decodes, the revision a conditional write names, and
-- the blobs the value names, a JSON array of their SHA-256s. A step that
-- changes the shape of a plugin's value rewrites its documents here. The
-- skills plugin's are its sources, each under `sources/<id>`; the skills Jush
-- keeps, each under `saved/<id>` with its version in use, and every earlier
-- version under `versions/<id>/<number>`; and its device skills switch, a
-- JSON boolean under `device_skills`.
CREATE TABLE plugin_values (
  user_id  TEXT NOT NULL REFERENCES users (id),
  plugin   TEXT NOT NULL,
  key      TEXT NOT NULL,
  document TEXT NOT NULL,
  revision INTEGER NOT NULL CHECK (revision >= 1),
  blobs    TEXT NOT NULL,
  PRIMARY KEY (user_id, plugin, key)
) STRICT, WITHOUT ROWID;

-- Each plugin's device directories for a user (`plugins.md` § Device
-- directories): the directory's name, its digest and its files, a JSON
-- array of each file's path, whether it is executable and its SHA-256; and
-- the workspace whose conversations' jobs install it, null for every job's.
-- Two of one name differ in their files, as a skill's version in use and the
-- one it replaced do.
CREATE TABLE plugin_directories (
  user_id      TEXT NOT NULL REFERENCES users (id),
  plugin       TEXT NOT NULL,
  name         TEXT NOT NULL,
  digest       TEXT NOT NULL,
  files        TEXT NOT NULL,
  workspace_id TEXT REFERENCES workspaces (id),
  PRIMARY KEY (user_id, plugin, name, digest)
) STRICT, WITHOUT ROWID;

-- Each plugin's secrets for a user (`plugins.md` § Secrets): sealed, with
-- the plugin, the user and the name as the additional data, and the
-- revision a conditional write names. The plugin host keeps a sign-in's
-- tokens here too, under a name no plugin can give.
CREATE TABLE plugin_secrets (
  user_id  TEXT NOT NULL REFERENCES users (id),
  plugin   TEXT NOT NULL,
  name     TEXT NOT NULL,
  sealed   BLOB NOT NULL,
  revision INTEGER NOT NULL CHECK (revision >= 1),
  PRIMARY KEY (user_id, plugin, name)
) STRICT, WITHOUT ROWID;

-- The public client each plugin registered with its vendor's authorization
-- server (`plugins.md` § OAuth sign-in), and the redirect URI it was
-- registered with: a client of another URI is registered again.
CREATE TABLE plugin_oauth_clients (
  plugin       TEXT NOT NULL,
  issuer       TEXT NOT NULL,
  redirect_uri TEXT NOT NULL,
  client_id    TEXT NOT NULL,
  PRIMARY KEY (plugin, issuer)
) STRICT, WITHOUT ROWID;

-- Each user's credentials (`credentials.md`): the fields as JSON, credential
-- fields format 1, `[{ name, label, kind }]`, never a value; the values, a
-- JSON object by field name, sealed with the user and the name as the
-- additional data, so a rename seals them again; when it is removed, null
-- while it is kept always; and when an agent last read it. A name is unique
-- among its user's credentials.
CREATE TABLE user_credentials (
  id           TEXT PRIMARY KEY,
  user_id      TEXT NOT NULL REFERENCES users (id),
  name         TEXT NOT NULL,
  note         TEXT NOT NULL,
  fields       TEXT NOT NULL,
  sealed       BLOB NOT NULL,
  keep_until   INTEGER,
  last_used_at INTEGER,
  created_at   INTEGER NOT NULL,
  updated_at   INTEGER NOT NULL,
  UNIQUE (user_id, name)
) STRICT;
CREATE INDEX user_credentials_by_expiry ON user_credentials (keep_until) WHERE keep_until IS NOT NULL;

-- Each conversation's schedules: the trigger as JSON, schedule trigger
-- format 3, the `Trigger` of the web contract; whether the user paused it,
-- which an archived conversation does not change; when its trigger was last
-- set or it was last turned on, before which no time of its timing fires; a
-- URL trigger's secret, sealed with the schedule as the additional data; and a change
-- watch's last output, its standard output's last 16 KB, the SHA-256 of the
-- whole of it, which a check compares, and its exit status, with when its
-- command last ran, all null before its first; the node of the agent that
-- created it, which it wakes, null for the main agent; and whether the ends of
-- its runs make the conversation unread and notify. A schedule wakes an agent
-- of its conversation only and goes with it.
CREATE TABLE schedules (
  id               TEXT PRIMARY KEY,
  conversation_id  TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  name             TEXT NOT NULL,
  trigger          TEXT NOT NULL,
  time_zone        TEXT NOT NULL,
  max_runs_per_day INTEGER CHECK (max_runs_per_day > 0),
  prompt           TEXT NOT NULL,
  paused           INTEGER NOT NULL CHECK (paused IN (0, 1)),
  since            INTEGER NOT NULL,
  secret           BLOB,
  watch_stdout     BLOB,
  watch_digest     BLOB,
  watch_exit       INTEGER,
  watch_checked_at INTEGER,
  created_at       INTEGER NOT NULL,
  updated_at       INTEGER NOT NULL,
  agent_id         TEXT,
  unread           INTEGER NOT NULL DEFAULT 0 CHECK (unread IN (0, 1)),
  -- Match json_extract's syntax and exact ID comparison. Reserve the empty
  -- key for unreadable JSON so the schedule reader can report it without
  -- blocking the upgrade. An empty source never matched a conversation.
  finish_source TEXT GENERATED ALWAYS AS (
    CASE WHEN json_error_position(trigger) <> 0 THEN ''
         WHEN json_extract(trigger, '$.kind') = 'done' THEN nullif(json_extract(trigger, '$.conversation'), '') END
  ) VIRTUAL
) STRICT;
CREATE INDEX schedules_by_conversation ON schedules (conversation_id, created_at);
CREATE INDEX schedules_by_finish ON schedules (finish_source, since)
  WHERE paused = 0 AND finish_source IS NOT NULL;
-- Each schedule's runs: what fired it, when, its state with a note as JSON,
-- schedule run note format 1, the `RunNote` of the web contract, the start
-- of its answer, the input ID that opens or joins a turn, whether its
-- agent notified, which makes it end Notified, the repeat's task that
-- started it, null for a single trigger's, and the node of the agent its
-- message reached, null for the main agent.
CREATE TABLE schedule_runs (
  id          TEXT PRIMARY KEY,
  schedule_id TEXT NOT NULL REFERENCES schedules (id) ON DELETE CASCADE,
  cause       TEXT NOT NULL CHECK (cause IN ('time', 'change', 'url', 'done', 'now')),
  at          INTEGER NOT NULL,
  state       TEXT NOT NULL CHECK (state IN ('running', 'done', 'notified', 'skipped', 'failed')),
  note        TEXT,
  line        TEXT,
  turn_id     TEXT,
  notified    INTEGER NOT NULL CHECK (notified IN (0, 1)),
  task_id     TEXT,
  agent_id    TEXT,
  -- schedule_runs.input: run input format 1. A running run keeps the
  -- message it owes until the conversation saves a receipt.
  input       TEXT CHECK (input IS NULL OR (state = 'running' AND turn_id IS NOT NULL))
) STRICT;
CREATE INDEX schedule_runs_by_schedule ON schedule_runs (schedule_id, at);
CREATE INDEX schedule_runs_running ON schedule_runs (schedule_id, at) WHERE state = 'running';
-- An accepted subscription occurrence until its run takes over. The run
-- ID also identifies that input on recovery.
CREATE TABLE pending_finishes (
  run_id      TEXT PRIMARY KEY,
  schedule_id TEXT NOT NULL REFERENCES schedules (id) ON DELETE CASCADE,
  since       INTEGER NOT NULL,
  source_id   TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  end_id      TEXT NOT NULL,
  at          INTEGER NOT NULL,
  UNIQUE (schedule_id, source_id, end_id)
) STRICT;
-- The wakes a message to another conversation asked for (`jush conversation
-- send --wake-when-done`), each kept until its sender is woken: the
-- recipient and the message's block there, the sending conversation and
-- agent, which the end of the work the message started wakes, once that
-- work ended, the notice to deliver, as JSON, an agent message of the shared
-- types, which a failed delivery keeps for the next try, and the node of the
-- recipient's agent the message reached, null for its main agent. Either
-- conversation's deletion drops it.
CREATE TABLE pending_wakes (
  recipient_id TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  message_id   TEXT NOT NULL,
  sender_id    TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  sender_node  TEXT NOT NULL,
  notice       TEXT,
  recipient_node TEXT,
  wake_kind    TEXT NOT NULL DEFAULT 'conversation' CHECK (wake_kind IN ('conversation', 'subagent')),
  sender_round INTEGER CHECK (sender_round >= 1),
  report TEXT CHECK (report IN ('prepare', 'ready', 'unproven')),
  dispatch_site TEXT,
  -- A requested wake can know the end before it has copied attachments.
  end_id TEXT,
  reply_generation INTEGER CHECK (reply_generation >= 1 AND (reply_generation IS NULL) = (sender_round IS NULL OR wake_kind != 'conversation')),
  PRIMARY KEY (recipient_id, message_id)
) STRICT;
CREATE INDEX pending_wakes_by_sender ON pending_wakes (sender_id);
-- A URL's calls, each kept as it is taken, with its delivery ID: pending
-- until its run hands it off, claimed by run_id in the meantime; taken;
-- or held, for one a
-- paused schedule or its daily limit answered and one a pause or an edit
-- dropped. A pending call keeps its method, its headers as JSON and its
-- body; the others keep only what dedupes a repeated delivery ID, for an
-- hour.
CREATE TABLE schedule_calls (
  id          INTEGER PRIMARY KEY,
  schedule_id TEXT NOT NULL REFERENCES schedules (id) ON DELETE CASCADE,
  at          INTEGER NOT NULL,
  delivery_id TEXT,
  state       TEXT NOT NULL CHECK (state IN ('pending', 'taken', 'held')),
  method      TEXT,
  headers     TEXT,
  body        BLOB,
  run_id      TEXT REFERENCES schedule_runs (id) ON DELETE CASCADE,
  CHECK ((state = 'pending') = (method IS NOT NULL AND headers IS NOT NULL AND body IS NOT NULL))
) STRICT;
CREATE INDEX schedule_calls_by_state ON schedule_calls (schedule_id, state, id);
CREATE INDEX schedule_calls_by_run ON schedule_calls (run_id) WHERE run_id IS NOT NULL;
CREATE INDEX schedule_calls_by_delivery ON schedule_calls (schedule_id, delivery_id)
  WHERE delivery_id IS NOT NULL;

-- The conversation index. The web app chooses a conversation's id and its
-- case is kept, but no two ids differ only in case: each names a database
-- file, and a file system may ignore case. The target is Cloud (optionally a
-- directory on it), a device directory or a project, checked per kind. The
-- target columns are not foreign keys: a conversation that targets a device
-- directly does not block revoking that device.
CREATE TABLE conversations (
  id                  TEXT PRIMARY KEY COLLATE NOCASE,
  user_id             TEXT NOT NULL REFERENCES users (id),
  -- title: empty exactly while title_origin is 'placeholder', a title that
  -- holds no words (conversations.md § Conversation titles).
  title               TEXT NOT NULL,
  title_origin        TEXT NOT NULL
                        CHECK (title_origin IN ('placeholder', 'message', 'generated', 'user')),
  -- When it was archived; none while it is not.
  archived_at         INTEGER,
  pinned              INTEGER NOT NULL CHECK (pinned IN (0, 1)),
  sort_order          INTEGER NOT NULL,
  read_revision       INTEGER NOT NULL,
  -- target: where it runs (sessions-and-targets.md § Resolve a target): the
  -- Cloud's directory of a conversation, its own without a path; a device's
  -- home, by its device; a project, with the device and directory it
  -- names; or a device's directory as a release before projects by
  -- directory kept it, until that device's runner first reports its home,
  -- and of a conversation whose device was revoked.
  target_kind         TEXT NOT NULL CHECK (target_kind IN ('cloud', 'home', 'project', 'device')),
  target_device_id    TEXT,
  target_path         TEXT,
  target_project_id   TEXT,
  -- last_switch: the latest target switch, TargetSwitch as JSON; with
  -- last_switch_revision, the execution-context revision it made, both null
  -- before the first. A CHECK would tie them, but SQLite tests one an added
  -- column brings against the rows before the migration fills it.
  last_switch         TEXT,
  cloud_reset_id      TEXT,
  context_version     INTEGER NOT NULL,
  model               TEXT,
  created_at          INTEGER NOT NULL,
  updated_at          INTEGER NOT NULL,
  -- The revision of its attached devices, raised by each change of them; 0
  -- before the first.
  devices_revision    INTEGER NOT NULL DEFAULT 0 CHECK (devices_revision >= 0),
  -- Its Workflow menu choice (subagents.md § Workflows of a project): the
  -- user's settings, No Subagents, or the workflow whose file is
  -- .jush/workflows/<workflow_id>.yaml.
  workflow_kind TEXT NOT NULL DEFAULT 'default' CHECK (workflow_kind IN ('default', 'none', 'workflow')),
  workflow_id   TEXT CHECK ((workflow_kind = 'workflow') = (workflow_id IS NOT NULL)),
  last_switch_revision INTEGER,
  -- The linked worktree of its project it works in, by git's name and its
  -- directory, in place of the project's directory; both null outside one
  -- (`crates/backend-database/src/selection.rs` § Worktrees).
  target_worktree_name TEXT,
  target_worktree_path TEXT
    CHECK ((target_worktree_name IS NULL) = (target_worktree_path IS NULL)
      AND (target_worktree_path IS NULL OR target_kind = 'project')),
  -- Whether its workflow is the worktree's file rather than the project's.
  workflow_worktree INTEGER NOT NULL DEFAULT 0
    CHECK (workflow_worktree IN (0, 1) AND (workflow_worktree = 0 OR workflow_kind = 'workflow')),
  -- The card that asks the user to turn notifications on, once its agent
  -- found that no browser takes them: shown, dismissed for good, or null
  -- (`crates/backend-database/src/push.rs` § The notifications card).
  notifications_card TEXT CHECK (notifications_card IN ('shown', 'dismissed')),
  -- The workspace it is in: its project's, when it is in one.
  workspace_id TEXT NOT NULL REFERENCES workspaces (id),
  -- What last made it unread, the end of a turn the user is to hear of or a
  -- notification its agent sent: the conversation's revision that holds it, 0
  -- before the first, and whether it is a turn that ended with an error. The
  -- conversation is unread while it is above read_revision.
  unread_revision INTEGER NOT NULL DEFAULT 0 CHECK (unread_revision >= 0),
  unread_failed INTEGER NOT NULL DEFAULT 0 CHECK (unread_failed IN (0, 1)),
  -- How many notifications its agents sent, which the conversation's revision
  -- counts beside its output revision.
  notified INTEGER NOT NULL DEFAULT 0 CHECK (notified >= 0),
  -- Next 1-based agent number for subagents spawned outside any project.
  next_agent_number INTEGER NOT NULL DEFAULT 1 CHECK (next_agent_number >= 1),
  -- Null follows the user's preference at the time of the next compaction.
  compaction_method TEXT CHECK (compaction_method IN ('summary', 'history')),
  CHECK (
    (target_kind = 'cloud'
      AND target_device_id IS NULL AND target_project_id IS NULL)
    OR (target_kind = 'home'
      AND target_device_id IS NOT NULL AND target_path IS NULL AND target_project_id IS NULL)
    OR (target_kind = 'device'
      AND target_device_id IS NOT NULL AND target_path IS NOT NULL AND target_project_id IS NULL)
    OR (target_kind = 'project'
      AND target_project_id IS NOT NULL AND target_device_id IS NOT NULL AND target_path IS NOT NULL)
  ),
  -- A project's move to another workspace takes its conversations along.
  FOREIGN KEY (target_project_id, workspace_id) REFERENCES projects (id, workspace_id) ON UPDATE CASCADE
) STRICT;
CREATE INDEX conversations_sidebar ON conversations (user_id, archived_at, pinned, sort_order);
CREATE INDEX conversations_project ON conversations (target_project_id);
CREATE INDEX conversations_of_workspace ON conversations (workspace_id);
CREATE INDEX conversations_workspace_device ON conversations (workspace_id, target_device_id)
  WHERE archived_at IS NULL;

-- Each job of a command that runs, with its device, whose runner's hello
-- names the job, and its conversation, whose tree takes the command up
-- again. Only a waiting job has permission to start. Consume it before
-- sending anything to the runner. Remove the row after saving the result.
CREATE TABLE running_jobs (
  job_id          TEXT PRIMARY KEY,
  device_id       TEXT NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
  conversation_id TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  round INTEGER CHECK (round >= 1),
  delegation TEXT NOT NULL DEFAULT 'current' CHECK (delegation IN ('current', 'expired', 'unproven')),
  command_id TEXT,
  -- running_jobs.dispatch: job dispatch format 1
  dispatch TEXT NOT NULL DEFAULT '{"kind":"sent"}',
  reply_generation INTEGER CHECK (reply_generation >= 1),
  -- Only a main node's shell can issue a role change. Watches and jobs
  -- registered before the turn was recorded cannot prove that origin.
  shell_turn TEXT
) STRICT;
CREATE INDEX running_jobs_of_device ON running_jobs (device_id);
CREATE INDEX running_jobs_of_round ON running_jobs (conversation_id, round);

-- A device attached to a conversation, which goes by its device's name; the
-- row id keeps the order of devices attached at one time.
CREATE TABLE conversation_devices (
  conversation_id TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id),
  device_id       TEXT NOT NULL REFERENCES devices (id),
  -- The directory its commands start in, fixed when it was attached; null
  -- for a device attached by name, whose commands start in its home.
  cwd             TEXT,
  attached_at     INTEGER NOT NULL,
  PRIMARY KEY (conversation_id, device_id)
) STRICT;
CREATE INDEX conversation_devices_device ON conversation_devices (device_id);

-- A conversation's work: its tabs, the ids it ever had and its windows' layout, one JSON
-- document, with the revision that counts its changes. The tabs of a live kind, such as a
-- browser page's, are the ones their device lists, which its plugin writes, each naming
-- its device.
CREATE TABLE conversation_work (
  conversation_id TEXT PRIMARY KEY COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  revision        INTEGER NOT NULL CHECK (revision >= 1),
  document        TEXT NOT NULL,
  updated_at      INTEGER NOT NULL
) STRICT;

-- What a plugin's package on a device last reported of a conversation, whole,
-- which the plugin's page reads at once and never asks the device for: the
-- browser's tabs of the conversation on that device.
-- value: the plugin's own JSON.
CREATE TABLE plugin_reports (
  plugin_id       TEXT NOT NULL,
  conversation_id TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  device_id       TEXT NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
  revision        INTEGER NOT NULL CHECK (revision >= 0),
  value           TEXT NOT NULL,
  reported_at     INTEGER NOT NULL,
  PRIMARY KEY (plugin_id, conversation_id, device_id)
) STRICT;

-- A conversation's draft: its text and files, the last saved, with the
-- revision of the save. The row stays when the draft is emptied, so a revision
-- is never used twice. It holds the revision of the conversation's messages
-- saved for later too, which every save, edit, send and removal of one raises.
-- conversation_drafts.document: draft format 3, whose waiting comments each
-- hold a message as the draft's own, its text and its files, and name what
-- they stand on, a reply's block or a document.
CREATE TABLE conversation_drafts (
  conversation_id TEXT PRIMARY KEY COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  revision        INTEGER NOT NULL CHECK (revision >= 1),
  document        TEXT NOT NULL,
  saved_revision  INTEGER NOT NULL CHECK (saved_revision >= 0),
  updated_at      INTEGER NOT NULL
) STRICT;

-- Each answer of a suggested replies request
-- (crates/agent-server/src/suggested_replies.rs), which stays: the conversation
-- offers its newest. The text block of the answer it follows, and replies, a
-- JSON array of strings, empty when none was likely.
CREATE TABLE conversation_suggested_replies (
  id              INTEGER PRIMARY KEY,
  conversation_id TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  block_id        TEXT NOT NULL,
  answered_at     INTEGER NOT NULL,
  -- The small model that answered, a hash of the instruction it read and its
  -- whole answer; null on a row a release before them kept.
  provider_id     TEXT,
  model           TEXT,
  instruction_hash TEXT,
  response        TEXT,
  replies         TEXT NOT NULL,
  -- The reply the user last took, by its place in replies, and how.
  used_reply      INTEGER,
  used_as         TEXT CHECK (used_as IN ('sent', 'edited')),
  used_at         INTEGER
) STRICT;
CREATE INDEX conversation_suggested_replies_latest ON conversation_suggested_replies (conversation_id, id);

-- The documents a conversation's main agent pinned
-- (crates/backend-user-shard/src/conversation/pins.rs): each a file of a device,
-- by its absolute path, with its text as last read. A pin's id counts within
-- its conversation, so a Fork's copies keep the ids its copied transcript
-- names. A row stays once unpinned: its id is not taken again, and
-- told_at records that the agent was told of an unpin by the user.
CREATE TABLE conversation_pins (
  conversation_id TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  id              INTEGER NOT NULL CHECK (id >= 1),
  device_id       TEXT NOT NULL,
  path            TEXT NOT NULL,
  pinned_at       INTEGER NOT NULL,
  text            TEXT NOT NULL,
  read_at         INTEGER NOT NULL,
  -- Set together once the document is unpinned, by the agent or the user.
  unpinned_at     INTEGER,
  unpinned_by     TEXT CHECK (unpinned_by IN ('agent', 'user')),
  told_at         INTEGER CHECK (told_at IS NULL OR unpinned_by = 'user'),
  CHECK ((unpinned_at IS NULL) = (unpinned_by IS NULL)),
  PRIMARY KEY (conversation_id, id)
) STRICT;
-- A file is pinned once at a time.
CREATE UNIQUE INDEX conversation_pins_pinned ON conversation_pins (conversation_id, device_id, path)
  WHERE unpinned_at IS NULL;

-- The messages saved for later, each in one list: a conversation's own, or
-- its project's, which the project's conversations share while the project
-- keeps them per project. Each one's text and files are one JSON document,
-- as a draft holds them.
CREATE TABLE saved_messages (
  id              TEXT PRIMARY KEY,
  conversation_id TEXT COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  project_id      TEXT REFERENCES projects (id) ON DELETE CASCADE,
  saved_at        INTEGER NOT NULL,
  document        TEXT NOT NULL,
  CHECK ((conversation_id IS NULL) != (project_id IS NULL))
) STRICT;
CREATE INDEX saved_messages_of_conversation ON saved_messages (conversation_id, saved_at);
CREATE INDEX saved_messages_of_project ON saved_messages (project_id, saved_at);

-- A message saved for later that a send took, with the turn the send became,
-- kept a day so the same send, or a save of it, sent again is known.
-- document: its text and files as saved_messages keeps them.
CREATE TABLE saved_sends (
  id              TEXT PRIMARY KEY,
  conversation_id TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  turn_id         TEXT NOT NULL,
  saved_at        INTEGER NOT NULL,
  document        TEXT NOT NULL,
  sent_at         INTEGER NOT NULL
) STRICT;
CREATE INDEX saved_sends_by_age ON saved_sends (sent_at);

-- A conversation's credential requests
-- (crates/backend-database/src/credential_requests.rs): an agent asks the
-- user for a credential of a name, its ask a JSON document, credential
-- request format 1, `{ reason, fields: [{ name, label, kind }], keep }`. A
-- request is gone once answered or declined, or once its command stops
-- waiting, and read once the user has opened the conversation with the
-- request waiting (the sidebar's yellow mark settles then).
CREATE TABLE credential_requests (
  id              TEXT PRIMARY KEY,
  conversation_id TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  name            TEXT NOT NULL,
  ask             TEXT NOT NULL,
  created_at      INTEGER NOT NULL,
  read            INTEGER NOT NULL DEFAULT 0 CHECK (read IN (0, 1))
) STRICT;
CREATE INDEX credential_requests_of_conversation ON credential_requests (conversation_id, created_at);

-- A conversation whose work a graceful shutdown began to interrupt, marked
-- before the work was aborted, which the next start resumes once
-- (`failures-and-recovery.md` § The unfinished turn): its root's running
-- turn, or with `root` 0 only its subagents', while the root rested.
CREATE TABLE interrupted_turns (
  conversation_id TEXT PRIMARY KEY COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  root INTEGER NOT NULL DEFAULT 1 CHECK (root IN (0, 1))
) STRICT;

-- The roots that compact while idle, shortly before their prompt cache
-- expires: when, the cache's lifetime and the tokens the request carried,
-- which the user's minimums are compared with. A row goes with its
-- conversation, and when its time came.
CREATE TABLE idle_compactions (
  conversation_id TEXT PRIMARY KEY COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  due_at          INTEGER NOT NULL,
  lifetime_ms     INTEGER NOT NULL CHECK (lifetime_ms > 0),
  carried         INTEGER NOT NULL CHECK (carried > 0)
) STRICT;

-- The conversations whose root's last turn failed until a time the vendor
-- named: the failure's record, that time and the account refused, none for an
-- entry without accounts. A row goes with its conversation, once the user acts
-- and once the failure has passed.
CREATE TABLE failure_waits (
  conversation_id TEXT PRIMARY KEY COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  error_id        TEXT NOT NULL,
  retry_at        INTEGER NOT NULL,
  account_id      TEXT
) STRICT;

-- Each share of a conversation or of one answer of it, behind its token,
-- the only key to it (`sharing.md` § Storage and routes): its owner, its
-- conversation, its kind, the answer's block for an answer's share, and when
-- its snapshot, in the conversation's database, was taken. A conversation
-- has at most one share of its own and one of each answer; its shares go
-- with it.
CREATE TABLE shares (
  token           TEXT PRIMARY KEY,
  user_id         TEXT NOT NULL REFERENCES users (id),
  conversation_id TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  kind            TEXT NOT NULL CHECK (kind IN ('conversation', 'answer', 'reply_block')),
  block_id        TEXT,
  -- A reply block's share: the tag of its line and its ID, which its
  -- plugin keeps.
  reply_block_tag TEXT,
  reply_block_id  TEXT,
  -- The conversation's title when the snapshot was taken; null while it
  -- was the placeholder. A reply block's share holds the title its
  -- component gave it.
  title           TEXT,
  taken_at        INTEGER NOT NULL,
  CHECK ((kind = 'answer') = (block_id IS NOT NULL)),
  CHECK ((kind = 'reply_block') = (reply_block_tag IS NOT NULL)),
  CHECK ((kind = 'reply_block') = (reply_block_id IS NOT NULL)),
  CHECK (kind <> 'reply_block' OR title IS NOT NULL)
) STRICT;
CREATE UNIQUE INDEX shares_of_conversation ON shares (conversation_id) WHERE kind = 'conversation';
CREATE UNIQUE INDEX shares_of_answer ON shares (conversation_id, block_id) WHERE kind = 'answer';
CREATE UNIQUE INDEX shares_of_reply_block ON shares (conversation_id, reply_block_tag, reply_block_id)
  WHERE kind = 'reply_block';

-- The files an agent published, each publication behind the key in its
-- address, the only key to it: its owner and the name the owner gave it. Its
-- id stays when its key is made anew.
CREATE TABLE publications (
  id         TEXT PRIMARY KEY,
  key        TEXT NOT NULL UNIQUE,
  user_id    TEXT NOT NULL REFERENCES users (id),
  name       TEXT NOT NULL,
  UNIQUE (user_id, name)
) STRICT;

-- Each version of a publication, the one with the highest number in use: when
-- it was published, the conversation that did, none for the user, the version
-- whose files it brought back, and its files, a JSON array of each one's path,
-- SHA-256, size and media type.
CREATE TABLE publication_versions (
  publication_id  TEXT NOT NULL REFERENCES publications (id) ON DELETE CASCADE,
  number          INTEGER NOT NULL CHECK (number >= 1),
  published_at    INTEGER NOT NULL,
  conversation_id TEXT,
  restores        INTEGER,
  files           TEXT NOT NULL,
  PRIMARY KEY (publication_id, number)
) STRICT, WITHOUT ROWID;

-- A conversation's deletion that has not reached its last step: its record
-- is gone, and a start finishes what is left (`storage.md` § Deleting a
-- conversation). The id is compared as the index compares it.
CREATE TABLE conversation_deletions (
  id         TEXT PRIMARY KEY COLLATE NOCASE,
  user_id    TEXT NOT NULL REFERENCES users (id),
  deleted_at INTEGER NOT NULL
) STRICT;

-- Records that make interrupted multi-step work discoverable. A Fork
-- reserves its destination's conversation id, compared as the index
-- compares it.
-- conversation_fork_operations.metadata: Fork metadata format 4, ForkMetadata
-- as JSON, whose attached devices are their devices and directories without
-- names and which holds the source's execution-context revision at the Fork
-- and its workflow (format 1 named the devices and held no revision, format 2
-- held no workflow, format 3 called them `attachedHosts`).
CREATE TABLE conversation_fork_operations (
  id        TEXT PRIMARY KEY COLLATE NOCASE,
  user_id   TEXT NOT NULL REFERENCES users (id),
  source_id TEXT NOT NULL,
  block_id  TEXT NOT NULL,
  metadata  TEXT NOT NULL
) STRICT;

CREATE TABLE managed_operations (
  device_id    TEXT NOT NULL REFERENCES devices (id),
  operation_id TEXT NOT NULL,
  base_version TEXT NOT NULL,
  phase        TEXT NOT NULL
                 CHECK (phase IN ('stopping', 'saving', 'rebuilding', 'booting', 'ready', 'failed')),
  error        TEXT,
  updated_at   INTEGER NOT NULL,
  PRIMARY KEY (device_id, operation_id)
) STRICT;

-- Providers: an API-key entry's sealed configuration, a subscription entry's
-- active account, a sealed secret per subscription account, and one
-- subscription entry per owner and family. The active account is not a
-- foreign key: removing an account clears it in the same transaction.
-- providers.config: provider configuration format 3, sealed.
CREATE TABLE providers (
  id                   TEXT PRIMARY KEY,
  owner_user_id        TEXT NOT NULL REFERENCES users (id),
  provider_type        TEXT NOT NULL,
  credential_kind      TEXT NOT NULL CHECK (credential_kind IN ('api_key', 'subscription')),
  label                TEXT NOT NULL,
  config               BLOB,
  active_credential_id TEXT,
  created_at           INTEGER NOT NULL,
  -- Which account each agent uses (providers.md § Account rotation); an
  -- API-key entry's is always manual.
  rotation             TEXT NOT NULL DEFAULT 'manual'
    CHECK (rotation IN ('manual', 'in_order', 'smart')
      AND (credential_kind = 'subscription' OR rotation = 'manual')),
  -- Whether the entry makes images when its provider can (providers.md
  -- § Provider management); on from the start.
  image_generation     INTEGER NOT NULL DEFAULT 1 CHECK (image_generation IN (0, 1)),
  -- The entry's place in its owner's list of Settings › Providers, which
  -- generated media try entries in (media.md § Which entry makes a call).
  position             INTEGER NOT NULL DEFAULT 0 CHECK (position >= 0),
  -- Whether the entry makes videos when its provider can (providers.md
  -- § Provider management); on from the start.
  video_generation     INTEGER NOT NULL DEFAULT 1 CHECK (video_generation IN (0, 1)),
  -- Whether the entry makes audio when its provider can; on from the
  -- start.
  audio_generation     INTEGER NOT NULL DEFAULT 1 CHECK (audio_generation IN (0, 1)),
  -- The prompt cache lifetime its requests ask for, whole minutes or hours
  -- such as '5m' or '1h'; null asks for none.
  cache_ttl            TEXT,
  -- Whether the entry's models use its vendor's own web search and X search
  -- when the vendor has them; on from the start.
  web_search           INTEGER NOT NULL DEFAULT 1 CHECK (web_search IN (0, 1)),
  x_search             INTEGER NOT NULL DEFAULT 1 CHECK (x_search IN (0, 1)),
  -- Whether those searches look at the images and watch the videos they
  -- find, when the vendor's can; on from the start.
  search_images        INTEGER NOT NULL DEFAULT 1 CHECK (search_images IN (0, 1)),
  search_videos        INTEGER NOT NULL DEFAULT 1 CHECK (search_videos IN (0, 1)),
  -- The owner's device the entry's requests go out from
  -- (crates/backend-user-shard/src/shard/device_requests.rs); null for the
  -- server. It names no row, so a device removed leaves it, and the entry's
  -- requests fail until another is chosen. Which families may name one is
  -- theirs to say (crates/provider-registry/src/families.rs).
  through_device_id    TEXT,
  -- Whether the entry's models read its CLI's own system prompt before
  -- Jush's, when its family has the choice; off from the start.
  cli_system_prompt    INTEGER NOT NULL DEFAULT 0 CHECK (cli_system_prompt IN (0, 1)),
  CHECK ((credential_kind = 'api_key') = (config IS NOT NULL)),
  CHECK (credential_kind = 'subscription' OR active_credential_id IS NULL)
) STRICT;
CREATE INDEX providers_owner ON providers (owner_user_id, position);
CREATE UNIQUE INDEX providers_one_subscription ON providers (owner_user_id, provider_type)
  WHERE credential_kind = 'subscription';

CREATE TABLE provider_credentials (
  provider_id  TEXT NOT NULL REFERENCES providers (id) ON DELETE CASCADE,
  id           TEXT NOT NULL,
  identity_key TEXT,
  label        TEXT NOT NULL,
  detail       TEXT,
  source       TEXT NOT NULL,
  -- The sealed secret document; none for a Claude Code account, whose
  -- sign-in its CLI keeps (providers.md § Subscription secrets).
  secret       BLOB,
  version      INTEGER NOT NULL CHECK (version >= 1),
  -- A quota snapshot, format 2, whose windows have a kind (format 1 named
  -- each window in English).
  quota        TEXT,
  updated_at   INTEGER NOT NULL,
  -- The account's place in its entry's list, which In Order follows.
  position     INTEGER NOT NULL DEFAULT 0 CHECK (position >= 0),
  -- The vendor refused the account's sign-in; a login of it clears this.
  signed_out   INTEGER NOT NULL DEFAULT 0 CHECK (signed_out IN (0, 1)),
  -- The machine of the account's own its sign-in is on, which a sign-in
  -- sets as it stores the account; none for an account on the Subscriptions
  -- machine, and for one whose secret the server keeps. A machine no
  -- account names and no sign-in holds is removed.
  machine_id   TEXT REFERENCES devices (id),
  PRIMARY KEY (provider_id, id)
) STRICT;
CREATE UNIQUE INDEX provider_credentials_identity ON provider_credentials (provider_id, identity_key)
  WHERE identity_key IS NOT NULL;
CREATE UNIQUE INDEX provider_credentials_machine ON provider_credentials (machine_id)
  WHERE machine_id IS NOT NULL;

-- The keys another server borrows an entry with: each one's SHA-256, and
-- once it was used, the server that used it last, by the host it gave, and
-- when.
CREATE TABLE provider_share_keys (
  token_hash  TEXT PRIMARY KEY,
  id          TEXT NOT NULL UNIQUE,
  provider_id TEXT NOT NULL REFERENCES providers (id) ON DELETE CASCADE,
  created_by  TEXT NOT NULL REFERENCES users (id),
  created_at  INTEGER NOT NULL,
  used_by     TEXT,
  used_at     INTEGER,
  CHECK ((used_by IS NULL) = (used_at IS NULL))
) STRICT;
CREATE INDEX provider_share_keys_provider ON provider_share_keys (provider_id, created_at);

CREATE TABLE model_catalogs (
  provider_id TEXT PRIMARY KEY REFERENCES providers (id) ON DELETE CASCADE,
  record      TEXT NOT NULL
) STRICT;

-- A model the vendor refused to an entry's key, or answered with another
-- model, answered_by, which the entry no longer offers while it holds that
-- key, named by the SHA-256 of the key: another key may be another account
-- the vendor still serves the model to.
CREATE TABLE retired_models (
  provider_id TEXT NOT NULL REFERENCES providers (id) ON DELETE CASCADE,
  key_digest  TEXT NOT NULL,
  model_id    TEXT NOT NULL,
  answered_by TEXT,
  retired_at  INTEGER NOT NULL,
  PRIMARY KEY (provider_id, key_digest, model_id)
) STRICT;

-- Usage and attachments; neither holds attachment bytes.
-- One row per vendor call. A row written before the ledger kept a call's
-- agent, turn, purpose, account, ids, hour-long cache write, outcome, quota
-- and start keeps null for them; a call the vendor reported no counts for
-- has null counts.
-- usage_ledger.quota: [{ kind, periodSeconds, scope, usedPercent, resetsAt }], format 1
CREATE TABLE usage_ledger (
  id                    TEXT PRIMARY KEY,
  user_id               TEXT NOT NULL REFERENCES users (id),
  conversation_id       TEXT NOT NULL,
  -- Null for a request outside a session, such as a title.
  agent                 INTEGER CHECK (agent >= 0),
  turn_id               TEXT,
  purpose               TEXT CHECK (purpose IN ('turn', 'compaction', 'title', 'suggested_replies', 'image', 'video', 'audio')),
  provider_id           TEXT NOT NULL,
  -- Null for an API key.
  account_id            TEXT,
  model_id              TEXT NOT NULL,
  request_id            TEXT,
  vendor_id             TEXT,
  input_tokens          INTEGER,
  output_tokens         INTEGER,
  cache_read_tokens     INTEGER,
  cache_write_tokens    INTEGER,
  cache_write_1h_tokens INTEGER,
  -- 'answered', 'cancelled' or the failure code of a refused call.
  outcome               TEXT,
  quota                 TEXT,
  started_at            INTEGER,
  ended_at              INTEGER NOT NULL,
  -- The seconds of video or audio the call made, as its file states them;
  -- null for any other call or when nothing was made.
  media_seconds         REAL CHECK (media_seconds >= 0),
  -- What the vendor said the call cost, in the currency it names, never
  -- converted; null when it said nothing in a documented unit.
  cost                  REAL CHECK (cost >= 0),
  cost_currency         TEXT CHECK (cost_currency IN ('usd', 'cny')),
  -- What each kind of the call's tokens would cost on the vendor's API, in
  -- dollars, fixed as the row is written; all four null when the model has
  -- no price for a kind the call used. Their reader refuses a row that
  -- sets some of them only, since a migration adds no table CHECK.
  api_price_input       REAL CHECK (api_price_input >= 0),
  api_price_cache_write REAL CHECK (api_price_cache_write >= 0),
  api_price_cache_read  REAL CHECK (api_price_cache_read >= 0),
  api_price_output      REAL CHECK (api_price_output >= 0),
  -- Hashes of the system prompt and of the tool definitions the request
  -- sent; null for a request outside a session.
  system_hash           TEXT,
  tools_hash            TEXT,
  -- A turn call's number among its agent's turn calls, from 1, whether its
  -- agent answered a compaction since its previous one, and why it missed
  -- the cache, judged as it is written by how much less of the cache it
  -- read than its previous call; null for every other row.
  call_number           INTEGER CHECK (call_number >= 1),
  after_compaction      INTEGER CHECK (after_compaction IN (0, 1)),
  miss                  TEXT CHECK (miss IN ('model_changed', 'tools_changed', 'system_prompt_changed', 'cache_expired', 'not_cached')),
  -- The SHA-256 of the video a video call made, in hex; null for any other
  -- call, and for a video call written before the ledger kept it.
  media_digest          TEXT,
  -- Attribution at the time of the call survives changes to the roster.
  own_lifetime TEXT,
  home_id TEXT,
  home_lifetime TEXT,
  home_number INTEGER CHECK (home_number >= 1),
  member_profile TEXT,
  CHECK ((cost IS NULL) = (cost_currency IS NULL))
) STRICT;
CREATE INDEX usage_ledger_user ON usage_ledger (user_id, ended_at);
CREATE INDEX usage_ledger_home ON usage_ledger (home_lifetime, ended_at) WHERE home_lifetime IS NOT NULL;
-- A video's call by the video it made.
CREATE INDEX usage_ledger_media_digest ON usage_ledger (media_digest) WHERE media_digest IS NOT NULL;
-- A conversation's rows by their end: its first call and its last hour.
CREATE INDEX usage_ledger_conversation ON usage_ledger (conversation_id, own_lifetime, ended_at);
-- An agent's rows, newest last: its previous call and its recent calls.
CREATE INDEX usage_ledger_agent ON usage_ledger (conversation_id, own_lifetime, agent);
-- An agent's turn calls that wrote the cache, newest last by model: the
-- latest such write a new call's cache miss is judged by.
CREATE INDEX usage_ledger_cache_writes ON usage_ledger (conversation_id, agent, model_id)
  WHERE call_number IS NOT NULL AND cache_write_tokens > 0;
-- A turn's rows: what each turn of a page of a transcript cost.
CREATE INDEX usage_ledger_turn ON usage_ledger (conversation_id, turn_id)
  WHERE turn_id IS NOT NULL;

-- Each conversation's cost as its ledger rows are written, per agent and,
-- with a null agent, for its rows of no agent (`usage.rs` § A
-- conversation's cost): the counts, the prices, each null while no row had
-- one, and the number of turn calls.
CREATE TABLE usage_costs (
  conversation_id    TEXT NOT NULL,
  agent              INTEGER CHECK (agent >= 0),
  input_tokens       INTEGER NOT NULL CHECK (input_tokens >= 0),
  cache_write_tokens INTEGER NOT NULL CHECK (cache_write_tokens >= 0),
  cache_read_tokens  INTEGER NOT NULL CHECK (cache_read_tokens >= 0),
  output_tokens      INTEGER NOT NULL CHECK (output_tokens >= 0),
  price_total        REAL CHECK (price_total >= 0),
  price_input        REAL CHECK (price_input >= 0),
  price_cache_write  REAL CHECK (price_cache_write >= 0),
  price_cache_read   REAL CHECK (price_cache_read >= 0),
  price_output       REAL CHECK (price_output >= 0),
  calls              INTEGER NOT NULL CHECK (calls >= 0),
  -- Null for the conversation's own totals. A member's calls also
  -- contribute to its home, under the binding that paid for them.
  home_lifetime      TEXT,
  member_profile     TEXT
) STRICT;
CREATE UNIQUE INDEX usage_costs_by_agent ON usage_costs
  (conversation_id, ifnull(home_lifetime, ''), ifnull(agent, -1), ifnull(member_profile, ''));

-- The media jobs vendors took for the calls of `jush image`, `jush video`
-- and `jush audio`, each followed to its end across restarts
-- (`crates/backend-database/src/media_jobs.rs`): written with the vendor's
-- id of the job, ended with its file in the user's blobs or why it failed,
-- and deleted when its call collects it, or with its conversation. A call
-- the runner sends again after a restart finds its jobs by its id, in the
-- order it asked for them.
-- media_jobs.usage: the call's open usage ledger row, format 1
-- media_jobs.follow: { vendor, label, manages, answer }, format 1
-- media_jobs.made: what the call answers besides the file, format 1
-- media_jobs.refusal: the port's media refusal, format 1
CREATE TABLE media_jobs (
  call_id         TEXT NOT NULL,
  ordinal         INTEGER NOT NULL CHECK (ordinal >= 0),
  conversation_id TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  kind            TEXT NOT NULL CHECK (kind IN ('image', 'video', 'audio')),
  vendor_job      TEXT NOT NULL,
  asked_at        INTEGER NOT NULL,
  usage           TEXT NOT NULL,
  follow          TEXT NOT NULL,
  status          TEXT NOT NULL CHECK (status IN ('running', 'made', 'failed', 'cancelled')),
  blob            TEXT,
  made            TEXT,
  refusal         TEXT,
  PRIMARY KEY (call_id, ordinal),
  CHECK ((status = 'made') = (blob IS NOT NULL AND made IS NOT NULL)),
  CHECK ((status = 'failed') = (refusal IS NOT NULL))
) STRICT;
CREATE INDEX media_jobs_of_conversation ON media_jobs (conversation_id);
-- The running jobs, which a backend that starts follows.
CREATE INDEX media_jobs_running ON media_jobs (status) WHERE status = 'running';

CREATE TABLE attachments (
  id         TEXT PRIMARY KEY,
  user_id    TEXT NOT NULL REFERENCES users (id),
  media_type TEXT NOT NULL,
  size_bytes INTEGER NOT NULL,
  sha256     TEXT NOT NULL,
  snippet    TEXT,
  created_at INTEGER NOT NULL
) STRICT;

-- The server's own settings, which its master and administrators change:
-- one row, absent until one is changed. `upgrade_channel` names the releases
-- Settings › Updates offers.
CREATE TABLE server_settings (
  id              INTEGER PRIMARY KEY CHECK (id = 1),
  -- The channel an administrator chose in Settings › Updates; none keeps the installation's.
  upgrade_channel TEXT CHECK (upgrade_channel IN ('beta', 'canary')),
  -- Whether every user uses the master's providers, which the master chooses in Settings › Users.
  instance_mode   TEXT NOT NULL DEFAULT 'isolated' CHECK (instance_mode IN ('shared', 'isolated')),
  -- Whether a check that finds a newer release gets it ready at once, which an administrator turns on in Settings › Updates.
  prepare_ahead   INTEGER NOT NULL DEFAULT 0 CHECK (prepare_ahead IN (0, 1)),
  -- How Clouds are isolated, which the master chooses in Settings › Cloud.
  isolation       TEXT NOT NULL DEFAULT 'simple' CHECK (isolation IN ('simple', 'gvisor')),
  -- What Clouds reach, which the master chooses in Settings › Cloud.
  network_policy  TEXT NOT NULL DEFAULT 'internetOnly'
    CHECK (network_policy IN ('noNetwork', 'developerServices', 'internetOnly', 'internetAndPrivateNetwork', 'custom')),
  -- What Custom allows, kept while another policy is chosen: its groups, and the domains and addresses
  -- as a JSON array of the strings the master wrote.
  custom_internet INTEGER NOT NULL DEFAULT 1 CHECK (custom_internet IN (0, 1)),
  custom_private_network INTEGER NOT NULL DEFAULT 0 CHECK (custom_private_network IN (0, 1)),
  custom_developer_services INTEGER NOT NULL DEFAULT 0 CHECK (custom_developer_services IN (0, 1)),
  custom_allowed  TEXT NOT NULL DEFAULT '[]',
  -- How long the server keeps its log and how much of it at most, which an
  -- administrator sets in Settings › Storage.
  log_keep_days   INTEGER NOT NULL DEFAULT 14 CHECK (log_keep_days BETWEEN 1 AND 365),
  log_max_bytes   INTEGER NOT NULL DEFAULT 2147483648 CHECK (log_max_bytes > 0),
  -- Where a new sign-in of a subscription account runs that connects from
  -- the server, which the master chooses in Settings › Cloud: on the one
  -- Subscriptions machine, or on a machine of the account's own. A sign-in
  -- through a proxy always gets one of its own.
  subscription_machines TEXT NOT NULL DEFAULT 'shared'
    CHECK (subscription_machines IN ('shared', 'per_account')),
  -- Whether startup extraction of legacy in-tree subagents (`nodes.number > 0`)
  -- has completed cleanly across all conversation databases.
  legacy_subagents_extracted INTEGER NOT NULL DEFAULT 0 CHECK (legacy_subagents_extracted IN (0, 1)),
  -- Only an upgrade with unproven assignments needs the receipt check.
  legacy_delegations_checked INTEGER NOT NULL DEFAULT 1 CHECK (legacy_delegations_checked IN (0, 1))
) STRICT;

-- A conversation's workflow-defined task board (`crates/backend-database/src/board.rs`),
-- isolated by `(conversation_id, workflow_id)`. `sort_json` is how the user
-- sorted it, null for the order of its rows' positions.
CREATE TABLE conversation_boards (
  conversation_id TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  workflow_id     TEXT NOT NULL,
  schema_json     TEXT NOT NULL,
  updated_at      INTEGER NOT NULL,
  sort_json       TEXT,
  PRIMARY KEY (conversation_id, workflow_id)
) STRICT;

CREATE TABLE conversation_board_rows (
  conversation_id TEXT NOT NULL COLLATE NOCASE,
  workflow_id     TEXT NOT NULL,
  row_key         TEXT NOT NULL,
  position        INTEGER NOT NULL CHECK (position >= 1),
  cells_json      TEXT NOT NULL,
  updated_at      INTEGER NOT NULL,
  updated_by_node TEXT,
  PRIMARY KEY (conversation_id, workflow_id, row_key),
  FOREIGN KEY (conversation_id, workflow_id) REFERENCES conversation_boards (conversation_id, workflow_id) ON DELETE CASCADE
) STRICT;
CREATE INDEX conversation_board_rows_order ON conversation_board_rows (conversation_id, workflow_id, position);

-- A project's shared workflow-defined task board in worker pool mode, isolated
-- by `(project_id, workflow_id)`. `sort_json` is as in `conversation_boards`.
CREATE TABLE project_boards (
  project_id  TEXT NOT NULL REFERENCES projects (id) ON DELETE CASCADE,
  workflow_id TEXT NOT NULL,
  schema_json TEXT NOT NULL,
  updated_at  INTEGER NOT NULL,
  sort_json   TEXT,
  PRIMARY KEY (project_id, workflow_id)
) STRICT;

CREATE TABLE project_board_rows (
  project_id      TEXT NOT NULL,
  workflow_id     TEXT NOT NULL,
  row_key         TEXT NOT NULL,
  position        INTEGER NOT NULL CHECK (position >= 1),
  cells_json      TEXT NOT NULL,
  updated_at      INTEGER NOT NULL,
  updated_by_node TEXT,
  PRIMARY KEY (project_id, workflow_id, row_key),
  FOREIGN KEY (project_id, workflow_id) REFERENCES project_boards (project_id, workflow_id) ON DELETE CASCADE
) STRICT;
CREATE INDEX project_board_rows_order ON project_board_rows (project_id, workflow_id, position);

-- A conversation can leave and rejoin a team between rounds. Neither
-- that nor a reused conversation ID may bring an old address back to life.
CREATE TABLE conversation_roles (
  conversation_id TEXT PRIMARY KEY COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  lifetime TEXT NOT NULL DEFAULT (lower(hex(randomblob(16)))),
  revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
  round INTEGER NOT NULL DEFAULT 0 CHECK (round >= 0),
  reply_generation INTEGER NOT NULL DEFAULT 1 CHECK (reply_generation >= 1),
  stopped INTEGER NOT NULL DEFAULT 0 CHECK (stopped IN (0, 1)),
  -- A failure remains visible in history after its timer loses authority.
  retired_failure TEXT
) STRICT;
CREATE TRIGGER conversation_lifetime AFTER INSERT ON conversations BEGIN
  -- Totals are a cache of the current lifetime. Never erase the ledger or
  -- the charges attributed to another conversation.
  DELETE FROM usage_costs WHERE conversation_id = NEW.id;
  INSERT INTO conversation_roles (conversation_id) VALUES (NEW.id);
END;

-- A binding can have no assignment at all (started_at is null). A loan
-- or a per-assignment profile must not overwrite the private settings.
CREATE TABLE subagent_conversations (
  conversation_id         TEXT PRIMARY KEY COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  root_conversation_id    TEXT COLLATE NOCASE REFERENCES conversations (id) ON DELETE SET NULL,
  private_parent_id       TEXT COLLATE NOCASE REFERENCES conversations (id) ON DELETE SET NULL,
  project_id              TEXT COLLATE NOCASE REFERENCES projects (id) ON DELETE SET NULL,
  workflow_id             TEXT,
  home_kind               TEXT NOT NULL CHECK (home_kind IN ('native', 'adopted', 'independent', 'unproven')),
  private_profile         TEXT,
  own_model               TEXT,
  number                  INTEGER NOT NULL CHECK (number >= 1),
  private_origin          TEXT,
  forked_from_number      INTEGER CHECK (forked_from_number >= 1),
  profile                 TEXT,
  can_spawn               INTEGER NOT NULL DEFAULT 0 CHECK (can_spawn IN (0, 1)),
  web_search              INTEGER NOT NULL DEFAULT 1 CHECK (web_search IN (0, 1)),
  context_limit           INTEGER CHECK (context_limit >= 1),
  instructions            TEXT,
  started_at              INTEGER,
  ended_at                INTEGER,
  outcome                 TEXT CHECK (outcome IN ('completed', 'aborted', 'error')),
  error                   TEXT,
  CHECK (started_at IS NOT NULL OR ended_at IS NULL),
  CHECK ((ended_at IS NULL) = (outcome IS NULL)),
  CHECK (error IS NULL OR outcome = 'error')
) STRICT;
CREATE UNIQUE INDEX subagent_conversations_root_number
  ON subagent_conversations (root_conversation_id, number)
  WHERE root_conversation_id IS NOT NULL;
CREATE INDEX subagent_conversations_project_number
  ON subagent_conversations (project_id, number)
  WHERE project_id IS NOT NULL;
CREATE INDEX subagent_conversations_project_workflow
  ON subagent_conversations (project_id, workflow_id, ended_at, number)
  WHERE project_id IS NOT NULL;
CREATE INDEX subagent_conversations_private_parent
  ON subagent_conversations (private_parent_id) WHERE private_parent_id IS NOT NULL;
CREATE INDEX subagent_conversations_live
  ON subagent_conversations (ended_at)
  WHERE started_at IS NOT NULL AND ended_at IS NULL;

-- Only actual enrollments, never a match on workflow alone. Closing
-- the pool retires all of its enrollments before the next activation.
CREATE TABLE pool_enrollments (
  conversation_id TEXT PRIMARY KEY COLLATE NOCASE REFERENCES subagent_conversations (conversation_id) ON DELETE CASCADE,
  profile TEXT
) STRICT;
CREATE TRIGGER conversation_authority AFTER UPDATE OF workspace_id, target_project_id,
  workflow_kind, workflow_id, workflow_worktree ON conversations
WHEN OLD.workspace_id IS NOT NEW.workspace_id OR (
  NOT EXISTS (SELECT 1 FROM subagent_conversations WHERE conversation_id = NEW.id)
  AND (OLD.target_project_id IS NOT NEW.target_project_id OR OLD.workflow_kind != NEW.workflow_kind
    OR OLD.workflow_id IS NOT NEW.workflow_id OR OLD.workflow_worktree != NEW.workflow_worktree))
BEGIN
  UPDATE conversation_roles SET revision = revision + 1 WHERE conversation_id = NEW.id;
END;
CREATE TRIGGER member_project AFTER UPDATE OF project_id ON subagent_conversations
WHEN OLD.project_id IS NOT NEW.project_id BEGIN
  UPDATE conversation_roles SET revision = revision + 1 WHERE conversation_id = NEW.conversation_id;
  UPDATE running_jobs SET delegation = 'expired' WHERE conversation_id = NEW.conversation_id;
END;
CREATE VIEW members AS
  WITH bindings AS (
    SELECT sc.*, cr.lifetime, cr.revision, cr.round, cr.reply_generation, cr.stopped,
           e.conversation_id IS NOT NULL AS enrolled,
           (WITH RECURSIVE path(id) AS (
              SELECT sc.conversation_id UNION
              SELECT m.private_parent_id FROM path JOIN subagent_conversations m ON m.conversation_id = path.id
               WHERE m.private_parent_id IS NOT NULL
                 AND NOT EXISTS (SELECT 1 FROM pool_enrollments w WHERE w.conversation_id = path.id)
            ) SELECT id FROM path WHERE NOT EXISTS (SELECT 1 FROM subagent_conversations m WHERE m.conversation_id = path.id)
                 OR EXISTS (SELECT 1 FROM pool_enrollments w WHERE w.conversation_id = path.id)) AS private_root,
           CASE WHEN e.conversation_id IS NULL THEN sc.private_profile ELSE e.profile END AS default_profile,
           CASE WHEN e.conversation_id IS NULL THEN sc.workflow_id ELSE p.pool_workflow_id END AS effective_workflow_id
      FROM subagent_conversations sc JOIN conversation_roles cr USING (conversation_id)
      LEFT JOIN pool_enrollments e USING (conversation_id)
      LEFT JOIN projects p ON p.id = sc.project_id
  )
  SELECT bindings.*, CASE WHEN started_at IS NULL THEN default_profile ELSE profile END AS effective_profile
    FROM bindings;

-- A return address outlives its caller's current assignment. The initial
-- message stays here until the assignment ends. A direct round has no
-- caller; an unproven legacy address is for inspection only.
CREATE TABLE subagent_rounds (
  conversation_id TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  round           INTEGER NOT NULL CHECK (round >= 1),
  caller_id       TEXT COLLATE NOCASE REFERENCES conversations (id) ON DELETE SET NULL,
  caller_round    INTEGER CHECK (caller_round >= 1),
  origin          TEXT,
  first_input     TEXT,
  prompt          TEXT,
  source          TEXT NOT NULL CHECK (source IN ('dispatch', 'direct', 'wake', 'unproven')),
  PRIMARY KEY (conversation_id, round)
) STRICT;
CREATE INDEX subagent_rounds_by_caller ON subagent_rounds (caller_id, caller_round)
  WHERE caller_id IS NOT NULL;

-- A runner can repeat an invocation while its job is outstanding. One job
-- can issue several commands, even from the very same shell call.
CREATE TABLE delegation_receipts (
  job_id          TEXT NOT NULL REFERENCES running_jobs (job_id) ON DELETE CASCADE,
  invocation_id   TEXT NOT NULL,
  -- Deleting the target must not let a retry create its replacement.
  target_id       TEXT NOT NULL COLLATE NOCASE,
  number          INTEGER,
  operation       TEXT NOT NULL CHECK (operation IN ('spawn', 'reopen', 'appending', 'append', 'abort', 'move')),
  target_round    INTEGER CHECK (target_round >= 1),
  arguments       TEXT,
  result          TEXT,
  CHECK ((number IS NULL) = (operation = 'move')),
  CHECK ((arguments IS NOT NULL) = (operation = 'move')),
  CHECK ((result IS NOT NULL) = (operation = 'move')),
  PRIMARY KEY (job_id, invocation_id)
) STRICT;
