//! Derived WebP thumbnails for raster image blobs.
//!
//! Each thumbnail fits inside a fixed preset's longest side (`ThumbnailSize`),
//! preserving aspect ratio and never enlarging smaller images. Unsupported,
//! non-raster, oversized, or undecodable inputs yield `None` so the caller
//! falls back cleanly to streaming the original blob.

use std::io::Cursor;
use std::os::raw::c_int;

use bytes::Bytes;
use fast_image_resize::images::{Image, ImageRef};
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use jush_web_api_protocol::attachments::ThumbnailSize;

/// The largest source blob read into memory for thumbnail generation (64 MiB):
/// larger blobs fall back to streaming so a multi-gigabyte file cannot exhaust
/// server memory.
pub const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;

/// The most memory decoding one source image may take (256 MiB): stops
/// decompression bombs, matching `crates/agent-store/src/images.rs`.
const MAX_DECODE_BYTES: u64 = 256 * 1024 * 1024;

/// Lossy WebP quality factor: keeps UI screenshots crisp while shrinking 4K
/// captures by ~99%.
const WEBP_QUALITY: f32 = 82.0;

/// What a thumbnail lookup or generation ended with.
#[derive(Debug, Clone)]
pub enum ThumbnailOutcome {
    /// Encoded WebP thumbnail bytes ready to serve.
    Ready(Bytes),
    /// No original blob exists in the user's namespace.
    Missing,
    /// The blob exists, but cannot or should not be thumbnailed: serve original.
    Fallback,
}

/// Decodes a raster image blob, applies EXIF orientation, resizes to `size`
/// without upscaling, and encodes lossy WebP (preserving transparency when
/// present). Returns `None` for non-raster, unsupported, or undecodable bytes.
pub fn generate(source: &[u8], size: ThumbnailSize) -> Option<Bytes> {
    let format = image::guess_format(source).ok()?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif
    ) {
        return None;
    }

    let mut reader = ImageReader::with_format(Cursor::new(source), format);
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits.clone());

    let mut decoder = reader.into_decoder().ok()?;
    let (raw_width, raw_height) = decoder.dimensions();
    if raw_width == 0 || raw_height == 0 {
        return None;
    }
    let decoded_bytes = decoder.total_bytes();
    // `into_decoder()` + `DynamicImage::from_decoder()` skips `ImageReader::decode()`'s
    // `limits.reserve(decoder.total_bytes())`. Check it explicitly and budget for
    // the decoded pixels plus an RGBA8 orientation/conversion buffer.
    let rgba_bytes = u64::from(raw_width)
        .checked_mul(u64::from(raw_height))?
        .checked_mul(4)?;
    if decoded_bytes.checked_add(rgba_bytes)? > MAX_DECODE_BYTES {
        return None;
    }
    limits.reserve(decoded_bytes).ok()?;
    decoder.set_limits(limits).ok()?;

    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut image = DynamicImage::from_decoder(decoder).ok()?;
    image.apply_orientation(orientation);

    let (width, height) = (image.width(), image.height());
    if width == 0 || height == 0 {
        return None;
    }
    let (target_width, target_height) = target_dimensions(width, height, size.max_side());

    if image.color().has_alpha() {
        let rgba = image.into_rgba8();
        let has_transparency = rgba.pixels().any(|pixel| pixel.0[3] < 255);
        if has_transparency {
            return resize_and_encode_rgba(rgba.as_raw(), width, height, target_width, target_height);
        }
        let rgb = DynamicImage::ImageRgba8(rgba).into_rgb8();
        return resize_and_encode_rgb(rgb.as_raw(), width, height, target_width, target_height);
    }

    let rgb = image.into_rgb8();
    resize_and_encode_rgb(rgb.as_raw(), width, height, target_width, target_height)
}

/// Computes target dimensions fitting inside `max_side` on the longest side,
/// preserving aspect ratio, clamping the shorter side to at least 1 px, and
/// never enlarging smaller images.
fn target_dimensions(width: u32, height: u32, max_side: u32) -> (u32, u32) {
    let long = width.max(height);
    if long <= max_side {
        return (width, height);
    }
    let scale = |side: u32| -> u32 {
        (((u64::from(side) * u64::from(max_side)) + u64::from(long) / 2) / u64::from(long))
            .max(1) as u32
    };
    if width >= height {
        (max_side, scale(height))
    } else {
        (scale(width), max_side)
    }
}

fn resize_and_encode_rgb(
    rgb: &[u8],
    width: u32,
    height: u32,
    target_width: u32,
    target_height: u32,
) -> Option<Bytes> {
    if (target_width, target_height) == (width, height) {
        return encode_webp_rgb(rgb, width, height);
    }
    let src = ImageRef::new(width, height, rgb, PixelType::U8x3).ok()?;
    let mut dst = Image::new(target_width, target_height, PixelType::U8x3);
    let mut resizer = Resizer::new();
    let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::CatmullRom));
    resizer.resize(&src, &mut dst, &options).ok()?;
    encode_webp_rgb(dst.buffer(), target_width, target_height)
}

fn resize_and_encode_rgba(
    rgba: &[u8],
    width: u32,
    height: u32,
    target_width: u32,
    target_height: u32,
) -> Option<Bytes> {
    if (target_width, target_height) == (width, height) {
        return encode_webp_rgba(rgba, width, height);
    }
    // `ResizeOptions::new()` enables `mul_div_alpha: true` by default, so
    // `fast_image_resize` handles premultiplied alpha natively without a
    // second pass or extra source buffer.
    let src = ImageRef::new(width, height, rgba, PixelType::U8x4).ok()?;
    let mut dst = Image::new(target_width, target_height, PixelType::U8x4);
    let mut resizer = Resizer::new();
    let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::CatmullRom));
    resizer.resize(&src, &mut dst, &options).ok()?;
    encode_webp_rgba(dst.buffer(), target_width, target_height)
}

/// Frees a buffer allocated by `libwebp` when dropped.
struct WebpBuffer(*mut u8);

impl Drop for WebpBuffer {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was allocated by `WebPEncodeRGB` / `WebPEncodeRGBA`
            // and is freed once here via `WebPFree`.
            unsafe {
                libwebp_sys::WebPFree(self.0.cast());
            }
        }
    }
}

fn encode_webp_rgb(rgb: &[u8], width: u32, height: u32) -> Option<Bytes> {
    let w = c_int::try_from(width).ok()?;
    let h = c_int::try_from(height).ok()?;
    let stride = w.checked_mul(3)?;
    let expected = usize::try_from(stride).ok()?.checked_mul(usize::try_from(h).ok()?)?;
    if rgb.len() < expected {
        return None;
    }
    let mut output: *mut u8 = std::ptr::null_mut();
    // SAFETY: `rgb` holds at least `stride * height` bytes, and `output` is
    // immediately wrapped in `WebpBuffer` so it is always freed via `WebPFree`.
    let len = unsafe {
        libwebp_sys::WebPEncodeRGB(rgb.as_ptr(), w, h, stride, WEBP_QUALITY, &mut output)
    };
    let guard = WebpBuffer(output);
    if len == 0 || guard.0.is_null() {
        return None;
    }
    // SAFETY: `libwebp` returned a non-null buffer of `len` initialized bytes.
    let slice = unsafe { std::slice::from_raw_parts(guard.0, len) };
    Some(Bytes::copy_from_slice(slice))
}

fn encode_webp_rgba(rgba: &[u8], width: u32, height: u32) -> Option<Bytes> {
    let w = c_int::try_from(width).ok()?;
    let h = c_int::try_from(height).ok()?;
    let stride = w.checked_mul(4)?;
    let expected = usize::try_from(stride).ok()?.checked_mul(usize::try_from(h).ok()?)?;
    if rgba.len() < expected {
        return None;
    }
    let mut output: *mut u8 = std::ptr::null_mut();
    // SAFETY: `rgba` holds at least `stride * height` bytes, and `output` is
    // immediately wrapped in `WebpBuffer` so it is always freed via `WebPFree`.
    let len = unsafe {
        libwebp_sys::WebPEncodeRGBA(rgba.as_ptr(), w, h, stride, WEBP_QUALITY, &mut output)
    };
    let guard = WebpBuffer(output);
    if len == 0 || guard.0.is_null() {
        return None;
    }
    // SAFETY: `libwebp` returned a non-null buffer of `len` initialized bytes.
    let slice = unsafe { std::slice::from_raw_parts(guard.0, len) };
    Some(Bytes::copy_from_slice(slice))
}
