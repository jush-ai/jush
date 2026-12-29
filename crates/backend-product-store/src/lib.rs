//! What Jush's server keeps of a user for the web app: the list of
//! conversations, which is what the sidebar shows of each beside what its
//! core says, the preferences no core acts on (`preferences.rs`), what the
//! server knows of a device that its core does not (`devices.rs`), and the
//! user's port forwards (`port_forwards.rs`).
//!
//! A core runs conversations and names each by its id alone. This crate keeps
//! the rest in the user's `product.sqlite`, beside the core's own databases:
//!
//! ```text
//!  workspaces.rs          projects.rs
//!  the parts of an        a directory on a device, which groups
//!  account                the conversations that work in it
//!       |                      |
//!       +--------+-------------+
//!                |
//!        conversations.rs     title, archive, pin, place in the
//!                |            order, what the user has read
//!                |
//!     drafts.rs, saved.rs, suggested_replies.rs
//!     what the user wrote and did not send, and what
//!     the user may send next
//! ```
//!
//! # The project follows from the directory
//!
//! The core says where a conversation works, and the list finds its project
//! by that ([`ProductStore`] reads the core's store for it, `places.rs`), so the
//! two never disagree about it.
//!
//! # Two databases
//!
//! No transaction spans the list and the core's store. The server writes a
//! conversation's row before the core makes the conversation, and removes it
//! after the core deleted it. What a crash left between the two,
//! [`ProductStore::settle`] puts right as the user's core opens. A member
//! already exists in the index when it first needs a product row. Its draft,
//! read position and saved messages belong to that row, not to the sidebar.
//! `places` projects its current ownership without persisting another copy.

pub mod conversations;
pub mod devices;
pub mod drafts;
pub mod order;
mod places;
pub mod port_forwards;
mod preferences;
pub mod projects;
pub mod saved;
pub mod schema;
mod store;
pub mod suggested_replies;
pub mod workspaces;

pub use places::{MemberPlace, session_directory, session_of};
pub use store::{Locations, MembershipChanges, PRODUCT_DATABASE, ProductStore, Settled};
