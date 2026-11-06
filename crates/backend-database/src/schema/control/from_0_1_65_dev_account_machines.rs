//! From the control schema where every subscription account's sign-in was on
//! the one Subscriptions machine: an account may have a machine of its own,
//! which may reach the network only through a proxy.
//!
//! - The proxies table is new.
//! - The devices table's CHECK names `account` among the machines, a change
//!   of its text alone, as SQLite's procedure for a change of constraints
//!   gives it (lang_altertable.html § 7), which keeps the rows and every
//!   foreign key to them. A device takes the proxy its machine connects
//!   through, and the index that keeps one managed machine of each kind per
//!   user leaves accounts' out.
//! - An account takes the machine of its own it is on, which none is yet.
//! - The server settings say where a new sign-in runs, on the Subscriptions
//!   machine as before.
//!
//! The integrity check, which tests CHECK constraints, proves every row
//! still holds.

use rusqlite::Transaction;

use super::super::{ControlSteps, Migration, corrupt_text};

pub(super) const MIGRATION: Migration = Migration::Code(control_from_0_1_65_dev_account_machines);

const BEFORE: &str = "CREATE TABLE proxies (
  id         TEXT PRIMARY KEY,
  name       TEXT NOT NULL UNIQUE COLLATE NOCASE,
  config     BLOB NOT NULL,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
) STRICT;
";

const AFTER: &str = "
ALTER TABLE devices ADD COLUMN proxy_id TEXT REFERENCES proxies (id) CHECK (proxy_id IS NULL OR machine IS 'account');
DROP INDEX devices_one_machine;
CREATE UNIQUE INDEX devices_one_machine ON devices (user_id, machine)
  WHERE kind = 'managed' AND machine IS NOT 'account';
ALTER TABLE provider_credentials ADD COLUMN machine_id TEXT REFERENCES devices (id);
CREATE UNIQUE INDEX provider_credentials_machine ON provider_credentials (machine_id)
  WHERE machine_id IS NOT NULL;
ALTER TABLE server_settings ADD COLUMN subscription_machines TEXT NOT NULL DEFAULT 'shared'
  CHECK (subscription_machines IN ('shared', 'per_account'));
";

/// Each piece of the devices table's text that changes, and what it becomes.
const TEXT: [(&str, &str); 1] = [(
    "CHECK (machine IN ('cloud', 'subscriptions'))",
    "CHECK (machine IN ('cloud', 'subscriptions', 'account'))",
)];

fn control_from_0_1_65_dev_account_machines(
    transaction: &Transaction<'_>,
    _: &dyn ControlSteps,
) -> rusqlite::Result<()> {
    transaction.execute_batch(BEFORE)?;
    let version: i64 = transaction.pragma_query_value(None, "schema_version", |row| row.get(0))?;
    transaction.pragma_update(None, "writable_schema", true)?;
    for (before, after) in TEXT {
        transaction.execute(
            "UPDATE sqlite_schema SET sql = replace(sql, ?1, ?2)
               WHERE type = 'table' AND name = 'devices'",
            [before, after],
        )?;
    }
    transaction.pragma_update(None, "schema_version", version + 1)?;
    transaction.pragma_update(None, "writable_schema", false)?;
    transaction.execute_batch(AFTER)?;
    let problems: Vec<String> = transaction
        .prepare("PRAGMA integrity_check")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if problems != ["ok"] {
        return Err(corrupt_text(&format!("the devices' machines fail their check: {problems:?}")));
    }
    Ok(())
}
