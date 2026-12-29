//! What Jush keeps on the user's devices: the rules each device applies, which
//! whoever runs the core gives (`Starter::storage_rules`), the reports each
//! runner sends (`crates/runner/src/storage.rs`), which the core hands it
//! (`Starter::storage_reported`), and what a device removes when asked. The
//! core keeps neither the rules nor the reports.

use std::collections::HashSet;

use jush_command_protocol::scratch_name;
use jush_core_device_access::root_of;
use jush_core_store::StorageError;
use jush_device_interface::DeviceError;
use jush_runner_protocol::wire;
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use jush_web_api_protocol::storage::{
    CleanupCause, ConversationFiles, DeviceStorageReport, StorageAction, StorageCleanup, StorageRule, StorageRules,
};

use crate::Core;

/// Why a device's storage request was not done.
#[derive(Debug, thiserror::Error)]
pub enum StorageRequestError {
    #[error("the device is offline")]
    Offline,
    #[error("no such conversation")]
    UnknownConversation,
    #[error(transparent)]
    Device(#[from] DeviceError),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

/// The core's conversations as devices' reports name them.
pub struct StorageConversations {
    /// The conversations whose files a device reported.
    pub conversations: Vec<ReportedConversation>,
    /// Every conversation of the core.
    pub owned: Vec<ConversationId>,
}

/// A conversation whose files a device reported.
pub struct ReportedConversation {
    /// The name the report gives it.
    pub name: String,
    pub id: ConversationId,
    /// Whether an agent of it works now.
    pub running: bool,
}

impl Core {
    /// The rules for the user's devices, as whoever runs the core keeps them.
    pub async fn storage_rules(&self) -> Result<StorageRules, StorageError> {
        self.starter().storage_rules().await
    }

    /// Tells every device that is connected the rules whoever runs the core
    /// keeps now; the others hear them in their next welcome.
    pub fn send_storage_rules(&self, rules: StorageRules) {
        for (device, link) in self.devices().links() {
            if let Err(error) = link.set_storage_rules(wire_rules(rules)) {
                // A connection that closed hears them in its next welcome.
                tracing::info!(event = "storage_rules.unsent", device_id = %device, %error, "a device did not hear its new storage rules");
            }
        }
    }

    /// Hands what a device's runner measured to whoever runs the core.
    pub fn storage_reported(&self, device: &DeviceId, report: wire::StorageReport) {
        self.starter().storage_reported(device, report_of(report));
    }

    /// Has `device` remove what `action` names and measure again, and
    /// answers its new report.
    pub async fn device_storage(
        &self,
        device: &DeviceId,
        action: StorageAction,
    ) -> Result<DeviceStorageReport, StorageRequestError> {
        let action = match action {
            StorageAction::Measure => wire::StorageAction::Measure {},
            StorageAction::CleanUpTemporary => wire::StorageAction::CleanUpTemporary {},
            StorageAction::ClearCache => wire::StorageAction::ClearCache {},
            StorageAction::DeleteComponents => wire::StorageAction::DeleteComponents {},
            StorageAction::Conversation { conversation, empty } => {
                if self.store().conversation(conversation.clone()).await?.is_none() {
                    return Err(StorageRequestError::UnknownConversation);
                }
                // A conversation an agent works in loses only what it did not
                // use in the last day.
                let empty = empty && !self.conversation_running(&conversation);
                wire::StorageAction::Conversation { conversation: conversation.to_string(), empty }
            }
        };
        let link = self.devices().link(device).ok_or(StorageRequestError::Offline)?;
        Ok(report_of(link.storage(action).await?))
    }

    /// The core's conversations whose files `reports` name, and every one.
    pub async fn storage_conversations(
        &self,
        reports: &[DeviceStorageReport],
    ) -> Result<StorageConversations, StorageError> {
        let records = self.store().conversations().await?;
        let named: HashSet<&str> = reports
            .iter()
            .flat_map(|report| report.conversations.iter().map(|files| files.name.as_str()))
            .collect();
        let conversations = records
            .iter()
            .filter(|record| named.contains(scratch_name(record.id.as_str()).as_str()))
            .map(|record| ReportedConversation {
                name: scratch_name(record.id.as_str()),
                id: record.id.clone(),
                running: self.conversation_running(&record.id),
            })
            .collect();
        let owned = records.into_iter().map(|record| record.id).collect();
        Ok(StorageConversations { conversations, owned })
    }

    fn conversation_running(&self, conversation: &ConversationId) -> bool {
        self.control().retain(&root_of(conversation)) || self.agent().tree(&root_of(conversation)).is_some_and(|tree| tree.is_running())
    }
}

/// The rules as the runner wire carries them.
pub(crate) fn wire_rules(rules: StorageRules) -> wire::StorageRules {
    let rule = |rule: StorageRule| wire::StorageRule { unused_days: rule.unused_days, max_bytes: rule.max_bytes };
    wire::StorageRules { temporary: rule(rules.temporary), cache: rule(rules.cache) }
}

fn report_of(report: wire::StorageReport) -> DeviceStorageReport {
    let time = |time: wire::Timestamp| {
        jush_shared_types::Timestamp::from_millisecond(time.0).unwrap_or(jush_shared_types::Timestamp::UNIX_EPOCH)
    };
    DeviceStorageReport {
        measured_at: time(report.measured_at),
        disk_bytes: report.disk,
        disk_available_bytes: report.disk_available,
        components_bytes: report.components,
        conversations: report
            .conversations
            .into_iter()
            .map(|files| ConversationFiles {
                name: files.name,
                temporary_bytes: files.temporary,
                cache_bytes: files.cache,
                last_used_at: files.last_used.map(time),
            })
            .collect(),
        last_cleanup: report.last_cleanup.map(|cleanup| StorageCleanup {
            at: time(cleanup.at),
            cause: match cleanup.cause {
                wire::CleanupCause::Rules => CleanupCause::Rules,
                wire::CleanupCause::LowDisk => CleanupCause::LowDisk,
                wire::CleanupCause::User => CleanupCause::User,
            },
            removed_bytes: cleanup.removed_bytes,
        }),
    }
}
