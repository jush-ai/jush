//! The lookup belongs to the store. The same decoders serve a device copy.

pub use jush_shared_previews::thumbnails::{MAX_SOURCE_BYTES, Picture, Preview, generate};

/// What a preview lookup or generation ended with.
#[derive(Debug, Clone)]
pub enum PreviewOutcome {
    /// A WebP still or the waveform's JSON.
    Ready(Preview),
    /// No original blob exists in the user's namespace.
    Missing,
    /// A card or viewer plays the animation itself, not its first frame.
    Animation,
    /// The blob exists, but the browser must make its own preview.
    Fallback,
}
