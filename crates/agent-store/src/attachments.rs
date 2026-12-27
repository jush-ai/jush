//! What an uploaded file becomes (`crates/backend-device-access/src/uploads.rs`).
//!
//! This module decides the media type and, for a text file, the opening the
//! upload is recorded with. It also decides the blocks the upload becomes in a
//! message once the backend has written it to the conversation's device. The
//! backend's upload route and its content resolution both use these rules; the
//! agent never reads a file's bytes itself.

use jush_command_protocol::sniff_media_type;
use jush_shared_types::{
    Attachment, B64Bytes, BlobRef, DocumentSource, MediaSource, ModelMediaKind, UserContentBlock,
    char_offset, model_media_type_for,
};

use crate::{
    StoreError, images,
    media::{BlobStore, HeldMedia},
    pixels::pixel_size,
};

/// How much of a text file's opening a record keeps, in Unicode scalar
/// values: the record is kept in the database and read in every listing, so
/// it holds a preview, never the file.
pub const SNIPPET_MAX_CHARS: usize = 160;

/// How much of a text file is read for its opening: the preview needs no more,
/// and a whole file would be read for nothing.
const SNIPPET_READ_BYTES: usize = 4_096;

/// The extensions of files that are text whatever their media type says.
const TEXT_EXTENSIONS: [&str; 11] = [
    "txt", "md", "markdown", "log", "csv", "json", "yaml", "yml", "xml", "ini", "toml",
];

const PDF: &str = "application/pdf";

pub use jush_shared_types::MODEL_MEDIA_MAX_BYTES;

/// Whether `media_type` is a medium a model can read natively as an inline block
/// when within [`MODEL_MEDIA_MAX_BYTES`].
pub fn is_model_media(media_type: &str) -> bool {
    is_pdf(media_type) || model_media_type_for(media_type).is_some()
}

/// Whether the file `name` of `media_type` is text, which its record shows
/// by its opening.
pub fn is_text(name: &str, media_type: &str) -> bool {
    if media_type.starts_with("text/") {
        return true;
    }
    name.rsplit_once('.').is_some_and(|(_, extension)| {
        TEXT_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str())
    })
}

/// The opening of a text file whose bytes begin with `bytes`: leading blank
/// space dropped, line endings normalized, cut to [`SNIPPET_MAX_CHARS`].
pub fn snippet(bytes: &[u8]) -> String {
    let read = &bytes[..bytes.len().min(SNIPPET_READ_BYTES)];
    let text = String::from_utf8_lossy(read)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let opening = text.trim_start();
    opening[..char_offset(opening, SNIPPET_MAX_CHARS)].to_owned()
}

/// The media type an upload is recorded with: the one its bytes show when a
/// model can read them natively, as an image, a video, a recording or a PDF,
/// else the one it was sent with.
pub fn upload_media_type(sent: &str, bytes: &[u8]) -> String {
    sniff_media_type(bytes).map_or_else(|| sent.to_owned(), str::to_owned)
}

/// The bytes of an upload as [`upload_blocks`] receives them: whole when the
/// attachment is eligible to become an inline model medium, or only its
/// opening and total size otherwise so large files stay off the heap.
#[derive(Debug, Clone, Copy)]
pub enum UploadContent<'a> {
    Whole(&'a B64Bytes),
    Opening { size: u64, bytes: &'a [u8] },
}

impl<'a> UploadContent<'a> {
    fn size(self) -> u64 {
        match self {
            Self::Whole(bytes) => bytes.len() as u64,
            Self::Opening { size, .. } => size,
        }
    }

    fn opening(self) -> &'a [u8] {
        match self {
            Self::Whole(bytes) => bytes,
            Self::Opening { bytes, .. } => bytes,
        }
    }
}

/// An upload numbered as the conversation's attachment, as its message receives it.
#[derive(Debug, Clone, Copy)]
pub struct Upload<'a> {
    /// The name the user gave it.
    pub name: &'a str,
    /// Its number among the conversation's attachments, such as `a7`.
    pub id: &'a str,
    /// The media type it was recorded with ([`upload_media_type`]).
    pub media_type: &'a str,
    pub sha256: &'a BlobRef,
    pub content: UploadContent<'a>,
}

/// The blocks an upload becomes in a message.
///
/// The blocks are, in order:
///
/// 1. The medium a model reads natively, when the upload is within
///    [`MODEL_MEDIA_MAX_BYTES`] and is an image, a video, a recording or a PDF.
///    It references the upload's own blob, with its size in pixels, and its
///    bytes come with the blocks, for the session to hold.
/// 2. The file's record, with its opening when it is text.
///
/// An image enters fitted, as WebP only when `webp` says so
/// (`crate::images`). One that fitting changed references the fitted
/// image's blob, which is put into `blobs` first. Files larger than
/// [`MODEL_MEDIA_MAX_BYTES`] and files no provider reads natively stay the
/// record alone, which the model fetches with `jush attachment download`.
pub async fn upload_blocks(
    upload: Upload<'_>,
    webp: bool,
    blobs: &dyn BlobStore,
) -> Result<(Vec<UserContentBlock>, HeldMedia), StoreError> {
    let size_bytes = upload.content.size();
    let record = UserContentBlock::Attachment(Attachment {
        name: upload.name.to_owned(),
        id: upload.id.to_owned(),
        media_type: upload.media_type.to_owned(),
        size_bytes,
        sha256: upload.sha256.clone(),
        snippet: is_text(upload.name, upload.media_type).then(|| snippet(upload.content.opening())),
    });
    let mut held = HeldMedia::default();
    let medium = match upload.content {
        UploadContent::Opening { .. } => None,
        UploadContent::Whole(_) if size_bytes > MODEL_MEDIA_MAX_BYTES => None,
        UploadContent::Whole(bytes) => match sniff_media_type(bytes).and_then(model_media_type_for) {
            Some(media) if media.kind == ModelMediaKind::Image => {
                match images::fit(bytes.clone(), media.media_type, webp).await {
                    Ok(fitted) => {
                        let blob = if fitted.change == images::Change::None {
                            upload.sha256.clone()
                        } else {
                            blobs.put(fitted.data.clone()).await?
                        };
                        let size = pixel_size(fitted.data.clone().into_bytes(), fitted.media_type);
                        held.hold(blob.clone(), fitted.data);
                        Some(UserContentBlock::Image {
                            source: MediaSource::Ref {
                                r#ref: blob,
                                media_type: fitted.media_type.to_owned(),
                                width: size.map(|size| size.width),
                                height: size.map(|size| size.height),
                            },
                        })
                    }
                    Err(_) => None,
                }
            }
            Some(media) if media.kind == ModelMediaKind::Video => {
                let size = pixel_size(bytes.clone().into_bytes(), media.media_type);
                held.hold(upload.sha256.clone(), bytes.clone());
                Some(UserContentBlock::Video {
                    source: MediaSource::Ref {
                        r#ref: upload.sha256.clone(),
                        media_type: media.media_type.to_owned(),
                        width: size.map(|size| size.width),
                        height: size.map(|size| size.height),
                    },
                })
            }
            Some(media) if media.kind == ModelMediaKind::Audio => {
                held.hold(upload.sha256.clone(), bytes.clone());
                Some(UserContentBlock::Audio {
                    source: MediaSource::Ref {
                        r#ref: upload.sha256.clone(),
                        media_type: media.media_type.to_owned(),
                        width: None,
                        height: None,
                    },
                })
            }
            // A PDF by its bytes, or by the type it was sent with.
            Some(_) => document(&upload, bytes, &mut held),
            None if is_pdf(upload.media_type) => document(&upload, bytes, &mut held),
            None => None,
        },
    };
    Ok((medium.into_iter().chain([record]).collect(), held))
}

fn is_pdf(media_type: &str) -> bool {
    media_type.split(';').next().map(str::trim) == Some(PDF)
}

/// The document an upload of a PDF becomes, its bytes held.
fn document(upload: &Upload<'_>, bytes: &B64Bytes, held: &mut HeldMedia) -> Option<UserContentBlock> {
    held.hold(upload.sha256.clone(), bytes.clone());
    Some(UserContentBlock::Document {
        source: DocumentSource::Ref {
            r#ref: upload.sha256.clone(),
            media_type: PDF.to_owned(),
            file_name: upload.name.to_owned(),
        },
    })
}

/// The text an upload that is gone, or not the sender's, becomes.
pub fn unavailable(reference: &str) -> UserContentBlock {
    UserContentBlock::Text {
        text: format!("[attachment {reference} is not available]"),
    }
}
