//! The record of an upload, a file the user's page or ACP client sends before
//! the message that names it.

use jush_agent_store::attachments::{is_text, snippet, upload_media_type};
use jush_backend_database::StorageError;
use jush_backend_database::attachments::AttachmentRecord;
use jush_shared_types::BlobRef;
use jush_web_api_protocol::ids::UserId;

use crate::services::Services;

/// Records an upload of `user`'s of the blob `sha256` names, `size_bytes`
/// long, read from `opening`, the file's opening or all of it: the media type
/// the bytes say, else `sent`, the one they were sent as, and a text file's
/// snippet.
pub async fn record_upload(
    services: &Services,
    user: &UserId,
    name: &str,
    sent: &str,
    opening: &[u8],
    size_bytes: u64,
    sha256: BlobRef,
) -> Result<AttachmentRecord, StorageError> {
    let media_type = upload_media_type(sent, opening);
    // The record keeps the snippet, so a draft that names the upload shows
    // it on every page.
    let snippet = is_text(name, &media_type).then(|| snippet(opening));
    services
        .control
        .create_attachment(user.clone(), media_type, size_bytes, sha256, snippet)
        .await
}
