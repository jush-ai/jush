//! The server's side of its users' cores (`crates/core/src/lib.rs`).
//!
//! The crate holds:
//!
//! - the shard threads, each running the cores of the users pinned to it,
//!   and the calls into a user's core (`pool`);
//! - the services every core of the server shares, and the server's own
//!   (`services`);
//! - what the server gives each core and keeps in it (`server_starter`);
//! - the user's list of conversations beside the core, which knows none
//!   (`list`);
//! - the ACP clients' sessions (`acp`), each a client of a conversation as a
//!   page's lane is;
//! - the user's devices beside the core's records of them: pairing, the
//!   runners' updates, and what a page shows of a device (`devices`), and
//!   the user's port forwards (`port_forwards`);
//! - the preferences of the user's pages, which are the core's and the
//!   server's own (`page_preferences`);
//! - what is the server's alone: the pages' product state and
//!   synchronization channels, push notifications, conversation shares,
//!   provider entries lent to other servers, runner downloads ahead, the
//!   limits on the calls of a schedule's URL (`hook_limits`), and the
//!   server's upgrades.
//!
//! ```text
//! edge: multi-threaded runtime (axum). HTTP routes, session gate, byte paths
//!   (pipes, transfers, user streams) and the shared services: control records,
//!   core stores, product stores, blobs, vault, provider registry, Cloud
//!   capacity, pending runner claims, login limiter, the registry of sync
//!   channels
//!      |  shards.of(user).call(|core, cancel| ..)   owned data in and out
//!      |  adopt(socket)    conversation, synchronization and runner sockets,
//!      |                   and an ACP connection's messages
//!      |  lease and pipe ends back to the edge       transfers, user streams
//!      |  a mark in the registry        a part a page shows has changed
//! v shard threads: each a LocalRuntime running the cores of its pinned
//! users, each with the server's side kept in it (`ServerSide`, `CloudSide`)
//!      |  owned data in and out
//! v threads: one per open SQLite connection; the blocking pool for disk,
//! password hashing, and request-body and transcript serialization
//! ```
//!
//! Decisions and per-user state live in the core; bytes and cross-user state
//! live at the edge and in the shared services. A user is the unit of
//! placement at both levels, one worker process in a multi-worker deployment
//! and one shard thread inside a process. More threads are therefore
//! configuration, as long as per-user state stays in the core and cross-user
//! state in shared services.
//!
//! Its operations on a core are extension traits of the core, one per
//! module. The crate serves no HTTP.

// The text the server writes to an ACP client, one catalogue per language.
rust_i18n::i18n!("locales", fallback = "en");

pub mod acp;
pub mod cloud;
mod conversation_cost;
pub mod devices;
pub mod hook_limits;
pub mod lent_media;
pub mod list;
mod page_notifications;
pub mod page_preferences;
mod plugin_devices;
mod plugin_providers;
pub mod port_forwards;
pub mod prefetch;
pub mod provider_sharing;
pub mod product_stores;
pub mod server_storage;
pub mod server_starter;
pub mod services;
pub mod shares;
pub mod page_state;
pub mod upgrades;
pub mod usage;
