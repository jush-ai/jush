//! How an operation fails, in the words the agent reads and with the code a
//! script branches on.

use jush_command_package_skydive_protocol::skydive::{SkydiveErrorCode, TaskId};

#[derive(Debug, thiserror::Error)]
pub enum SkydiveError {
    #[error("{0}")]
    Usage(String),
    #[error("{0} is not a task of this conversation on this device, or its files were cleaned up; jush skydive list shows what is")]
    NotFound(TaskId),
    #[error("no screen answers at {address}: {reason}")]
    SurfaceGone { address: String, reason: String },
    /// A task's connection failed, for this reason, after so long.
    #[error("{id} failed after {after}: {reason}")]
    Failed { id: TaskId, after: String, reason: String },
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("the operation was cancelled")]
    Cancelled,
}

impl SkydiveError {
    pub fn code(&self) -> SkydiveErrorCode {
        match self {
            Self::Usage(_) => SkydiveErrorCode::InvalidInput,
            Self::NotFound(_) => SkydiveErrorCode::TaskNotFound,
            Self::SurfaceGone { .. } => SkydiveErrorCode::SurfaceGone,
            Self::Failed { .. } => SkydiveErrorCode::TaskFailed,
            Self::Io(_) => SkydiveErrorCode::IoError,
            Self::Cancelled => SkydiveErrorCode::Cancelled,
        }
    }

    /// The exit status it ends the command with: 2 for a usage error, 130
    /// for a cancellation, 1 otherwise.
    pub fn exit_code(&self) -> u8 {
        match self.code() {
            SkydiveErrorCode::InvalidInput => 2,
            SkydiveErrorCode::Cancelled => 130,
            _ => 1,
        }
    }
}
