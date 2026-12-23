//! A core's devices: the runners connected to it (`crates/runner/src/main.rs`,
//! `crates/runner-jobs/src/commands/mod.rs`).
//!
//! The crate holds:
//!
//! - Each device's runner connection, and the device handles made over it.
//! - The file gate whose lease a conversation's device is made against.
//! - The routing of a job's rpc calls to its agent node's commands.
//! - The command context work carries.
//! - The file listings and text the product reads from a device.
//! - The address runners reach the core at.
//! - The tokens of the runners that dial.
//!
//! A device handle a conversation owns is given out only against that
//! conversation's file-gate lease: `Devices::conversation_device` takes a
//! `FileLease`, which names its conversation, and keys the handle by it. The
//! gates live in the conversations' slots of device access, and only device access
//! takes their leases. Device access and machine access make handles that touch
//! no conversation's files.
//!
//! The file gate is a `shared-gates` gate, which is why the crate depends on
//! `shared-gates`. The crate reaches a conversation's device only through device
//! access and knows no conversations. Pairing a computer, the installers and
//! the releases a runner downloads are the server's (`backend-user-shard`,
//! `backend-runners`).

pub mod command_context;
pub mod devices;
pub mod file_gate;
pub mod files;
pub mod device_key;
pub mod packages;
pub mod public_url;
pub mod router;
pub mod tokens;
