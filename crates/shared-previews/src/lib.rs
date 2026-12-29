//! Stills, posters, and waveforms from a snapshot, on the server or on a
//! device with the same bytes. The caller confirms the source, limits the
//! number of decoders, and owns any cache. No decoder opens a path or URL
//! supplied by the page.

use jush_shared_types::preview::BlobPreview;

pub mod recordings;
pub mod thumbnails;

/// Memory for decoded pictures and temporary space for recordings are
/// shared across all requests, even when several pages open together.
pub fn permits() -> usize {
    std::thread::available_parallelism().map(usize::from).unwrap_or(2).clamp(1, thumbnails::MAX_DECODERS)
}

/// Only the bytes decide which decoder to use, never a caller's extension.
pub fn recording(kind: &str, preset: BlobPreview) -> bool {
    preset == BlobPreview::Waveform || kind.starts_with("video/") || kind == "image/avif"
}
