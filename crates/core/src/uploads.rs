//! The record of an upload, a file the user's page or ACP client sends before
//! the message that names it.

use jush_agent_store::attachments::{is_text, snippet, upload_media_type};
use jush_core_store::StorageError;
use jush_core_store::attachments::AttachmentRecord;
use jush_core_store::store::CoreStore;
use jush_shared_types::BlobRef;

/// Records in `store` an upload of the blob `sha256` names, `size_bytes`
/// long, read from `opening`, the file's opening or all of it: the media type
/// the bytes say, else `sent`, the one they were sent as, and a text file's
/// snippet.
pub async fn record_upload(
    store: &CoreStore,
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
    store.create_attachment(media_type, size_bytes, sha256, snippet).await
}
