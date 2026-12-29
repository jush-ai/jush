//! Uploads: a file's bytes go to the caller's blobs with one attachment record,
//! and a send, steer or edit frame names the upload by its id.

use jush_shared_types::{BlobRef, MAX_SAFE_INTEGER, Nullable, Timestamp};
use garde::Validate;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::rust::unwrap_or_skip;

use crate::ids::AttachmentId;

/// The chunk size and resumable-upload headers shared with runner pipes
/// (`crates/runner-protocol/src/wire/pipe_frames.rs`).
pub use jush_runner_protocol::wire::{UPLOAD_CHUNK_BYTES, UPLOAD_COMPLETE, UPLOAD_OFFSET};

/// The most bytes a single-request `POST /attachments` body accepts.
///
/// Kept only so older pages loaded before chunked uploads can finish single-shot
/// uploads up to 25 MiB; chunked uploads through `/attachments/uploads` have no
/// size cap.
pub const LEGACY_SINGLE_UPLOAD_MAX_BYTES: usize = 25 * 1024 * 1024;

/// `POST /attachments?name=&sha256=`: the file's name, which decides
/// whether the answer carries a text file's opening, as a message with the
/// file does, and the SHA-256 of its bytes. With a SHA-256 and no body, the
/// upload is of the blob the caller holds already; with a body, the bytes
/// must have it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(deny_unknown_fields)]
pub struct UploadQuery {
    #[garde(length(chars, min = 1, max = 255))]
    pub name: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "BlobRef")]
    #[garde(skip)]
    pub sha256: Option<BlobRef>,
}

/// `POST /attachments/uploads?name=&sha256=&size=`: starts a chunked resumable
/// upload of a file whose SHA-256 the page already hashed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(deny_unknown_fields)]
pub struct AttachmentUploadQuery {
    #[garde(length(chars, min = 1, max = 255))]
    pub name: String,
    #[schemars(with = "BlobRef")]
    #[garde(skip)]
    pub sha256: BlobRef,
    /// Optional total byte length of the file, used to choose a storage
    /// multipart part size that stays within S3/R2's 10,000-part limit for
    /// multi-hundred-GiB uploads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(inner(range(min = 1, max = MAX_SAFE_INTEGER)))]
    pub size: Option<u64>,
}

/// The answer of `POST /attachments/uploads`: either the blob was already held
/// and recorded, or an upload session is open for `chunkBytes`-sized `PUT`
/// chunks to `/attachments/uploads/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum AttachmentUploadAnswer {
    Done {
        attachment: AttachmentDto,
    },
    Pending {
        id: String,
        #[garde(range(max = MAX_SAFE_INTEGER))]
        chunk_bytes: u64,
    },
}

/// The answer of an upload that sent the file's bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttachmentAnswer {
    pub attachment: AttachmentDto,
}

/// The answer of an upload that named a SHA-256 and sent no bytes: 201 with
/// the upload of the blob the caller holds, or 200 with null when the
/// caller's blobs do not hold it, and the page sends the bytes next. A
/// missing blob is an answer, not a failure, since a browser logs every 4xx
/// in its console.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttachmentCheckAnswer {
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<AttachmentDto>")]
    pub attachment: Option<AttachmentDto>,
}

/// An upload as the composer shows it: the media type the backend read from
/// the file's bytes when it recognizes them, else the one it was sent with,
/// and a text file's opening.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentDto {
    pub id: AttachmentId,
    pub media_type: String,
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub size_bytes: u64,
    /// The bytes in the caller's blobs.
    pub sha256: BlobRef,
    pub created_at: Timestamp,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "String")]
    pub snippet: Option<String>,
}

/// The derived objects a blob route serves for `thumb`: a WebP still or the
/// duration and loudness of a recording. The set is finite so the cache of
/// one file cannot grow with the number of different screens showing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BlobPreview {
    Sm,
    Md,
    Lg,
    Xl,
    Xxl,
    Waveform,
}

impl BlobPreview {
    /// In order of size, for the page to pick the first that fits and for
    /// collection to remove every derived object with its source.
    pub const ALL: [Self; 6] = [Self::Sm, Self::Md, Self::Lg, Self::Xl, Self::Xxl, Self::Waveform];

    /// The query and cache-key name of this preset.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sm => "sm",
            Self::Md => "md",
            Self::Lg => "lg",
            Self::Xl => "xl",
            Self::Xxl => "xxl",
            Self::Waveform => "waveform",
        }
    }

    /// Longest side in display pixels; the waveform has no intrinsic size.
    pub const fn max_side(self) -> Option<u32> {
        match self {
            Self::Sm => Some(160),
            Self::Md => Some(640),
            Self::Lg => Some(1280),
            Self::Xl => Some(2560),
            Self::Xxl => Some(4096),
            Self::Waveform => None,
        }
    }
}

/// What an inline player draws before the recording itself loads.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct AudioWaveform {
    pub seconds: f64,
    /// Relative root mean square loudness across channels, in equal spans.
    pub levels: Vec<u8>,
}

/// The number of bars the inline player's waveform has room for.
pub const WAVEFORM_BARS: usize = 80;

/// An attachment as a reply shows it, which a share's
/// `GET /shares/:token/attachments/:attachment` answers.
pub use jush_conversation_lane_protocol::{AttachmentSourceDto, ConversationAttachment};
