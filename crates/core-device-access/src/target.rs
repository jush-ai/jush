//! Where a conversation's work runs
//! (`crates/core-store/src/selection.rs`): its target resolved to a device
//! and the directory its work starts in there.
//!
//! The core store's one rule owns the resolution.

use jush_core_store::StorageError;
use jush_core_store::conversation_index::{ConversationRecord, ExecutionTarget};

use crate::DeviceCore;

impl dyn DeviceCore + '_ {
    /// The conversation's target as its device and directory. Resolving
    /// never starts a machine.
    pub async fn resolve_target(&self, record: &ConversationRecord) -> Result<ExecutionTarget, StorageError> {
        self.store().execution_target(record.target.clone()).await
    }
}
