//! The database's schema: `product.sql`, and the schemas a server may hold
//! before it, none yet (`jush_core_store::schema`).

use jush_core_store::schema::Schema;

pub const PRODUCT: Schema<()> = Schema {
    initial: "",
    sql: include_str!("product.sql"),
    history: &[],
};
