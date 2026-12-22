//! The list's schema: `list.sql`, and the schemas a server may hold before
//! it, none yet (`jush_core_store::schema`).

use jush_core_store::schema::Schema;

pub const LIST: Schema<()> = Schema {
    initial: "",
    sql: include_str!("list.sql"),
    history: &[],
};
