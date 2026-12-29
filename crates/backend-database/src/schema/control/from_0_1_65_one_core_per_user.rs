//! From the control schema that held every user's records to the one that
//! holds only what the server needs above its users' cores.
//!
//! Each user's records leave for `users/<id>/core.sqlite`, with no column
//! naming the user. The user's conversation databases follow to
//! `users/<id>/conversations/` and the search index to
//! `users/<id>/search.sqlite`. The blobs stay in the object store, in the
//! namespace each user has.
//!
//! What the web app's list shows of the conversations, with the workspaces,
//! the projects and what the user wrote and did not send, leaves for
//! `users/<id>/product.sqlite`, which the server keeps beside the core. The core
//! keeps the directory a conversation works in, in place of its project, and
//! that one that was archived is released. The preferences only the web app
//! reads leave for the same database, and the locale the user's browser
//! reported is also the one commands run in.
//!
//! A device becomes, to the core, an id with a name and what its runner last
//! reported; how the user came to have it, its mark and when a Cloud booted
//! leave for the same database too. The user's Cloud is such a device, drawn
//! here for a user whose conversations are on a Cloud that never booted, and a
//! conversation on it works in a directory there: its own, below the Cloud's
//! `sessions`, for one that named none.
//!
//! The devices attached to a conversation, with their directories, become a
//! value of the server's devices plugin; the core keeps that the conversation
//! reached them. The user's port forwards leave for the server's database.
//! The machines that run the CLIs of subscription accounts stay the server's:
//! which they are and the proxy one connects through is in the control
//! database, and the core that holds one knows it as a device that runs
//! accounts alone. An account names the device its sign-in is on, which was
//! the Subscriptions machine for one that named none. What each device keeps
//! for Jush, and the rules for it, leave for `product.sqlite`.
//!
//! The user's credentials become the values and secrets of the server's
//! credentials plugin, each one's values sealed again for the plugin's
//! secret; their requests, whose commands ended with the server, go.
//!
//! The user's schedules become the values and secrets of the server's
//! schedules plugin: each one with its latest runs and the counts its next
//! run reads, the calls of its URL that wait for a run, their bodies kept as
//! blobs, and its URL's secret, sealed again for the plugin's secret.
//!
//! Each conversation's card that asks the user to turn notifications on
//! becomes a value of the server's notifications plugin, the user's personal
//! instructions one of its instructions plugin, and each conversation's pinned
//! documents one of its pins plugin. The workflow each conversation chose, with
//! its task board, the last choices and the workflows kept of each directory
//! become values of its workflows plugin. The wakes that messages between
//! conversations asked for become values of its conversations plugin.
//!
//! Each database is written under another name and takes its own name when it
//! is whole. The control database commits last, so a start that stops anywhere
//! runs the step again: it writes each user's databases anew and moves the
//! files it has not moved.

use std::collections::BTreeMap;
use std::path::Path;

use base64::Engine as _;
use jush_core_store::devices::new_device_id;
use jush_shared_types::Timestamp;
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension as _, Transaction, params, params_from_iter};
use sha2::{Digest as _, Sha256};

use super::super::{ControlSteps, Migration, corrupt, corrupt_text};

pub(super) const MIGRATION: Migration = Migration::Code(control_from_0_1_65_one_core_per_user);

/// The schema of a core's database as this step writes it.
const CORE_SCHEMA: &str = include_str!("core_at_one_core_per_user.sql");
const SUBAGENTS: &str = include_str!("subagents_at_one_core_per_user.sql");
const WORKFLOWS: &str = include_str!("workflows_at_one_core_per_user.sql");

/// The schema of the database of what the server keeps for the web app, as
/// this step writes it.
const PRODUCT_SCHEMA: &str = include_str!("product_at_one_core_per_user.sql");

/// A conversation of the user, in a condition on a table's `conversation_id`.
const OF_CONVERSATIONS: &str = "conversation_id IN (SELECT id FROM conversations WHERE user_id = ?1)";
/// A provider entry of the user, in a condition on a table's `provider_id`.
const OF_PROVIDERS: &str = "provider_id IN (SELECT id FROM providers WHERE owner_user_id = ?1)";
/// A device of the user, in a condition on a table's `device_id`.
const OF_DEVICES: &str = "device_id IN (SELECT id FROM devices WHERE user_id = ?1)";
/// The row of the user, in a condition on a table's `user_id`.
const OF_USER: &str = "user_id = ?1";

/// The database of a user's that takes a table's rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Keeper {
    Core,
    Product,
    /// Each takes the columns its own table has.
    Both,
}

/// The tables a user's databases take, each before those that name it, with
/// the condition that picks the rows of the user `?1`.
const TABLES: &[(&str, Keeper, &str)] = &[
    ("user_preferences", Keeper::Core, OF_USER),
    ("user_subagents", Keeper::Core, OF_USER),
    ("subagent_profiles", Keeper::Core, OF_USER),
    ("devices", Keeper::Both, OF_USER),
    ("workspaces", Keeper::Product, OF_USER),
    ("projects", Keeper::Product, OF_USER),
    ("port_forwards", Keeper::Product, OF_USER),
    ("user_plugins", Keeper::Core, OF_USER),
    ("user_plugin_features", Keeper::Core, OF_USER),
    ("plugin_values", Keeper::Core, OF_USER),
    ("plugin_directories", Keeper::Core, OF_USER),
    ("plugin_secrets", Keeper::Core, OF_USER),
    // A client an issuer gave the whole server: each core keeps using it.
    ("plugin_oauth_clients", Keeper::Core, "?1 = ?1"),
    ("conversations", Keeper::Both, OF_USER),
    ("running_jobs", Keeper::Core, OF_CONVERSATIONS),
    ("failure_waits", Keeper::Core, OF_CONVERSATIONS),
    ("subagent_conversations", Keeper::Core, OF_CONVERSATIONS),
    ("subagent_rounds", Keeper::Core, OF_CONVERSATIONS),
    ("delegation_receipts", Keeper::Core,
        "job_id IN (SELECT job_id FROM running_jobs JOIN conversations ON id = conversation_id WHERE user_id = ?1)"),
    ("conversation_devices", Keeper::Core, OF_CONVERSATIONS),
    ("conversation_work", Keeper::Core, OF_CONVERSATIONS),
    ("plugin_reports", Keeper::Core, OF_CONVERSATIONS),
    ("conversation_drafts", Keeper::Product, OF_CONVERSATIONS),
    ("conversation_suggested_replies", Keeper::Product, OF_CONVERSATIONS),
    (
        "saved_messages",
        Keeper::Product,
        "conversation_id IN (SELECT id FROM conversations WHERE user_id = ?1)
         OR project_id IN (SELECT id FROM projects WHERE user_id = ?1)",
    ),
    ("saved_sends", Keeper::Product, OF_CONVERSATIONS),
    ("interrupted_turns", Keeper::Core, OF_CONVERSATIONS),
    ("idle_compactions", Keeper::Core, OF_CONVERSATIONS),
    ("conversation_deletions", Keeper::Core, OF_USER),
    ("conversation_fork_operations", Keeper::Core, OF_USER),
    ("providers", Keeper::Core, "owner_user_id = ?1"),
    ("provider_credentials", Keeper::Core, OF_PROVIDERS),
    ("model_catalogs", Keeper::Core, OF_PROVIDERS),
    ("retired_models", Keeper::Core, OF_PROVIDERS),
    ("usage_ledger", Keeper::Core, OF_USER),
    // A deleted conversation's cost stays with its rows of the ledger.
    (
        "usage_costs",
        Keeper::Core,
        "conversation_id IN (SELECT conversation_id FROM usage_ledger WHERE user_id = ?1)",
    ),
    ("media_jobs", Keeper::Core, OF_CONVERSATIONS),
    ("attachments", Keeper::Core, OF_USER),
];

/// The device of the Cloud of the user `$user` names.
macro_rules! cloud_of {
    ($user:literal) => {
        concat!("(SELECT cloud.id FROM devices cloud WHERE cloud.user_id = ", $user, " AND cloud.machine = 'cloud')")
    };
}

/// One end of a conversation's last move, `$end`, as a core keeps it.
macro_rules! switch_end {
    ($end:literal) => {
        concat!(
            "json_object('device', COALESCE(last_switch ->> '$.", $end, ".deviceId', ",
            cloud_of!("conversations.user_id"),
            "), 'path', last_switch ->> '$.", $end, ".path')"
        )
    };
}

/// The columns a user's databases have in other words than the control
/// database, by their table, with what each holds. A conversation of a
/// project works in the project's directory, or in its worktree's; one on the
/// Cloud in the directory it names there, or in its own.
const COMPUTED: &[(&str, &str, &str)] = &[
    ("devices", "name", "CASE WHEN machine = 'cloud' THEN 'Cloud' ELSE name END"),
    // What the server says of a Cloud until it boots, whose network policy
    // only gVisor enforces (`crates/backend-cloud/src/isolation.rs`).
    (
        "devices",
        "about",
        "CASE WHEN machine = 'cloud' AND (SELECT isolation FROM server_settings) = 'gvisor' THEN 'The server''s network policy, which its master sets in Settings › Cloud, decides what this Cloud reaches: a destination it does not allow fails with \"No route to host\", and a name it does not allow may not resolve.' END",
    ),
    ("devices", "route", "CASE WHEN machine = 'cloud' THEN 'server' ELSE route END"),
    ("devices", "added_at", "claimed_at"),
    ("devices", "home", "CASE WHEN machine = 'cloud' THEN COALESCE(home, '/home/jush') ELSE home END"),
    (
        "devices",
        "report",
        "CASE WHEN os IS NOT NULL AND runner_version IS NOT NULL THEN json_object(
           'os', json(os),
           'version', runner_version,
           'instance', CASE WHEN runner_instance IS NOT NULL THEN json(printf('%u', runner_instance)) END,
           'hardware', json(hardware),
           'autostartUnavailable', json(autostart_unavailable),
           'elevation', elevation) END",
    ),
    ("devices", "accounts_only", "COALESCE(machine IN ('subscriptions', 'account'), 0)"),
    ("devices", "origin", "CASE kind WHEN 'user' THEN 'paired' ELSE 'cloud' END"),
    (
        "devices",
        "logo",
        "CASE WHEN mark_number IS NOT NULL THEN CASE platform
           WHEN 'darwin' THEN 'apple'
           WHEN 'win32' THEN 'windows'
           ELSE CASE os ->> '$.distribution'
             WHEN 'ubuntu' THEN 'ubuntu' WHEN 'debian' THEN 'debian' WHEN 'fedora' THEN 'fedora'
             WHEN 'arch' THEN 'arch' WHEN 'centos' THEN 'centos' WHEN 'rhel' THEN 'redhat'
             WHEN 'linuxmint' THEN 'mint' ELSE 'tux' END END END",
    ),
    ("devices", "booted_at", "cloud_started_at"),
    (
        "conversations",
        "target_device_id",
        concat!("CASE target_kind WHEN 'cloud' THEN ", cloud_of!("conversations.user_id"), " ELSE target_device_id END"),
    ),
    (
        "conversations",
        "target_path",
        "CASE target_kind
           WHEN 'cloud' THEN CASE WHEN target_path IS NULL THEN '/home/jush/sessions/' || id ELSE NULLIF(target_path, '/home/jush') END
           ELSE COALESCE(target_worktree_path, target_path) END",
    ),
    (
        "conversations",
        "last_switch",
        concat!(
            "CASE WHEN last_switch IS NOT NULL THEN json_object('from', ", switch_end!("from"),
            ", 'to', ", switch_end!("to"), ") END"
        ),
    ),
    ("conversations", "released", "archived_at IS NOT NULL"),
    ("subagent_conversations", "description", "(SELECT title FROM conversations WHERE id = subagent_conversations.conversation_id)"),
    ("conversation_devices", "reached_at", "attached_at"),
    // An account whose sign-in its CLI keeps has no secret here, but for one
    // of Claude Code's that no request used since the server kept them: its
    // next one hands the secret to the CLI.
    (
        "provider_credentials",
        "device_id",
        "CASE WHEN secret IS NULL OR provider_id IN (SELECT id FROM providers WHERE provider_type = 'claude-code')
              THEN COALESCE(machine_id, (SELECT id FROM devices WHERE machine = 'subscriptions')) END",
    ),
    ("plugin_directories", "scope", "workspace_id"),
    (
        "conversation_fork_operations",
        "metadata",
        concat!(
            "json_set(metadata, '$.target', json(COALESCE(
               (SELECT json_object('device', device_id, 'path', path) FROM projects
                 WHERE projects.id = metadata ->> '$.target.projectId'),
               CASE WHEN metadata ->> '$.target.deviceId' IS NOT NULL THEN
                 json_patch('{}', json_object('device', metadata ->> '$.target.deviceId', 'path', metadata ->> '$.target.path'))
               ELSE json_object('device', ",
            cloud_of!("conversation_fork_operations.user_id"),
            ", 'path', COALESCE(metadata ->> '$.target.path', '/home/jush/sessions/' || conversation_fork_operations.id)) END)))"
        ),
    ),
];

fn control_from_0_1_65_one_core_per_user(transaction: &Transaction<'_>, steps: &dyn ControlSteps) -> rusqlite::Result<()> {
    let data = steps.data_directory();
    let users: Vec<String> = transaction
        .prepare("SELECT id FROM users")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for user in &users {
        let directory = data.join("users").join(user);
        std::fs::create_dir_all(&directory).map_err(corrupt)?;
        draw_cloud(transaction, user)?;
        write_core(transaction, user, &directory, steps)?;
        write_product(transaction, user, &directory)?;
        move_conversations(transaction, user, data, &directory)?;
        move_database(&data.join("search").join(format!("{user}.sqlite")), &directory.join("search.sqlite"))?;
    }
    // The conversations' directory stays, empty: a rollback is carried out by
    // the release before this step, which copies the databases it kept back
    // into that directory and makes none. The search index's directory goes
    // unless a file no record named keeps it; that release makes it again.
    remove_empty_directory(&data.join("search"))?;
    // The users' databases and the moves are on disk before the control
    // database commits, which leaves them the records' only place: a power
    // loss may keep a commit and lose a rename that no directory's sync
    // wrote.
    let users_directory = data.join("users");
    let mut written: Vec<std::path::PathBuf> = Vec::new();
    for user in &users {
        written.push(users_directory.join(user).join("conversations"));
        written.push(users_directory.join(user));
    }
    written.extend([users_directory, data.join("conversations"), data.join("search"), data.to_owned()]);
    for directory in written {
        if directory.exists() {
            jush_shared_artifacts::sync_directory(&directory).map_err(corrupt)?;
        }
    }
    transaction.execute_batch(CONTROL_RECORDS)?;
    transaction.execute_batch(
        "DROP TABLE pending_finishes; DROP TABLE schedule_calls; DROP TABLE schedule_runs; DROP TABLE schedules;
         DROP TABLE project_board_rows; DROP TABLE project_boards;
         ALTER TABLE server_settings DROP COLUMN legacy_subagents_extracted;
         DROP TABLE pending_wakes; DROP TABLE conversation_pins; DROP TABLE user_instructions;
         DROP TABLE conversation_board_rows; DROP TABLE conversation_boards; DROP TABLE device_workflows;
         DROP TABLE directory_worktrees;",
    )?;
    for (table, ..) in TABLES.iter().rev() {
        transaction.execute_batch(&format!("DROP TABLE {table};"))?;
    }
    transaction.execute_batch("DROP TABLE credential_requests; DROP TABLE user_credentials;")?;
    Ok(())
}

/// What stays in the control database in its new form, and what it now keeps
/// of the records that left.
const CONTROL_RECORDS: &str = "
CREATE TABLE device_owners (
  device_id  TEXT PRIMARY KEY,
  user_id    TEXT NOT NULL REFERENCES users (id),
  token_hash TEXT UNIQUE
) STRICT, WITHOUT ROWID;
INSERT INTO device_owners (device_id, user_id, token_hash) SELECT id, user_id, token_hash FROM devices;

CREATE TABLE account_machines (
  device_id TEXT PRIMARY KEY REFERENCES device_owners (device_id),
  kind      TEXT NOT NULL CHECK (kind IN ('subscriptions', 'account')),
  proxy_id  TEXT REFERENCES proxies (id) CHECK (proxy_id IS NULL OR kind = 'account'),
  booted_at INTEGER
) STRICT, WITHOUT ROWID;
INSERT INTO account_machines (device_id, kind, proxy_id, booted_at)
  SELECT id, machine, proxy_id, cloud_started_at FROM devices WHERE machine IN ('subscriptions', 'account');
CREATE UNIQUE INDEX account_machines_subscriptions ON account_machines (kind) WHERE kind = 'subscriptions';
CREATE INDEX account_machines_proxy ON account_machines (proxy_id) WHERE proxy_id IS NOT NULL;

CREATE TABLE schedule_owners (
  schedule_id TEXT PRIMARY KEY,
  user_id     TEXT NOT NULL REFERENCES users (id)
) STRICT, WITHOUT ROWID;
INSERT INTO schedule_owners (schedule_id, user_id)
  SELECT s.id, c.user_id FROM schedules s JOIN conversations c ON c.id = s.conversation_id;

CREATE TABLE shares_new (
  token           TEXT PRIMARY KEY,
  user_id         TEXT NOT NULL REFERENCES users (id),
  conversation_id TEXT NOT NULL COLLATE NOCASE,
  kind            TEXT NOT NULL CHECK (kind IN ('conversation', 'answer', 'reply_block')),
  block_id        TEXT,
  reply_block_tag TEXT,
  reply_block_id  TEXT,
  title           TEXT,
  taken_at        INTEGER NOT NULL,
  CHECK ((kind = 'answer') = (block_id IS NOT NULL)),
  CHECK ((kind = 'reply_block') = (reply_block_tag IS NOT NULL)),
  CHECK ((kind = 'reply_block') = (reply_block_id IS NOT NULL)),
  CHECK (kind <> 'reply_block' OR title IS NOT NULL)
) STRICT;
INSERT INTO shares_new SELECT token, user_id, conversation_id, kind, block_id, reply_block_tag, reply_block_id, title, taken_at FROM shares;
DROP TABLE shares;
ALTER TABLE shares_new RENAME TO shares;
CREATE UNIQUE INDEX shares_of_conversation ON shares (user_id, conversation_id) WHERE kind = 'conversation';
CREATE UNIQUE INDEX shares_of_answer ON shares (user_id, conversation_id, block_id) WHERE kind = 'answer';
CREATE UNIQUE INDEX shares_of_reply_block ON shares (user_id, conversation_id, reply_block_tag, reply_block_id)
  WHERE kind = 'reply_block';

CREATE TABLE managed_operations_new (
  device_id    TEXT NOT NULL,
  operation_id TEXT NOT NULL,
  base_version TEXT NOT NULL,
  phase        TEXT NOT NULL
                 CHECK (phase IN ('stopping', 'saving', 'rebuilding', 'booting', 'ready', 'failed')),
  error        TEXT,
  updated_at   INTEGER NOT NULL,
  PRIMARY KEY (device_id, operation_id)
) STRICT;
INSERT INTO managed_operations_new SELECT device_id, operation_id, base_version, phase, error, updated_at FROM managed_operations;
DROP TABLE managed_operations;
ALTER TABLE managed_operations_new RENAME TO managed_operations;

CREATE TABLE provider_share_keys_new (
  token_hash  TEXT PRIMARY KEY,
  id          TEXT NOT NULL UNIQUE,
  owner_id    TEXT NOT NULL REFERENCES users (id),
  provider_id TEXT NOT NULL,
  created_by  TEXT NOT NULL REFERENCES users (id),
  created_at  INTEGER NOT NULL,
  used_by     TEXT,
  used_at     INTEGER,
  CHECK ((used_by IS NULL) = (used_at IS NULL))
) STRICT;
INSERT INTO provider_share_keys_new
  SELECT k.token_hash, k.id, p.owner_user_id, k.provider_id, k.created_by, k.created_at, k.used_by, k.used_at
    FROM provider_share_keys k JOIN providers p ON p.id = k.provider_id;
DROP TABLE provider_share_keys;
ALTER TABLE provider_share_keys_new RENAME TO provider_share_keys;
CREATE INDEX provider_share_keys_provider ON provider_share_keys (owner_id, provider_id, created_at);
";

/// Gives `user`, whose conversations are or were on a Cloud that never booted,
/// or whose Fork under way starts on it since its project is gone, the device
/// of that Cloud, which its records then name.
fn draw_cloud(transaction: &Transaction<'_>, user: &str) -> rusqlite::Result<()> {
    transaction.execute(
        "INSERT INTO devices (id, user_id, kind, machine, name, platform, claimed_at)
         SELECT ?2, ?1, 'managed', 'cloud', 'Cloud', 'linux', MIN(used_at) FROM (
           SELECT created_at AS used_at FROM conversations
            WHERE user_id = ?1 AND (target_kind = 'cloud'
              OR last_switch ->> '$.from.kind' = 'cloud' OR last_switch ->> '$.to.kind' = 'cloud')
           UNION ALL
           SELECT COALESCE(source.created_at, users.created_at) FROM conversation_fork_operations fork
             JOIN users ON users.id = fork.user_id LEFT JOIN conversations source ON source.id = fork.source_id
            WHERE fork.user_id = ?1 AND fork.metadata ->> '$.target.deviceId' IS NULL
              AND NOT EXISTS (SELECT 1 FROM projects WHERE projects.id = fork.metadata ->> '$.target.projectId'))
         HAVING MIN(used_at) IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM devices WHERE user_id = ?1 AND machine = 'cloud')",
        params![user, new_device_id().as_str()],
    )?;
    Ok(())
}

/// Writes what the agents of a conversation that reaches the user's Cloud were
/// told as it was last reset. Those that read the conversation's current
/// context were told it.
fn copy_cloud_resets(from: &Connection, to: &Connection, user: &str) -> rusqlite::Result<()> {
    let mut rows = from.prepare(
        "SELECT c.id, cloud.id AS cloud, c.cloud_reset_id, c.context_version
           FROM conversations c JOIN devices cloud ON cloud.user_id = c.user_id AND cloud.machine = 'cloud'
          WHERE c.user_id = ?1 AND c.cloud_reset_id IS NOT NULL AND c.context_version >= 1
            AND (c.target_kind = 'cloud' OR c.target_device_id = cloud.id
              OR cloud.id IN (SELECT device_id FROM conversation_devices WHERE conversation_id = c.id))",
    )?;
    let mut rows = rows.query([user])?;
    while let Some(row) = rows.next()? {
        to.execute(
            "INSERT INTO device_notices (conversation_id, device_id, text, id, revision) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                row.get::<_, String>("id")?,
                row.get::<_, String>("cloud")?,
                CLOUD_RESET,
                row.get::<_, String>("cloud_reset_id")?,
                row.get::<_, i64>("context_version")?,
            ],
        )?;
    }
    Ok(())
}

/// What the agents of a conversation read once the user's Cloud was reset, as
/// the server says it (`crates/backend-cloud/src/reset.rs`).
const CLOUD_RESET: &str = "Cloud was reset: system packages and configuration were rebuilt from the base image. Files under /home remain. Running processes, temporary files, and previous shell state are gone; check the environment before continuing.";

/// Writes the core database of `user` in `directory` from the rows of the
/// control database.
fn write_core(transaction: &Transaction<'_>, user: &str, directory: &Path, steps: &dyn ControlSteps) -> rusqlite::Result<()> {
    write_database(&directory.join("core.sqlite"), CORE_SCHEMA, |written| {
        for (plugin, schema) in [("subagents", SUBAGENTS), ("workflows", WORKFLOWS)] {
            written.execute_batch(schema)?;
            written.execute(
                "INSERT INTO plugin_schemas (plugin, version) VALUES (?1, ?2)",
                params![plugin, jush_core_store::schema::version_of(schema)],
            )?;
        }
        copy_tables(transaction, written, user, Keeper::Core)?;
        copy_assignments(transaction, written, user)?;
        copy_cloud_resets(transaction, written, user)?;
        copy_credentials(transaction, written, user, steps)?;
        copy_schedules(transaction, written, user, steps)?;
        copy_notifications_cards(transaction, written, user)?;
        copy_instructions(transaction, written, user)?;
        copy_pins(transaction, written, user)?;
        copy_attached_devices(transaction, written, user)?;
        copy_workflows(transaction, written, user)?;
        copy_wakes(transaction, written, user)?;
        // A usage row a media job keeps for its end named its user, and a Fork
        // under way its title, which the list has, its source's attached
        // devices, of which a fork has none, and its source's pins and
        // workflow, which their plugins copy as it is retried; one whose root
        // had committed goes without them.
        written.execute_batch(
            "UPDATE media_jobs SET usage = json_remove(usage, '$.user');
             UPDATE user_preferences
             SET preferences = json_set(preferences, '$.commandLocale', json_remove(preferences -> '$.locale', '$.language'))
             WHERE preferences ->> '$.locale' IS NOT NULL;
             UPDATE user_preferences
             SET preferences = json_remove(preferences, '$.lastWorkflow', '$.appearance', '$.shortcuts', '$.lastModel',
               '$.lastProjectDevice', '$.language', '$.locale', '$.sendWhileRunning', '$.enterOnPhone',
               '$.showUnexpectedErrors', '$.multiAccountWarned', '$.suggestedReplies', '$.outputSpeed', '$.taskbarPins',
               '$.fileTree', '$.storage');
             UPDATE conversation_fork_operations
             SET metadata = json_remove(metadata, '$.title', '$.attachedDevices', '$.pins', '$.workflow');",
        )
    })
}

/// Private ownership, the original dispatch, the current loan and a
/// report's destination need not agree. Copy each from its own record.
fn copy_assignments(from: &Connection, to: &Connection, user: &str) -> rusqlite::Result<()> {
    for (select, insert) in [
        (
            "SELECT id, next_agent_number FROM conversations WHERE user_id = ?1 AND next_agent_number > 1",
            "INSERT INTO subagent_counters (root_id, next) VALUES (?1, ?2)",
        ),
        (
            "SELECT id, next_agent_number, pool_workflow_id FROM projects WHERE user_id = ?1",
            "INSERT INTO workflow_projects (project_id, next_agent_number, pool_workflow_id) VALUES (?1, ?2, ?3)",
        ),
        (
            "SELECT sc.conversation_id, sc.project_id, sc.workflow_id FROM subagent_conversations sc
               JOIN conversations c ON c.id = sc.conversation_id WHERE c.user_id = ?1",
            "INSERT INTO workflow_members (conversation_id, project_id, workflow_id) VALUES (?1, ?2, ?3)",
        ),
        (
            "SELECT j.job_id, j.round, j.delegation, j.reply_generation FROM running_jobs j
               JOIN conversations c ON c.id = j.conversation_id WHERE c.user_id = ?1",
            "INSERT INTO subagent_jobs (job_id, round, delegation, reply_generation) VALUES (?1, ?2, ?3, ?4)",
        ),
        (
            "SELECT w.recipient_id, w.message_id, w.sender_id, w.sender_round, w.dispatch_site, w.notice,
                    coalesce(w.report, 'unproven') FROM pending_wakes w
               JOIN conversations child ON child.id = w.recipient_id
               JOIN conversations caller ON caller.id = w.sender_id
              WHERE w.wake_kind = 'subagent' AND child.user_id = ?1 AND caller.user_id = ?1 ORDER BY w.rowid",
            "INSERT INTO subagent_reports (child_id, message_id, caller_id, caller_round, dispatch_site, notice, report)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        ),
        (
            "SELECT id FROM conversations WHERE user_id = ?1
               AND NOT EXISTS (SELECT 1 FROM server_settings WHERE legacy_subagents_extracted)
               AND NOT EXISTS (SELECT 1 FROM subagent_conversations WHERE conversation_id = conversations.id)",
            "INSERT INTO subagent_imports (conversation_id) VALUES (?1)",
        ),
    ] {
        let mut query = from.prepare(select)?;
        let mut insert = to.prepare(insert)?;
        let mut rows = query.query([user])?;
        while let Some(row) = rows.next()? {
            let columns = (0..row.as_ref().column_count()).map(|index| row.get::<_, Value>(index));
            insert.execute(params_from_iter(columns.collect::<rusqlite::Result<Vec<_>>>()?))?;
        }
    }
    Ok(())
}

/// Writes the database of what the server keeps of `user` for the web app in
/// `directory` from the rows of the control database.
fn write_product(transaction: &Transaction<'_>, user: &str, directory: &Path) -> rusqlite::Result<()> {
    write_database(&directory.join("product.sqlite"), PRODUCT_SCHEMA, |written| {
        copy_tables(transaction, written, user, Keeper::Product)?;
        copy_worktrees(transaction, written, user)?;
        copy_forks(transaction, written, user)?;
        copy_web_preferences(transaction, written, user)
    })
}

/// Copies the preferences no core acts on.
fn copy_web_preferences(from: &Connection, to: &Connection, user: &str) -> rusqlite::Result<()> {
    let kept: Option<String> = from
        .query_row(
            "SELECT json_remove(preferences, '$.lastWorkflow', '$.commandLocale', '$.colorScheme', '$.resumeAtRetry',
               '$.resumeAfterRestart', '$.compactIdle', '$.idleCompactionLifetime', '$.idleCompactionContext',
               '$.contextLimits', '$.smallModel', '$.smallModelSameProvider', '$.hiddenProviders', '$.hiddenModels')
             FROM user_preferences WHERE user_id = ?1",
            [user],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(kept) = kept {
        to.execute("INSERT INTO web_preferences (id, preferences) VALUES (1, ?1)", [kept])?;
    }
    Ok(())
}

/// Writes the database `path` of `schema` with `write`, in place of one a
/// stopped start left.
fn write_database(
    path: &Path,
    schema: &str,
    write: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<()>,
) -> rusqlite::Result<()> {
    let writing = with_suffix(path, ".writing");
    remove_file(&writing)?;
    let mut database = Connection::open(&writing)?;
    let written = database.transaction()?;
    written.execute_batch(schema)?;
    write(&written)?;
    // Some relationships point to a row copied later. Check them all
    // before making this directory the only place their data is kept.
    if written.prepare("PRAGMA foreign_key_check")?.exists([])? {
        return Err(corrupt_text("the split would leave an unresolved foreign key"));
    }
    let version: i32 = jush_core_store::schema::version_of(schema);
    written.pragma_update(None, "user_version", version)?;
    written.commit()?;
    drop(database);
    // An earlier run, which a rollback undid, may have left its log.
    for sidecar in ["-wal", "-shm"] {
        remove_file(&with_suffix(path, sidecar))?;
    }
    std::fs::rename(&writing, path).map_err(corrupt)
}

/// Copies the rows of `user` in each table that `keeper` takes.
fn copy_tables(from: &Connection, to: &Connection, user: &str, keeper: Keeper) -> rusqlite::Result<()> {
    for (table, kept_by, condition) in TABLES {
        // The control database keeps what the server has of the machines of
        // accounts.
        let condition = match (keeper, *table) {
            (Keeper::Product, "devices") => "user_id = ?1 AND (machine IS NULL OR machine = 'cloud')",
            _ => condition,
        };
        if *kept_by == keeper || *kept_by == Keeper::Both {
            copy_rows(from, to, user, table, condition)?;
        }
    }
    Ok(())
}

/// Writes the linked worktrees of the user's projects, as their devices last
/// reported them, with each that a conversation works in, which finds its
/// project by it.
fn copy_worktrees(from: &Connection, to: &Connection, user: &str) -> rusqlite::Result<()> {
    let mut rows = from.prepare(&format!(
        "SELECT device_id, path, name, worktree_path FROM directory_worktrees WHERE {OF_DEVICES}
         UNION ALL
         SELECT target_device_id, target_path, target_worktree_name, target_worktree_path FROM conversations
          WHERE user_id = ?1 AND target_worktree_path IS NOT NULL"
    ))?;
    let mut rows = rows.query([user])?;
    while let Some(row) = rows.next()? {
        to.execute(
            "INSERT OR IGNORE INTO directory_worktrees (device_id, path, name, worktree_path) VALUES (?1, ?2, ?3, ?4)",
            params![
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?
            ],
        )?;
    }
    Ok(())
}

/// Writes a row for each Fork under way, whose conversation the core makes as
/// it opens: in its source's workspace, first in the sidebar, under its title.
fn copy_forks(from: &Connection, to: &Connection, user: &str) -> rusqlite::Result<()> {
    let mut rows = from.prepare(
        "SELECT fork.id, source.workspace_id, COALESCE(fork.metadata ->> '$.title', '') AS title
           FROM conversation_fork_operations fork JOIN conversations source ON source.id = fork.source_id
          WHERE fork.user_id = ?1 AND fork.id NOT IN (SELECT id FROM conversations) ORDER BY fork.rowid",
    )?;
    let mut rows = rows.query([user])?;
    while let Some(row) = rows.next()? {
        let title: String = row.get("title")?;
        let origin = if title.is_empty() { "placeholder" } else { "user" };
        to.execute(
            "INSERT INTO conversations (id, workspace_id, title, title_origin, pinned, sort_order)
             VALUES (?1, ?2, ?3, ?4, 0, (SELECT COALESCE(MIN(sort_order), 1) - 1 FROM conversations))",
            params![row.get::<_, String>("id")?, row.get::<_, String>("workspace_id")?, title, origin],
        )?;
    }
    Ok(())
}

/// The plugin the server keeps its users' credentials in.
const CREDENTIALS_PLUGIN: &str = "credentials";

/// Writes the credentials of `user` as the credentials plugin keeps them
/// (`crates/plugin-credentials/plugin/src/store.rs`): each one's name, note,
/// fields and times as the value `credential.<id>`, and its values, sealed
/// again, as the secret `<id>`.
fn copy_credentials(from: &Connection, to: &Connection, user: &str, steps: &dyn ControlSteps) -> rusqlite::Result<()> {
    let mut rows = from.prepare(
        "SELECT id, name, note, fields, sealed, keep_until, last_used_at, created_at, updated_at
           FROM user_credentials WHERE user_id = ?1",
    )?;
    let mut rows = rows.query([user])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get("id")?;
        let name: String = row.get("name")?;
        let fields: serde_json::Value = serde_json::from_str(&row.get::<_, String>("fields")?).map_err(corrupt)?;
        let time = |column: &str| -> rusqlite::Result<Option<String>> {
            row.get::<_, Option<i64>>(column)?
                .map(|millisecond| Timestamp::from_millisecond(millisecond).map(|time| time.to_string()).map_err(corrupt))
                .transpose()
        };
        let created_at = time("created_at")?.ok_or_else(|| corrupt_text("a credential has no creation time"))?;
        let updated_at = time("updated_at")?.ok_or_else(|| corrupt_text("a credential has no change time"))?;
        let document = serde_json::json!({
            "name": name,
            "note": row.get::<_, String>("note")?,
            "fields": fields,
            "keepUntil": time("keep_until")?,
            "lastUsedAt": time("last_used_at")?,
            "createdAt": created_at,
            "updatedAt": updated_at,
        });
        to.execute(
            "INSERT INTO plugin_values (plugin, key, document, revision, blobs) VALUES (?1, ?2, ?3, 1, '[]')",
            params![CREDENTIALS_PLUGIN, format!("credential.{id}"), document.to_string()],
        )?;
        let sealed = steps
            .credential_values(user, &name, &id, &row.get::<_, Vec<u8>>("sealed")?)
            .map_err(|error| corrupt_text(&error))?;
        to.execute(
            "INSERT INTO plugin_secrets (plugin, name, sealed, revision) VALUES (?1, ?2, ?3, 1)",
            params![CREDENTIALS_PLUGIN, id, sealed],
        )?;
    }
    Ok(())
}

/// The plugin the server keeps its users' schedules in.
const SCHEDULES_PLUGIN: &str = "schedules";

/// The runs a schedule's value keeps, its latest, as the schedules plugin
/// keeps them: each change writes the value whole.
const RUNS_KEPT: usize = 50;

/// A run of a schedule as the schedule's value keeps it, and what its
/// counts read.
struct ScheduleRun {
    at: i64,
    cause: String,
    state: String,
    turn: Option<String>,
    document: serde_json::Value,
}

/// Writes the schedules of `user` as the schedules plugin keeps them
/// (`crates/plugin-schedules/plugin/src/store.rs`): each one, with its
/// latest runs and the counts its next run reads, as the value
/// `schedule.<id>`; each call of its URL that waits for a run as the value
/// `call.<id>.<at>-<number>`, its body a blob; and its URL's secret, sealed
/// again, as the secret its id in lowercase names.
fn copy_schedules(from: &Connection, to: &Connection, user: &str, steps: &dyn ControlSteps) -> rusqlite::Result<()> {
    let mut rows = from.prepare(
        "SELECT id, conversation_id, name, trigger, time_zone, max_runs_per_day, unread, prompt, paused, since,
                secret, watch_stdout, watch_digest, watch_exit, watch_checked_at, created_at, updated_at, agent_id,
                (SELECT archived_at IS NOT NULL FROM conversations WHERE id = schedules.conversation_id) AS archived
           FROM schedules WHERE conversation_id IN (SELECT id FROM conversations WHERE user_id = ?1)",
    )?;
    let mut rows = rows.query([user])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get("id")?;
        let time_zone: String = row.get("time_zone")?;
        let runs = schedule_runs(from, &id)?;
        // An outstanding input already has a turn ID. Count it only when
        // the conversation acknowledges it, never here and again on recovery.
        let woke: Vec<i64> = runs
            .iter()
            .filter(|run| run.turn.is_some() && run.document["input"].is_null() && run.cause != "end")
            .map(|run| run.at)
            .collect();
        let latest = |cause: &str| runs.iter().filter(|run| run.cause == cause).map(|run| run.at).max();
        let watch = match (
            row.get::<_, Option<Vec<u8>>>("watch_stdout")?,
            row.get::<_, Option<Vec<u8>>>("watch_digest")?,
            row.get::<_, Option<i64>>("watch_exit")?,
            row.get::<_, Option<i64>>("watch_checked_at")?,
        ) {
            (Some(stdout), Some(digest), Some(exit), Some(checked)) => serde_json::json!({
                "stdout": base64::engine::general_purpose::STANDARD.encode(stdout),
                "digest": hex::encode(digest),
                "exit": exit,
                "checkedAt": time(checked)?,
            }),
            _ => serde_json::Value::Null,
        };
        let deliveries = copy_calls(from, to, user, &id, steps)?;
        let trigger: serde_json::Value = serde_json::from_str(&row.get::<_, String>("trigger")?).map_err(corrupt)?;
        let mut record = serde_json::Map::new();
        let mut put = |key: &str, value: serde_json::Value| record.insert(key.to_owned(), value);
        put("conversation", row.get::<_, String>("conversation_id")?.into());
        put("agent", row.get::<_, Option<String>>("agent_id")?.into());
        put("name", row.get::<_, String>("name")?.into());
        put("trigger", trigger);
        put("timeZone", time_zone.clone().into());
        put("maxRunsPerDay", row.get::<_, Option<i64>>("max_runs_per_day")?.into());
        put("unread", row.get::<_, bool>("unread")?.into());
        put("prompt", row.get::<_, String>("prompt")?.into());
        put("paused", (row.get::<_, i64>("paused")? != 0).into());
        put("archived", (row.get::<_, i64>("archived")? != 0).into());
        put("since", time(row.get("since")?)?);
        put("watch", watch);
        put("createdAt", time(row.get("created_at")?)?);
        put("updatedAt", time(row.get("updated_at")?)?);
        put("createdIn", serde_json::Value::Null);
        put("labels", serde_json::json!({}));
        put("assignment", serde_json::Value::Null);
        put("editedIn", serde_json::Value::Null);
        put("endsAt", serde_json::Value::Null);
        put("ended", false.into());
        put("woke", woke.len().into());
        put("lastWoke", woke.iter().max().copied().map(time).transpose()?.into());
        put("day", day_count(&runs, &time_zone)?);
        put("lastTime", latest("time").map(time).transpose()?.into());
        put("lastDone", latest("done").map(time).transpose()?.into());
        put("deliveries", deliveries.into());
        // A live run is a delivery record, not just a row of recent history.
        let kept = runs.into_iter().enumerate().filter_map(|(at, run)| {
            (at < RUNS_KEPT || run.state == "running").then_some(run.document)
        }).collect::<Vec<_>>();
        put("runs", kept.into());
        let mut finishes = from.prepare(
            "SELECT run_id, source_id, end_id, since, at FROM pending_finishes
             WHERE schedule_id = ?1 ORDER BY at, rowid",
        )?;
        let finishes = finishes.query_map([&id], |row| Ok(serde_json::json!({
            "run": row.get::<_, String>(0)?, "source": row.get::<_, String>(1)?,
            "end": row.get::<_, String>(2)?, "since": time(row.get(3)?)?, "at": time(row.get(4)?)?,
        })))?.collect::<rusqlite::Result<Vec<_>>>()?;
        if !finishes.is_empty() {
            put("finishes", finishes.into());
        }
        to.execute(
            "INSERT INTO plugin_values (plugin, key, document, revision, blobs) VALUES (?1, ?2, ?3, 1, '[]')",
            params![SCHEDULES_PLUGIN, format!("schedule.{id}"), serde_json::Value::Object(record).to_string()],
        )?;
        if let Some(sealed) = row.get::<_, Option<Vec<u8>>>("secret")? {
            let name = id.to_ascii_lowercase();
            let sealed = steps
                .schedule_plugin_secret(user, &id, &name, &sealed)
                .map_err(|error| corrupt_text(&error))?;
            to.execute(
                "INSERT INTO plugin_secrets (plugin, name, sealed, revision) VALUES (?1, ?2, ?3, 1)",
                params![SCHEDULES_PLUGIN, name, sealed],
            )?;
        }
    }
    Ok(())
}

/// The runs of the schedule `id`, newest first.
fn schedule_runs(from: &Connection, id: &str) -> rusqlite::Result<Vec<ScheduleRun>> {
    let mut rows = from.prepare(
        "SELECT id, cause, at, task_id, state, note, line, turn_id, agent_id, notified, input
           FROM schedule_runs WHERE schedule_id = ?1 ORDER BY at DESC, rowid DESC",
    )?;
    let mut rows = rows.query([id])?;
    let mut runs = Vec::new();
    while let Some(row) = rows.next()? {
        let at: i64 = row.get("at")?;
        let cause: String = row.get("cause")?;
        let state: String = row.get("state")?;
        let turn: Option<String> = row.get("turn_id")?;
        let note = row
            .get::<_, Option<String>>("note")?
            .map(|note| serde_json::from_str::<serde_json::Value>(&note).map_err(corrupt))
            .transpose()?;
        let document = serde_json::json!({
            "id": row.get::<_, String>("id")?,
            "cause": cause,
            "at": time(at)?,
            "task": row.get::<_, Option<String>>("task_id")?,
            "state": state,
            "note": note,
            "line": row.get::<_, Option<String>>("line")?,
            "turn": turn,
            "agent": row.get::<_, Option<String>>("agent_id")?,
            "notified": row.get::<_, i64>("notified")? != 0,
            "input": row.get::<_, Option<String>>("input")?
                .map(|text| serde_json::from_str::<serde_json::Value>(&text).map_err(corrupt)).transpose()?,
        });
        runs.push(ScheduleRun { at, cause, state, turn, document });
    }
    Ok(runs)
}

/// The count a schedule's daily limit reads: its runs not skipped since
/// the start of the day of the latest of them, in its time zone `zone`;
/// none without such a run, or for a zone this release does not know.
fn day_count(runs: &[ScheduleRun], zone: &str) -> rusqlite::Result<serde_json::Value> {
    let counted = |run: &&ScheduleRun| run.state != "skipped";
    let (Ok(zone), Some(latest)) = (jiff::tz::TimeZone::get(zone), runs.iter().find(counted)) else {
        return Ok(serde_json::Value::Null);
    };
    let date = jiff::Timestamp::from_millisecond(latest.at)
        .map_err(corrupt)?
        .to_zoned(zone.clone())
        .date();
    let Ok(start) = zone.to_ambiguous_zoned(date.to_datetime(jiff::civil::Time::midnight())).compatible() else {
        return Ok(serde_json::Value::Null);
    };
    let start = start.timestamp().as_millisecond();
    let ran = runs.iter().filter(counted).filter(|run| run.at >= start).count();
    Ok(serde_json::json!({ "start": time(start)?, "ran": ran }))
}

/// Writes each call of the schedule `id`'s URL that waits for a run as the
/// schedules plugin keeps it, its body a blob of `user`'s, and answers the
/// delivery IDs its calls carried, with when each came, oldest first.
fn copy_calls(
    from: &Connection,
    to: &Connection,
    user: &str,
    id: &str,
    steps: &dyn ControlSteps,
) -> rusqlite::Result<Vec<serde_json::Value>> {
    let mut rows = from.prepare(
        "SELECT id, at, delivery_id, state, method, headers, body, run_id FROM schedule_calls
          WHERE schedule_id = ?1 ORDER BY id",
    )?;
    let mut rows = rows.query([id])?;
    let mut deliveries = Vec::new();
    while let Some(row) = rows.next()? {
        let number: i64 = row.get("id")?;
        let at: i64 = row.get("at")?;
        if let Some(delivery) = row.get::<_, Option<String>>("delivery_id")? {
            deliveries.push(serde_json::json!({ "id": delivery, "at": time(at)? }));
        }
        if row.get::<_, String>("state")? != "pending" {
            continue;
        }
        let headers: serde_json::Value = serde_json::from_str(&row.get::<_, String>("headers")?).map_err(corrupt)?;
        let body: Vec<u8> = row.get("body")?;
        let body = match body.is_empty() {
            true => None,
            false => Some(steps.put_blob(user, body).map_err(|error| corrupt_text(&error))?),
        };
        let blobs = serde_json::json!(body.iter().collect::<Vec<_>>()).to_string();
        let document = serde_json::json!({
            "at": time(at)?,
            "method": row.get::<_, String>("method")?,
            "run": row.get::<_, Option<String>>("run_id")?,
            "headers": headers,
            "body": body,
        });
        // The time first, its digits padded, so the keys sort in the order
        // the calls came.
        to.execute(
            "INSERT INTO plugin_values (plugin, key, document, revision, blobs) VALUES (?1, ?2, ?3, 1, ?4)",
            params![
                SCHEDULES_PLUGIN,
                format!("call.{id}.{:015}-{number:08x}", at.max(0)),
                document.to_string(),
                blobs
            ],
        )?;
    }
    Ok(deliveries)
}

/// The time `millisecond` names, as a value of a plugin's holds it.
fn time(millisecond: i64) -> rusqlite::Result<serde_json::Value> {
    let time = Timestamp::from_millisecond(millisecond).map_err(corrupt)?;
    serde_json::to_value(time).map_err(corrupt)
}

/// The notifications plugin's id
/// (`crates/plugin-notifications/plugin/src/lib.rs`).
const NOTIFICATIONS_PLUGIN: &str = "notifications";

/// Writes the state of each of the user's conversations' cards, `shown` or
/// `dismissed`, as the notifications plugin keeps it
/// (`crates/plugin-notifications/plugin/src/cards.rs`): the value
/// `card.<conversation>`.
fn copy_notifications_cards(from: &Connection, to: &Connection, user: &str) -> rusqlite::Result<()> {
    let mut rows = from.prepare("SELECT id, notifications_card FROM conversations WHERE user_id = ?1 AND notifications_card IS NOT NULL")?;
    let mut rows = rows.query([user])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get("id")?;
        let card: String = row.get("notifications_card")?;
        to.execute(
            "INSERT INTO plugin_values (plugin, key, document, revision, blobs) VALUES (?1, ?2, ?3, 1, '[]')",
            params![NOTIFICATIONS_PLUGIN, format!("card.{id}"), serde_json::Value::String(card).to_string()],
        )?;
    }
    Ok(())
}

/// The instructions plugin's id
/// (`crates/plugin-instructions/plugin/src/lib.rs`).
const INSTRUCTIONS_PLUGIN: &str = "instructions";

/// Writes the user's personal instructions, when they have some, as the
/// instructions plugin keeps them: the value `personal`, a string.
fn copy_instructions(from: &Connection, to: &Connection, user: &str) -> rusqlite::Result<()> {
    let text: Option<String> = from
        .query_row("SELECT text FROM user_instructions WHERE user_id = ?1", [user], |row| row.get(0))
        .optional()?;
    if let Some(text) = text {
        to.execute(
            "INSERT INTO plugin_values (plugin, key, document, revision, blobs) VALUES (?1, 'personal', ?2, 1, '[]')",
            params![INSTRUCTIONS_PLUGIN, serde_json::Value::String(text).to_string()],
        )?;
    }
    Ok(())
}

/// The pins plugin's id (`crates/plugin-pins/plugin/src/lib.rs`).
const PINS_PLUGIN: &str = "pins";

/// Writes each of the user's conversations' pins as the pins plugin keeps
/// them (`crates/plugin-pins/plugin/src/store.rs`): the value
/// `pins.<conversation>`, without the documents the agent unpinned.
fn copy_pins(from: &Connection, to: &Connection, user: &str) -> rusqlite::Result<()> {
    let mut rows = from.prepare(
        "SELECT c.id AS conversation, p.id, p.device_id, p.path, p.text, p.unpinned_by, p.told_at
           FROM conversation_pins p JOIN conversations c ON c.id = p.conversation_id
          WHERE c.user_id = ?1 ORDER BY c.id, p.id",
    )?;
    let mut rows = rows.query([user])?;
    let mut pins: BTreeMap<String, (i64, Vec<serde_json::Value>, Vec<serde_json::Value>)> = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let id: i64 = row.get("id")?;
        let device: String = row.get("device_id")?;
        let path: String = row.get("path")?;
        let (next, pinned, unpinned) = pins.entry(row.get("conversation")?).or_default();
        *next = id + 1;
        match row.get::<_, Option<String>>("unpinned_by")?.as_deref() {
            None => {
                let text: String = row.get("text")?;
                pinned.push(serde_json::json!({ "id": id, "device": device, "path": path, "text": text }));
            }
            Some("user") => {
                let told = row.get::<_, Option<i64>>("told_at")?.is_some();
                unpinned.push(serde_json::json!({ "id": id, "device": device, "path": path, "told": told }));
            }
            Some(_) => {}
        }
    }
    for (conversation, (next, pinned, unpinned)) in pins {
        let document = serde_json::json!({ "next": next, "pinned": pinned, "unpinned": unpinned });
        to.execute(
            "INSERT INTO plugin_values (plugin, key, document, revision, blobs) VALUES (?1, ?2, ?3, 1, '[]')",
            params![PINS_PLUGIN, format!("pins.{conversation}"), document.to_string()],
        )?;
    }
    Ok(())
}

/// The devices plugin's id (`crates/plugin-devices/plugin/src/lib.rs`).
const DEVICES_PLUGIN: &str = "devices";

/// Writes the attached devices of each of the user's conversations as the
/// devices plugin keeps them (`crates/plugin-devices/plugin/src/store.rs`):
/// the value `devices.<conversation>`, first attached first.
fn copy_attached_devices(from: &Connection, to: &Connection, user: &str) -> rusqlite::Result<()> {
    let mut rows = from.prepare(
        "SELECT c.id AS conversation, d.device_id, d.cwd
           FROM conversation_devices d JOIN conversations c ON c.id = d.conversation_id
          WHERE c.user_id = ?1 ORDER BY c.id, d.attached_at, d.rowid",
    )?;
    let mut rows = rows.query([user])?;
    let mut attached: BTreeMap<String, Vec<serde_json::Value>> = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let mut device = serde_json::json!({ "device": row.get::<_, String>("device_id")? });
        if let Some(directory) = row.get::<_, Option<String>>("cwd")? {
            device["directory"] = directory.into();
        }
        attached.entry(row.get("conversation")?).or_default().push(device);
    }
    for (conversation, devices) in attached {
        to.execute(
            "INSERT INTO plugin_values (plugin, key, document, revision, blobs) VALUES (?1, ?2, ?3, 1, '[]')",
            params![DEVICES_PLUGIN, format!("devices.{conversation}"), serde_json::json!({ "devices": devices }).to_string()],
        )?;
    }
    Ok(())
}

/// The workflows plugin's id (`crates/plugin-workflows/plugin/src/lib.rs`).
const WORKFLOWS_PLUGIN: &str = "workflows";

/// A workflow choice as the workflows plugin writes it, from its columns.
fn workflow_choice(kind: &str, id: Option<String>, worktree: bool) -> serde_json::Value {
    let mut choice = serde_json::json!({ "type": kind });
    if let Some(id) = id {
        choice["id"] = id.into();
    }
    if worktree {
        choice["worktree"] = true.into();
    }
    choice
}

/// Writes the user's workflows as the workflows plugin keeps them
/// (`crates/plugin-workflows/plugin/src/store.rs`): each conversation's choice
/// and task board as the value `conversation.<id>`, the last choices as the
/// value `starting`, and the workflows of each device's directories as the
/// values `list.<device>.<the directory's SHA-256>`.
fn copy_workflows(from: &Connection, to: &Connection, user: &str) -> rusqlite::Result<()> {
    let keep = |key: String, document: serde_json::Value| {
        to.execute(
            "INSERT INTO plugin_values (plugin, key, document, revision, blobs) VALUES (?1, ?2, ?3, 1, '[]')",
            params![WORKFLOWS_PLUGIN, key, document.to_string()],
        )
    };
    let read = |text: String| serde_json::from_str::<serde_json::Value>(&text).map_err(corrupt);

    // A project and a conversation can each have several boards. Their
    // keys are local to a single workflow, including the legacy empty ID.
    for (scope, owner) in [("conversation", "conversations"), ("project", "projects")] {
        let mut board_rows = from.prepare(&format!(
            "SELECT row_key, cells_json, updated_at FROM {scope}_board_rows
               WHERE {scope}_id = ?1 AND workflow_id = ?2 ORDER BY position",
        ))?;
        let mut boards = from.prepare(&format!(
            "SELECT workflow_id, schema_json, sort_json FROM {scope}_boards WHERE {scope}_id = ?1 ORDER BY workflow_id",
        ))?;
        let extra = if scope == "conversation" { ", workflow_kind, workflow_id, workflow_worktree" } else { "" };
        let mut owners = from.prepare(&format!(
            "SELECT id{extra} FROM {owner} WHERE user_id = ?1 AND (
               EXISTS (SELECT 1 FROM {scope}_boards b WHERE b.{scope}_id = {owner}.id){})",
            if scope == "conversation" { " OR workflow_kind <> 'default'" } else { "" },
        ))?;
        let mut owners = owners.query([user])?;
        while let Some(row) = owners.next()? {
            let id: String = row.get("id")?;
            let mut document = serde_json::json!({});
            if scope == "conversation" {
                let kind: String = row.get("workflow_kind")?;
                document["choice"] = workflow_choice(&kind, row.get("workflow_id")?, row.get("workflow_worktree")?);
            }
            let mut held = boards.query([&id])?;
            while let Some(board) = held.next()? {
                let workflow: String = board.get("workflow_id")?;
                let mut rows = Vec::new();
                let mut kept = board_rows.query([&id, &workflow])?;
                while let Some(kept) = kept.next()? {
                    rows.push(serde_json::json!({
                        "key": kept.get::<_, String>("row_key")?,
                        "cells": read(kept.get("cells_json")?)?,
                        "updatedAt": time(kept.get("updated_at")?)?,
                    }));
                }
                let mut value = serde_json::json!({ "schema": read(board.get("schema_json")?)?, "rows": rows });
                if let Some(sort) = board.get::<_, Option<String>>("sort_json")? {
                    value["sort"] = read(sort)?;
                }
                document["boards"][&workflow] = value;
            }
            keep(format!("{scope}.{id}"), document)?;
        }
    }

    let mut starting = serde_json::Map::new();
    let outside: Option<String> = from
        .query_row(
            "SELECT json_extract(preferences, '$.lastWorkflow') FROM user_preferences WHERE user_id = ?1",
            [user],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    if let Some(outside) = outside {
        starting.insert("outside".to_owned(), read(outside)?);
    }
    let mut projects = serde_json::Map::new();
    let mut chosen = from.prepare(
        "SELECT id, last_workflow_kind, last_workflow_id FROM projects
          WHERE user_id = ?1 AND last_workflow_kind IS NOT NULL",
    )?;
    let mut chosen = chosen.query([user])?;
    while let Some(row) = chosen.next()? {
        let kind: String = row.get("last_workflow_kind")?;
        projects.insert(row.get("id")?, workflow_choice(&kind, row.get("last_workflow_id")?, false));
    }
    if !projects.is_empty() {
        starting.insert("projects".to_owned(), projects.into());
    }
    if !starting.is_empty() {
        keep("starting".to_owned(), starting.into())?;
    }

    let mut lists =
        from.prepare(&format!("SELECT device_id, directory, list, read_at FROM device_workflows WHERE {OF_DEVICES}"))?;
    let mut lists = lists.query([user])?;
    while let Some(row) = lists.next()? {
        let device: String = row.get("device_id")?;
        let directory: String = row.get("directory")?;
        let document = serde_json::json!({
            "list": read(row.get("list")?)?,
            "readAt": time(row.get("read_at")?)?,
            "digest": "",
        });
        keep(format!("list.{device}.{}", hex::encode(Sha256::digest(&directory))), document)?;
    }
    Ok(())
}

/// The conversations plugin's id (`crates/plugin-conversations/src/lib.rs`).
const CONVERSATIONS_PLUGIN: &str = "conversations";

/// Writes each wake that a message to one of the user's conversations asked
/// for as the conversations plugin keeps it
/// (`crates/plugin-conversations/src/wakes.rs`): the value
/// `wake.<conversation>.<message>`, with the notice that was not delivered
/// yet.
fn copy_wakes(from: &Connection, to: &Connection, user: &str) -> rusqlite::Result<()> {
    let mut rows = from.prepare(
        "SELECT recipient.id AS recipient, recipient.title, wake.message_id, wake.recipient_node,
                sender.id AS sender, wake.sender_node, wake.notice, wake.end_id, wake.sender_round, wake.reply_generation
           FROM pending_wakes wake
           JOIN conversations recipient ON recipient.id = wake.recipient_id
           JOIN conversations sender ON sender.id = wake.sender_id
          WHERE recipient.user_id = ?1 AND sender.user_id = ?1 AND wake.wake_kind = 'conversation'
          ORDER BY wake.rowid",
    )?;
    let mut rows = rows.query([user])?;
    while let Some(row) = rows.next()? {
        let recipient: String = row.get("recipient")?;
        let message: String = row.get("message_id")?;
        let title: String = row.get("title")?;
        let mut wake = serde_json::json!({
            "recipient": recipient,
            "message": message,
            "sender": row.get::<_, String>("sender")?,
            "senderAgent": row.get::<_, String>("sender_node")?,
            "sent": true,
        });
        if !title.is_empty() {
            wake["title"] = title.into();
        }
        if let Some(end) = row.get::<_, Option<String>>("end_id")? {
            wake["end"] = end.into();
        }
        if let (Some(round), Some(generation)) = (
            row.get::<_, Option<i64>>("sender_round")?, row.get::<_, Option<i64>>("reply_generation")?,
        ) {
            wake["guard"] = serde_json::json!({
                "owner": "subagents", "address": { "round": round, "generation": generation },
            });
        }
        if let Some(node) = row.get::<_, Option<String>>("recipient_node")? {
            wake["agent"] = node.into();
        }
        if let Some(notice) = row.get::<_, Option<String>>("notice")? {
            let notice: serde_json::Value = serde_json::from_str(&notice).map_err(corrupt)?;
            let conversation = &notice["sender"]["conversation"];
            let mut facts = serde_json::json!({ "conversation": recipient });
            if let Some(title) = conversation.get("title") {
                facts["title"] = title.clone();
            }
            facts["ended"] = match notice["event"]["outcome"].as_str() {
                Some("completed") => "finished",
                Some("failed") => "failed",
                _ => "stopped",
            }
            .into();
            wake["notice"] = serde_json::json!({ "id": notice["id"], "at": notice["timestamp"], "text": notice["content"], "facts": facts });
        }
        to.execute(
            "INSERT INTO plugin_values (plugin, key, document, revision, blobs) VALUES (?1, ?2, ?3, 1, '[]')",
            params![CONVERSATIONS_PLUGIN, format!("wake.{recipient}.{message}"), wake.to_string()],
        )?;
    }
    Ok(())
}

/// Copies `table`'s rows that `condition` picks for `user`, in the columns the
/// table has at `to`. A column [`COMPUTED`] names holds what it says there, a
/// core's one-row table numbers its row 1, and a column the server's table
/// lacks, such as a conversation's browser profile, takes its default.
fn copy_rows(from: &Connection, to: &Connection, user: &str, table: &str, condition: &str) -> rusqlite::Result<()> {
    let held: Vec<String> = from
        .prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?
        .into_iter()
        .filter(|column| !KEPT_IN_CONTROL.contains(&(table, column.as_str())))
        .collect();
    let columns: Vec<String> = to
        .prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?
        .into_iter()
        .filter(|column| column == "id" || held.contains(column) || computed(table, column).is_some())
        .collect();
    let read: Vec<String> = columns
        .iter()
        .map(|column| match computed(table, column) {
            Some(expression) => expression.to_owned(),
            None if held.contains(column) => format!("\"{column}\""),
            None => "1".to_owned(),
        })
        .collect();
    let mut rows = from.prepare(&format!("SELECT {} FROM {table} WHERE {condition}", read.join(", ")))?;
    let mut rows = rows.query([user])?;
    let places = vec!["?"; columns.len()].join(", ");
    let names = columns.iter().map(|column| format!("\"{column}\"")).collect::<Vec<_>>().join(", ");
    let mut insert = to.prepare(&format!("INSERT INTO {table} ({names}) VALUES ({places})"))?;
    while let Some(row) = rows.next()? {
        let values = (0..columns.len()).map(|index| row.get::<_, Value>(index)).collect::<rusqlite::Result<Vec<_>>>()?;
        insert.execute(params_from_iter(values))?;
    }
    Ok(())
}

/// What `column` of `table` holds in place of the server's column, if
/// [`COMPUTED`] says.
fn computed(table: &str, column: &str) -> Option<&'static str> {
    COMPUTED
        .iter()
        .find(|(of, name, _)| *of == table && *name == column)
        .map(|(_, _, expression)| *expression)
}

/// The columns of a server's rows that stay in the control database alone:
/// a device's token hash, which `device_owners` finds a runner's device by.
const KEPT_IN_CONTROL: &[(&str, &str)] = &[("devices", "token_hash")];

/// Moves the conversation databases of `user`, those of its conversations, of
/// its deletions not finished and of its Forks under way.
fn move_conversations(transaction: &Transaction<'_>, user: &str, data: &Path, directory: &Path) -> rusqlite::Result<()> {
    let to = directory.join("conversations");
    std::fs::create_dir_all(&to).map_err(corrupt)?;
    let ids: Vec<String> = transaction
        .prepare(
            "SELECT id FROM conversations WHERE user_id = ?1
             UNION ALL SELECT id FROM conversation_deletions WHERE user_id = ?1
             UNION ALL SELECT id FROM conversation_fork_operations WHERE user_id = ?1",
        )?
        .query_map([user], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let from = data.join("conversations");
    for id in ids {
        // A conversation's file is named by its id in lower case.
        let file = format!("{}.sqlite", id.to_ascii_lowercase());
        move_database(&from.join(&file), &to.join(&file))?;
    }
    Ok(())
}

/// Moves the database at `from` to `to`, then its log. A database that is
/// not there has moved already or never was, and only a log a stopped run
/// left behind follows it; a log at `to` that an earlier run left, which a
/// rollback undid, goes before the database moves, so it never meets another
/// database.
fn move_database(from: &Path, to: &Path) -> rusqlite::Result<()> {
    if from.exists() {
        for sidecar in ["-wal", "-shm"] {
            remove_file(&with_suffix(to, sidecar))?;
        }
        move_file(from, to)?;
    }
    for sidecar in ["-wal", "-shm"] {
        move_file(&with_suffix(from, sidecar), &with_suffix(to, sidecar))?;
    }
    Ok(())
}

/// `path` with `suffix` after its file name.
fn with_suffix(path: &Path, suffix: &str) -> std::path::PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// Moves the file at `from` to `to`; one that is not there has moved already
/// or never was.
fn move_file(from: &Path, to: &Path) -> rusqlite::Result<()> {
    match std::fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(corrupt(error)),
    }
}

/// Removes the directory at `path` if it is there and empty.
fn remove_empty_directory(path: &Path) -> rusqlite::Result<()> {
    match std::fs::remove_dir(path) {
        Ok(()) => Ok(()),
        Err(error)
            if matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty) =>
        {
            Ok(())
        }
        Err(error) => Err(corrupt(error)),
    }
}

/// Removes the file at `path`, if there is one.
fn remove_file(path: &Path) -> rusqlite::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(corrupt(error)),
    }
}
