-- What Jush's server keeps of a user for the web app, `product.sqlite` beside
-- the user's core (`crates/backend-product-store/src/lib.rs`): the list of
-- conversations, the preferences, what only the server knows of a device and
-- the port forwards.
-- A device and a conversation are the core's, whose database no key here can
-- name.

-- The web app's preferences, one row of JSON; none until the first is saved.
CREATE TABLE web_preferences (
  id          INTEGER PRIMARY KEY CHECK (id = 1),
  preferences TEXT NOT NULL
) STRICT;

-- Each of the user's devices beside the core's record of it: how it came to
-- be, and what only the server keeps of it (`devices.rs`).
CREATE TABLE devices (
  id          TEXT PRIMARY KEY,
  origin      TEXT NOT NULL CHECK (origin IN ('paired', 'cloud')),
  -- When it was paired; when it was first used, for one nobody paired.
  added_at    INTEGER NOT NULL,
  -- The logo of a paired device's system, and its number among the user's
  -- devices of that logo; null before its runner first connected.
  logo        TEXT,
  mark_number INTEGER CHECK (mark_number >= 1),
  -- Whether it is revoked once it has been offline for a while.
  ephemeral   INTEGER NOT NULL DEFAULT 0 CHECK (ephemeral IN (0, 1)),
  -- When the Cloud last completed a boot; null before the first, and for a
  -- paired device.
  booted_at   INTEGER,
  -- What Jush keeps on it, as its runner last measured, JSON, the web
  -- contract's `DeviceStorageReport`; null before its runner first measured.
  storage     TEXT,
  CHECK ((logo IS NULL) = (mark_number IS NULL))
) STRICT;

CREATE UNIQUE INDEX devices_one_cloud ON devices (origin) WHERE origin = 'cloud';

-- The user's port forwards between their devices, which the core runs
-- (`port_forwards.rs`).
CREATE TABLE port_forwards (
  id                TEXT PRIMARY KEY,
  listen_device_id  TEXT NOT NULL REFERENCES devices (id),
  listen_port       INTEGER NOT NULL CHECK (listen_port BETWEEN 1 AND 65535),
  -- Null until the user chose the device it connects on.
  connect_device_id TEXT REFERENCES devices (id),
  connect_address   TEXT NOT NULL,
  enabled           INTEGER NOT NULL CHECK (enabled IN (0, 1)),
  created_at        INTEGER NOT NULL
) STRICT;

CREATE INDEX port_forwards_order ON port_forwards (created_at);

CREATE TABLE workspaces (
  id         TEXT PRIMARY KEY,
  -- Its name; null while it keeps the one an account starts with.
  name       TEXT CHECK (name <> ''),
  icon       TEXT NOT NULL,
  color      TEXT NOT NULL,
  sort_order INTEGER NOT NULL,
  created_at INTEGER NOT NULL
) STRICT;

CREATE INDEX workspaces_order ON workspaces (sort_order);

CREATE TABLE projects (
  id           TEXT PRIMARY KEY,
  workspace_id TEXT NOT NULL REFERENCES workspaces (id),
  device_id    TEXT NOT NULL,
  path         TEXT NOT NULL,
  sort_order   INTEGER NOT NULL,
  created_at   INTEGER NOT NULL,
  -- The model settings the project's next conversation starts with, as the
  -- user last chose them there, as JSON; null before the first choice.
  last_model   TEXT,
  -- Whose list a message saved for later in one of its conversations joins:
  -- the conversation's own, or the project's, which all of them share.
  saved_scope  TEXT NOT NULL DEFAULT 'conversation' CHECK (saved_scope IN ('conversation', 'project')),
  -- When the user deleted it; null for a project in the sidebar.
  deleted_at   INTEGER
) STRICT;

CREATE INDEX projects_order ON projects (sort_order);

CREATE UNIQUE INDEX projects_directory ON projects (workspace_id, device_id, path);

-- The linked worktrees of the repository at a project's directory, by git's
-- name of each and its directory, as the project's device last reported them,
-- with each it reported before that a conversation works in.
CREATE TABLE directory_worktrees (
  device_id     TEXT NOT NULL,
  path          TEXT NOT NULL,
  name          TEXT NOT NULL,
  worktree_path TEXT NOT NULL,
  PRIMARY KEY (device_id, path, worktree_path)
) STRICT;

CREATE INDEX directory_worktrees_path ON directory_worktrees (device_id, worktree_path);

CREATE TABLE conversations (
  id                 TEXT PRIMARY KEY COLLATE NOCASE,
  workspace_id       TEXT NOT NULL REFERENCES workspaces (id),
  -- Empty exactly while title_origin is 'placeholder', a title that holds no
  -- words.
  title              TEXT NOT NULL,
  title_origin       TEXT NOT NULL CHECK (title_origin IN ('placeholder', 'message', 'generated', 'user')),
  -- When it was archived; null while it is not.
  archived_at        INTEGER,
  pinned             INTEGER NOT NULL CHECK (pinned IN (0, 1)),
  sort_order         INTEGER NOT NULL,
  -- The output revision the user last acknowledged.
  read_revision      INTEGER NOT NULL DEFAULT 0 CHECK (read_revision >= 0),
  -- A turn the user is to hear of or an explicit notification. The
  -- revision a read acknowledges counts saved output and notifications.
  unread_revision    INTEGER NOT NULL DEFAULT 0 CHECK (unread_revision >= 0),
  unread_failed      INTEGER NOT NULL DEFAULT 0 CHECK (unread_failed IN (0, 1)),
  notified           INTEGER NOT NULL DEFAULT 0 CHECK (notified >= 0),
  -- When the newest wait for the user that the user has read was said; null
  -- before the first.
  waits_read_at      INTEGER,
  CHECK ((title = '') = (title_origin = 'placeholder'))
) STRICT;

CREATE INDEX conversations_sidebar ON conversations (archived_at, pinned, sort_order);

CREATE INDEX conversations_of_workspace ON conversations (workspace_id);

CREATE TABLE conversation_drafts (
  conversation_id TEXT PRIMARY KEY COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  revision        INTEGER NOT NULL CHECK (revision >= 1),
  document        TEXT NOT NULL,
  -- The revision of the messages saved for later that the conversation shows.
  saved_revision  INTEGER NOT NULL CHECK (saved_revision >= 0),
  updated_at      INTEGER NOT NULL
) STRICT;

CREATE TABLE conversation_suggested_replies (
  id               INTEGER PRIMARY KEY,
  conversation_id  TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  block_id         TEXT NOT NULL,
  answered_at      INTEGER NOT NULL,
  -- The small model that answered, a hash of the instruction it read and its
  -- whole answer; null on a row a release before them kept.
  provider_id      TEXT,
  model            TEXT,
  instruction_hash TEXT,
  response         TEXT,
  replies          TEXT NOT NULL,
  -- The reply the user last took, by its place in replies, and how.
  used_reply       INTEGER,
  used_as          TEXT CHECK (used_as IN ('sent', 'edited')),
  used_at          INTEGER
) STRICT;

CREATE INDEX conversation_suggested_replies_latest ON conversation_suggested_replies (conversation_id, id);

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

CREATE TABLE saved_sends (
  id              TEXT PRIMARY KEY,
  conversation_id TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  turn_id         TEXT NOT NULL,
  saved_at        INTEGER NOT NULL,
  document        TEXT NOT NULL,
  sent_at         INTEGER NOT NULL
) STRICT;

CREATE INDEX saved_sends_by_age ON saved_sends (sent_at);

-- A project can disappear into another. Its directory alone no longer
-- identifies the destination after a rename. Keep the redirect in the
-- product transaction until the index has followed it.
CREATE TABLE project_merges (
  source TEXT PRIMARY KEY,
  destination TEXT NOT NULL
) STRICT;

-- Only an explicit workspace move takes private members with a root.
-- A later directory lookup cannot distinguish that move from a cd.
CREATE TABLE member_moves (
  member TEXT PRIMARY KEY COLLATE NOCASE,
  destination TEXT
) STRICT;
