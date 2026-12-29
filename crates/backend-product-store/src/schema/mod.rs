//! The database's schema: `product.sql`, and the schemas a server may hold
//! before it (`jush_core_store::schema`).

use jush_core_store::schema::{Migration, Schema, Shipped};

pub const PRODUCT: Schema<()> = Schema {
    initial: "",
    sql: include_str!("product.sql"),
    history: &[Shipped {
        sql: include_str!("from_0_1_65_one_core_per_user.sql"),
        migration: Migration::Sql("
            ALTER TABLE conversations RENAME COLUMN asked_end_revision TO unread_revision;
            ALTER TABLE conversations RENAME COLUMN asked_end_failed TO unread_failed;
            ALTER TABLE conversations ADD COLUMN notified INTEGER NOT NULL DEFAULT 0 CHECK (notified >= 0);
        "),
    }, Shipped {
        sql: include_str!("before_project_merges.sql"),
        migration: Migration::Sql("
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
"),
    }],
    alternatives: &[],
};
