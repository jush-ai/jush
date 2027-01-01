//! The uploads a frame's content names.
//!
//! An upload of the conversation's owner takes the conversation's next
//! attachment number, `a7`, from the sequence `jush attachment upload` takes
//! its numbers from. It becomes its native media block, when it has one, then
//! its attachment record.
//!
//! Nothing is written to a device, so a slow or broken link to it never holds a
//! send and no stopped Cloud wakes for one: a command that needs the file
//! fetches it with `jush attachment download`.
//!
//! The medium references the upload's own blob, or the blob of the image fitted
//! from it, which is stored here, and its bytes go to the session with it. An
//! upload that is gone, another user's, or whose bytes are missing becomes the
//! text that says it is not available.

use jush_agent_store::attachments::{
    MODEL_MEDIA_MAX_BYTES, Upload, UploadContent, is_model_media, unavailable, upload_blocks,
};
use jush_agent_store::media::HeldMedia;
use jush_agent_store::pixels::{has_pixel_size, image_size, pixel_size};
use jush_shared_types::{B64Bytes, UserContentBlock};
use jush_web_api_protocol::ids::{AttachmentId, ConversationId};

use crate::DeviceShard;
use crate::attachment_commands::{Numbering, Unnumbered, commit};

impl dyn DeviceShard + '_ {
    /// The blocks the upload `reference` becomes in a message of the user's
    /// conversation `id` under `file_name`, numbered as the conversation's
    /// next attachment, with the bytes of its medium, or why it cannot. An image
    /// may become WebP when `webp` says so.
    pub async fn resolve_upload(
        &self,
        id: &ConversationId,
        reference: &str,
        file_name: &str,
        webp: bool,
    ) -> Result<(Vec<UserContentBlock>, HeldMedia), String> {
        let not_available = || Ok((vec![unavailable(reference)], HeldMedia::default()));
        let Ok(attachment) = AttachmentId::try_from(reference) else {
            return not_available();
        };
        let record = self.control().attachment(attachment).await.map_err(|error| error.to_string())?;
        let resolved = |outcome: &'static str| {
            tracing::info!(
                event = "attachment.resolved",
                conversation = %id,
                attachment = reference,
                outcome,
                by = "page",
                "an upload a message names was looked up"
            );
        };
        let Some(record) = record.filter(|record| record.owner == *self.user()) else {
            resolved("unknown");
            return not_available();
        };
        resolved("found");
        let blobs = self.blobs();
        let Some(opening) = blobs
            .opening(&record.sha256)
            .await
            .map_err(|error| error.to_string())?
        else {
            return not_available();
        };
        // Only media within the model inline ceiling is read whole into memory;
        // larger media and non-media files stay on storage and enter the
        // message as an `<attachment />` record using the 64 KiB opening alone.
        let need_whole = opening.size <= MODEL_MEDIA_MAX_BYTES
            && (is_model_media(&record.media_type) || has_pixel_size(&record.media_type));
        let whole = if need_whole {
            let Some(bytes) = blobs.get(&record.sha256).await.map_err(|error| error.to_string())? else {
                return not_available();
            };
            Some(bytes)
        } else {
            None
        };
        let pixels = match &whole {
            Some(bytes) => pixel_size(bytes.clone(), &record.media_type),
            None => image_size(&opening.bytes, &record.media_type),
        };
        let numbered = Unnumbered {
            name: file_name.to_owned(),
            media_type: record.media_type.clone(),
            size: opening.size,
            pixels,
            blob: record.sha256.clone(),
            // The user's file is no agent's upload.
            node: None,
            source: None,
            copies: Vec::new(),
        };
        let row = commit(self.tasks(), self.conversation_db(id), numbered, Numbering::Next, || {}).await?;
        let number = row.number.to_string();
        tracing::info!(
            event = "attachment.stored",
            conversation = %id,
            attachment = number.as_str(),
            bytes = row.size,
            by = "page",
            "an upload was numbered in a conversation"
        );
        let whole_b64 = whole.map(B64Bytes::from);
        let content = match whole_b64.as_ref() {
            Some(bytes) => UploadContent::Whole(bytes),
            None => UploadContent::Opening {
                size: opening.size,
                bytes: &opening.bytes,
            },
        };
        let upload = Upload {
            name: file_name,
            id: &number,
            media_type: &record.media_type,
            sha256: &record.sha256,
            content,
        };
        upload_blocks(upload, webp, &blobs).await.map_err(|error| error.to_string())
    }
}
