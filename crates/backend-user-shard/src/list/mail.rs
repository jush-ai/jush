//! The server side of `conversation send`. An ordinary message reaches a
//! checkpoint before its sender can ask for a reply. A reply is a separate
//! delivery, addressed to the work that asked, never to the latest caller.

use jush_core::{Core, DeliveryFailure};
use jush_core_device_access::{attachments, root_of};
use jush_core_store::{StorageError, conversation_attachments, plugin_values, tree};
use jush_plugin_conversations::{PLUGIN, protocol::{Post, Posted}, wakes::Wake};
use jush_plugin_host::{PluginMessage, store::{ValueWrite, Written}};
use jush_plugin_interface::Delivery;
use jush_shared_types::{BlockId, SentBy, Timestamp};
use jush_web_api_protocol::ids::ConversationId;

use super::pools::runtime;

pub(super) async fn post(core: &Core, post: Post) -> Result<Posted, String> {
    let Post { from, to, id, text, lead, facts, labels, assignment } = post;
    if from == to { return Ok(Posted::Rejected("this is the sending conversation".to_owned())) }
    let text = match attachments::carry(core.device_core(), &from, &to, &text).await {
        Ok(carried) => carried,
        Err(error) => return Ok(Posted::Rejected(format!("the attachments the message names were not carried: {error}"))),
    };
    let sent_by = SentBy { plugin: PLUGIN.to_owned(), unread: false, facts };
    let message = PluginMessage { id, text, sent_by, labels, assignment };
    let delivery = Delivery::Join { lead: Some(lead), continues: false };
    match core.send_plugin_input(&to, delivery, message).await {
        Ok(receipt) => Ok(Posted::Delivered { waits_until: receipt.waits_until }),
        Err(DeliveryFailure::Rejected(reason)) => Ok(Posted::Rejected(reason.to_string())),
        Err(DeliveryFailure::Unconfirmed(error)) => Err(error.to_string()),
    }
}

pub(super) async fn register(core: &Core, job: String, mut wake: Wake) -> Result<bool, StorageError> {
    if wake.sender_agent != root_of(&wake.sender) { return Ok(false) }
    let written = runtime(core).index.request_address(wake.sender.clone(), job, move |tx, guard| {
        wake.guard = guard;
        let write = ValueWrite {
            plugin: PLUGIN.to_owned(), key: wake.key(), revision: None, blobs: Vec::new(),
            document: serde_json::to_value(wake).expect("a request encodes"),
        };
        plugin_values::write_in(tx, write)
    }).await?;
    Ok(matches!(written, Some(Written::Revision(_))))
}

pub(super) async fn prepare(
    core: &Core, from: ConversationId, to: ConversationId, text: String,
) -> (String, Timestamp) {
    let carried = attachments::carry(core.device_core(), &from, &to, &text).await.unwrap_or_else(|error| {
        tracing::warn!(event = "wake.attachment_unavailable", %from, %to, %error);
        conversation_attachments::without_files(&text)
    });
    (carried, core.store().now())
}

/// Only the timestamp is recovered here. Delivery still compares the
/// entire message and its purpose before acknowledging it.
pub(super) async fn prepared_at(core: &Core, to: ConversationId, id: BlockId) -> Result<Timestamp, StorageError> {
    let node = root_of(&to);
    let at = core.store().databases().read(&to, move |db| {
        let mut at = None;
        tree::checked_delivery(db, &node, &id, |saved| { at = Some(saved.timestamp); true })?;
        Ok(at)
    }).await?;
    Ok(at.flatten().unwrap_or_else(|| core.store().now()))
}
