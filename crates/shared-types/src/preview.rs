//! The finite set of previews that the owner of a snapshot can produce.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Bound each in-memory source, for both still generation and the page's
/// cache of the last large picture. Larger originals can still stream.
pub const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;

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
