//! The `jush.skydive` package's contract.
//!
//! The crate holds:
//!
//! - the arguments and results of the `skydive.*` operations, and their
//!   failures;
//! - how a task's offer of a session reaches the backend, and its answer
//!   comes back;
//! - the message the package sends its plugin;
//! - the protocol of a task's window.
//!
//! It holds types and their checks only; the tasks, their sessions and their
//! IO live in `jush-skydive`.

#[macro_use]
extern crate jush_shared_types;

pub mod live;
pub mod skydive;

use jush_shared_types::DecodeError;

/// The package's id, which its release descriptor names and the agent's
/// `jush skydive` commands and the `skydive` user stream bind to.
pub const PACKAGE: &str = "jush.skydive";

/// An invocation of the package: the operation its name names, with the
/// operation's checked arguments.
#[derive(Debug, Clone, PartialEq)]
pub enum Operation {
    Skydive(skydive::SkydiveOperation),
    /// `skydive.live`: a viewer of a task.
    Live,
}

/// Why an invocation could not be decoded.
#[derive(Debug, thiserror::Error)]
pub enum OperationError {
    /// No operation of the package has the name.
    #[error("unknown operation {0}")]
    Unknown(String),
    /// The operation's arguments are refused.
    #[error(transparent)]
    Invalid(#[from] DecodeError),
}

impl Operation {
    /// Decodes the operation `name` and its arguments.
    pub fn parse(name: &str, args: serde_json::Value) -> Result<Self, OperationError> {
        if name == live::OPERATION {
            return jush_shared_types::decode_value::<live::LiveInput>(args)
                .map(|_| Self::Live)
                .map_err(OperationError::Invalid);
        }
        match name.strip_prefix(skydive::PREFIX) {
            Some(operation) => skydive::SkydiveOperation::parse(operation, args).map(Self::Skydive),
            None => Err(OperationError::Unknown(name.to_owned())),
        }
    }

    /// Every operation the package serves, as its descriptor lists them.
    pub fn names() -> impl Iterator<Item = &'static str> {
        skydive::OPERATIONS.iter().chain([&live::OPERATION]).copied()
    }
}
