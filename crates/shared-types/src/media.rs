//! The binary types a model can receive natively
//! (`crates/shared-types/src/model.rs`).
//!
//! The set is closed: bytes are known by their magic numbers or not at all,
//! never by guessing from a name. The command wire recognizes them
//! (`jush_command_protocol::sniff_media_type`), so that a runner tells a medium
//! without linking this crate.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{FileExtension, Model, file_extension_support};

/// Whether a model reads a medium as an image, a video, a recording or a
/// document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModelMediaKind {
    Image,
    Video,
    Audio,
    Document,
}

impl ModelMediaKind {
    /// The word a text names the kind by: `image`, `video`, `audio` or
    /// `document`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Video => "video",
            Self::Audio => "audio",
            Self::Document => "document",
        }
    }
}

/// A media type a model can receive, with the extension a model's catalog
/// accepts it by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ModelMediaType {
    pub media_type: &'static str,
    pub kind: ModelMediaKind,
    pub extension: FileExtension,
}

/// Every media type a model can receive natively.
pub const MODEL_MEDIA_TYPES: [ModelMediaType; 15] = [
    media("image/png", ModelMediaKind::Image, FileExtension::Png),
    media("image/jpeg", ModelMediaKind::Image, FileExtension::Jpeg),
    media("image/gif", ModelMediaKind::Image, FileExtension::Gif),
    media("image/webp", ModelMediaKind::Image, FileExtension::Webp),
    media("video/mp4", ModelMediaKind::Video, FileExtension::Mp4),
    media("video/x-m4v", ModelMediaKind::Video, FileExtension::M4v),
    media("video/quicktime", ModelMediaKind::Video, FileExtension::Mov),
    media("video/webm", ModelMediaKind::Video, FileExtension::Webm),
    media("audio/mpeg", ModelMediaKind::Audio, FileExtension::Mp3),
    media("audio/wav", ModelMediaKind::Audio, FileExtension::Wav),
    media("audio/ogg", ModelMediaKind::Audio, FileExtension::Ogg),
    media("audio/flac", ModelMediaKind::Audio, FileExtension::Flac),
    media("audio/aiff", ModelMediaKind::Audio, FileExtension::Aiff),
    media("audio/mp4", ModelMediaKind::Audio, FileExtension::M4a),
    media("application/pdf", ModelMediaKind::Document, FileExtension::Pdf),
];

const fn media(
    media_type: &'static str,
    kind: ModelMediaKind,
    extension: FileExtension,
) -> ModelMediaType {
    ModelMediaType {
        media_type,
        kind,
        extension,
    }
}

/// The entry of [`MODEL_MEDIA_TYPES`] for `media_type`, if a model can
/// receive it.
pub fn model_media_type_for(media_type: &str) -> Option<&'static ModelMediaType> {
    MODEL_MEDIA_TYPES
        .iter()
        .find(|entry| entry.media_type == media_type)
}

/// Whether `model`'s catalog says it reads images natively, any of the image
/// types a model can receive. Unknown support counts as no.
pub fn model_reads_images(model: &Model) -> bool {
    MODEL_MEDIA_TYPES
        .iter()
        .filter(|entry| entry.kind == ModelMediaKind::Image)
        .any(|entry| model_accepts_media_type(model, entry.media_type))
}

/// Whether `model`'s catalog says it reads `media_type` natively. Unknown
/// support counts as no.
pub fn model_accepts_media_type(model: &Model, media_type: &str) -> bool {
    let Some(entry) = model_media_type_for(media_type) else {
        return false;
    };
    file_extension_support(model.accepted_extensions.as_deref(), entry.extension) == Some(true)
}

/// Parses a `W:H` aspect ratio string, supporting integers (`16:9`) and finite
/// decimals (`19.5:9`, reduced to exact lowest terms `13:6`). Returns `None`
/// for non-positive or malformed inputs.
pub fn parse_aspect_ratio(text: &str) -> Option<(u32, u32)> {
    let (w_str, h_str) = text.split_once(':')?;
    let (w_num, w_scale) = parse_decimal(w_str.trim())?;
    let (h_num, h_scale) = parse_decimal(h_str.trim())?;
    let scale = w_scale.max(h_scale);
    let width = w_num.checked_mul(10u64.checked_pow(scale - w_scale)?)?;
    let height = h_num.checked_mul(10u64.checked_pow(scale - h_scale)?)?;
    if width == 0 || height == 0 {
        return None;
    }
    let (width, height) = if scale > 0 {
        let divisor = gcd(width, height);
        (width / divisor, height / divisor)
    } else {
        (width, height)
    };
    Some((u32::try_from(width).ok()?, u32::try_from(height).ok()?))
}

fn parse_decimal(text: &str) -> Option<(u64, u32)> {
    if text.is_empty() {
        return None;
    }
    match text.split_once('.') {
        None => {
            if !text.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            Some((text.parse().ok()?, 0))
        }
        Some((int_part, frac_part)) => {
            if int_part.is_empty()
                || frac_part.is_empty()
                || frac_part.len() > 4
                || !int_part.bytes().all(|b| b.is_ascii_digit())
                || !frac_part.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            let combined = format!("{int_part}{frac_part}");
            Some((combined.parse().ok()?, frac_part.len() as u32))
        }
    }
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}
