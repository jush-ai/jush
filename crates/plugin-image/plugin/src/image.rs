//! What `jush image` does:
//!
//! 1. It reads the call's prompt and, for an edit, its images from the device the
//!    command runs on.
//! 2. It asks the Providers service for one image.
//! 3. It decodes the image whole and writes it to stdout in the format asked
//!    for, PNG by default.
//! 4. It says on stderr what came back, with a warning for each option the
//!    result did not honour.
//!
//! A failure is told in the design's words.

use std::io::Cursor;

use jush_device_interface::RpcInvocation;
use jush_plugin_interface::{
    ImageAsk, ImageFormat as AskFormat, ImageGifAsk, ImageInput, ImageKind, PluginError, PluginPort,
};
use jush_plugin_media::{
    decode_args, fits, fits_resolution, models, parse_aspect, parse_size, prompt, read_images,
    read_mask, refused, required_model,
};
use jush_shared_types::MediaKind;
use jush_shared_types::whole_image;
use image::{
    AnimationDecoder as _, DynamicImage, GenericImageView as _, ImageDecoder as _, ImageFormat,
    ImageReader, Limits, codecs::{gif::GifDecoder, jpeg::JpegEncoder},
};

use crate::commands::{EditArgs, Format, GenerateArgs, ModelsArgs};

/// The most memory decoding the image made may take: a small file can declare a
/// huge picture, and decoding it would otherwise take memory without end.
const MAX_DECODE_BYTES: u64 = 512 * 1024 * 1024;

/// Common options shared by `generate` and `edit`.
struct CommonOptions {
    prompt: String,
    model: Option<String>,
    provider: Option<String>,
    aspect: Option<String>,
    size: Option<String>,
    resolution: Option<String>,
    quality: Option<String>,
    thinking: Option<String>,
    transparent: Option<bool>,
    moderation: Option<String>,
    seed: Option<u64>,
    search: Option<bool>,
    format: Format,
    compression: Option<u8>,
    frames: Option<u32>,
    frame_ms: Option<u32>,
}

/// Runs the leaf `invocation` names.
pub(crate) async fn run(invocation: RpcInvocation, port: &PluginPort) -> Result<u8, PluginError> {
    match invocation.path.last().map(String::as_str) {
        Some("generate") => {
            let args: GenerateArgs = decode_args(&invocation)?;
            let format = args.format.unwrap_or_default();
            let ask = build_ask(
                port,
                CommonOptions {
                    prompt: args.prompt,
                    model: args.model,
                    provider: args.provider,
                    aspect: args.aspect,
                    size: args.size,
                    resolution: args.resolution,
                    quality: args.quality,
                    thinking: args.thinking,
                    transparent: args.transparent,
                    moderation: args.moderation,
                    seed: args.seed,
                    search: args.search,
                    format,
                    compression: args.compression,
                    frames: args.frames,
                    frame_ms: args.frame_ms,
                },
            )
            .await?;
            make(&invocation, port, ask, format).await
        }
        Some("edit") => {
            let args: EditArgs = decode_args(&invocation)?;
            let format = args.format.unwrap_or_default();
            if args.mask.is_some() && format == Format::Gif {
                return Err(PluginError::failed("--mask cannot be used with --format gif"));
            }
            let mut ask = build_ask(
                port,
                CommonOptions {
                    prompt: args.prompt,
                    model: args.model,
                    provider: args.provider,
                    aspect: args.aspect,
                    size: args.size,
                    resolution: args.resolution,
                    quality: args.quality,
                    thinking: args.thinking,
                    transparent: args.transparent,
                    moderation: args.moderation,
                    seed: args.seed,
                    search: args.search,
                    format,
                    compression: args.compression,
                    frames: args.frames,
                    frame_ms: args.frame_ms,
                },
            )
            .await?;
            ask.input_fidelity = non_empty(args.input_fidelity);
            ask.images = read_images(port, &args.image).await?;
            if let Some(mask_path) = &args.mask {
                let mask = read_mask(port, mask_path).await?;
                let base_path = args.image.first().cloned();
                let base = ask.images.first().cloned();
                let mask_bytes = mask.bytes.clone();
                let mask_label = mask_path.clone();
                tokio::task::spawn_blocking(move || {
                    validate_mask(&mask_label, mask_bytes.as_bytes(), base_path.as_deref(), base.as_ref())
                })
                .await
                .map_err(|error| PluginError::failed(format!("the mask's validation stopped: {error}")))??;
                ask.mask = Some(mask);
            }
            make(&invocation, port, ask, format).await
        }
        Some("models") => {
            let args: ModelsArgs = decode_args(&invocation)?;
            models(&invocation, port, MediaKind::Image, args.model).await
        }
        _ => Err(PluginError::failed(format!("no command \"{}\"", invocation.path.join(" ")))),
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

/// Validates and builds the call's [`ImageAsk`] from common CLI arguments.
async fn build_ask(port: &PluginPort, options: CommonOptions) -> Result<ImageAsk, PluginError> {
    let model = required_model(options.model, MediaKind::Image)?;
    let aspect = options.aspect.as_deref().map(parse_aspect).transpose()?;
    let size = options.size.as_deref().map(parse_size).transpose()?;
    let resolution = non_empty(options.resolution);
    let transparent = options.transparent == Some(true);
    let search = options.search == Some(true);

    if size.is_some() && aspect.is_some() {
        return Err(PluginError::failed("--size and --aspect cannot be used together"));
    }
    if size.is_some() && resolution.is_some() {
        return Err(PluginError::failed("--size and --resolution cannot be used together"));
    }
    if transparent && options.format == Format::Jpeg {
        return Err(PluginError::failed("--transparent cannot be used with --format jpeg"));
    }
    if transparent && options.format == Format::Gif {
        return Err(PluginError::failed("--transparent cannot be used with --format gif"));
    }
    if search && options.format == Format::Svg {
        return Err(PluginError::failed("--search cannot be used with --format svg"));
    }
    if let Some(compression) = options.compression {
        if compression > 100 {
            return Err(PluginError::failed("--compression must be between 0 and 100"));
        }
        if !matches!(options.format, Format::Jpeg | Format::Webp) {
            return Err(PluginError::failed("--compression can only be used with --format jpeg or webp"));
        }
    }
    let gif = if options.frames.is_some() || options.frame_ms.is_some() {
        if options.format != Format::Gif {
            return Err(PluginError::failed("--frames and --frame-ms can only be used with --format gif"));
        }
        if options.frames.is_some_and(|count| !(2..=16).contains(&count)) {
            return Err(PluginError::failed("--frames must be between 2 and 16"));
        }
        if options.frame_ms.is_some_and(|ms| !(20..=2000).contains(&ms)) {
            return Err(PluginError::failed("--frame-ms must be between 20 and 2000"));
        }
        Some(ImageGifAsk {
            frame_count: options.frames,
            frame_duration_ms: options.frame_ms,
        })
    } else {
        None
    };

    let prompt = prompt(port, options.prompt).await?;
    Ok(ImageAsk {
        prompt,
        images: Vec::new(),
        aspect,
        size,
        resolution,
        quality: non_empty(options.quality),
        thinking: non_empty(options.thinking),
        transparent,
        mask: None,
        input_fidelity: None,
        moderation: non_empty(options.moderation),
        seed: options.seed,
        search,
        format: to_ask_format(options.format),
        compression: options.compression,
        gif,
        model,
        provider: options.provider,
    })
}

fn to_ask_format(format: Format) -> AskFormat {
    match format {
        Format::Png => AskFormat::Png,
        Format::Jpeg => AskFormat::Jpeg,
        Format::Webp => AskFormat::Webp,
        Format::Svg => AskFormat::Svg,
        Format::Gif => AskFormat::Gif,
    }
}

/// The image as written: raster (possibly re-encoded), vector SVG, or animated GIF.
enum Finished {
    Raster {
        encoded: Option<Vec<u8>>,
        name: &'static str,
        width: u32,
        height: u32,
        transparent: bool,
        compression_skipped: bool,
    },
    Svg {
        size_bytes: usize,
    },
    Gif {
        width: u32,
        height: u32,
        frames: usize,
    },
}

/// Why the vendor's image was not written.
enum Unfinished {
    /// Not a valid image of the expected format, or one cut or corrupt.
    Unreadable,
    /// It decoded but did not encode in the format asked for.
    Unencoded(image::ImageError),
}

/// Validates that `mask_bytes` decodes cleanly as a complete PNG within
/// [`MAX_DECODE_BYTES`] and, when a base image is given, matches its pixel
/// dimensions. Does not inspect pixel content, because OpenAI uses alpha and
/// Google uses luminance.
fn validate_mask(
    mask_path: &str,
    mask_bytes: &[u8],
    base_path: Option<&str>,
    base: Option<&ImageInput>,
) -> Result<(), PluginError> {
    let mask = whole_image::decode(mask_bytes, ImageFormat::Png, MAX_DECODE_BYTES)
        .map_err(|_| PluginError::failed(format!("{mask_path}: invalid or corrupt PNG mask")))?;
    let (mask_w, mask_h) = mask.dimensions();
    if let Some(base) = base {
        let base_format = match base.kind {
            ImageKind::Png => ImageFormat::Png,
            ImageKind::Jpeg => ImageFormat::Jpeg,
            ImageKind::Webp => ImageFormat::WebP,
        };
        let (base_w, base_h) = ImageReader::with_format(Cursor::new(base.bytes.as_bytes()), base_format)
            .into_dimensions()
            .map_err(|_| {
                let label = base_path.unwrap_or("base image");
                PluginError::failed(format!("{label}: could not read image dimensions"))
            })?;
        if (mask_w, mask_h) != (base_w, base_h) {
            return Err(PluginError::failed(format!(
                "{mask_path}: mask dimensions ({mask_w}×{mask_h}) must match the base image ({base_w}×{base_h})"
            )));
        }
    }
    Ok(())
}

/// Validates and, when needed, converts `bytes` into `format`.
fn finish(bytes: &[u8], format: Format, compression: Option<u8>, compressed: bool) -> Result<Finished, Unfinished> {
    match format {
        Format::Svg => finish_svg(bytes),
        Format::Gif => finish_gif(bytes),
        Format::Png | Format::Jpeg | Format::Webp => finish_raster(bytes, format, compression, compressed),
    }
}

/// Validates UTF-8 SVG markup containing an `<svg` element.
fn finish_svg(bytes: &[u8]) -> Result<Finished, Unfinished> {
    let text = std::str::from_utf8(bytes).map_err(|_| Unfinished::Unreadable)?;
    let lower = text.to_ascii_lowercase();
    if !lower.contains("<svg") {
        return Err(Unfinished::Unreadable);
    }
    Ok(Finished::Svg { size_bytes: bytes.len() })
}

/// Validates an animated GIF stream within [`MAX_DECODE_BYTES`] and reads its
/// dimensions and frame count.
fn finish_gif(bytes: &[u8]) -> Result<Finished, Unfinished> {
    let mut decoder = GifDecoder::new(Cursor::new(bytes)).map_err(|_| Unfinished::Unreadable)?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    decoder.set_limits(limits).map_err(|_| Unfinished::Unreadable)?;
    let (width, height) = decoder.dimensions();
    let mut frames = 0usize;
    for frame in decoder.into_frames() {
        frame.map_err(|_| Unfinished::Unreadable)?;
        frames += 1;
    }
    if frames == 0 {
        return Err(Unfinished::Unreadable);
    }
    Ok(Finished::Gif { width, height, frames })
}

/// `bytes`, decoded whole as a PNG, JPEG or WebP image within
/// [`MAX_DECODE_BYTES`], as an image in `format`: encoded again when the
/// vendor sent another format or when local JPEG compression was asked. A JPEG
/// has no alpha channel, so one is written opaque.
fn finish_raster(
    bytes: &[u8],
    format: Format,
    compression: Option<u8>,
    compressed: bool,
) -> Result<Finished, Unfinished> {
    let sent = match image::guess_format(bytes) {
        Ok(sent @ (ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP)) => sent,
        _ => return Err(Unfinished::Unreadable),
    };
    // A picture cut short is refused before it is converted, as the JPEG
    // decoder would fill it in.
    let image = whole_image::decode(bytes, sent, MAX_DECODE_BYTES).map_err(|_| Unfinished::Unreadable)?;
    let target = match format {
        Format::Png => ImageFormat::Png,
        Format::Jpeg => ImageFormat::Jpeg,
        Format::Webp => ImageFormat::WebP,
        Format::Svg | Format::Gif => unreachable!("handled before finish_raster"),
    };
    let name = format_name(format);
    let alpha = image.color().has_alpha() && target != ImageFormat::Jpeg;
    let transparent = alpha && image.pixels().any(|(_, _, pixel)| pixel.0[3] < u8::MAX);
    let (width, height) = image.dimensions();
    // Trust the maker's own report that `--compression` was already applied.
    let vendor_compressed = sent == target && compressed;
    let needs_reencode =
        sent != target || (target == ImageFormat::Jpeg && compression.is_some() && !vendor_compressed);
    let compression_skipped = target == ImageFormat::WebP && compression.is_some() && !vendor_compressed;
    let encoded = if !needs_reencode {
        None
    } else if target == ImageFormat::Jpeg {
        let rgb = image.to_rgb8();
        let mut out = Cursor::new(Vec::new());
        if let Some(quality) = compression {
            let encoder = JpegEncoder::new_with_quality(&mut out, quality.max(1));
            rgb.write_with_encoder(encoder).map_err(Unfinished::Unencoded)?;
        } else {
            DynamicImage::ImageRgb8(rgb)
                .write_to(&mut out, ImageFormat::Jpeg)
                .map_err(Unfinished::Unencoded)?;
        }
        Some(out.into_inner())
    } else {
        // WebP takes 8-bit samples; PNG takes the image as it is.
        let written = match (target, alpha) {
            (ImageFormat::Png, _) => image,
            (_, true) => DynamicImage::ImageRgba8(image.to_rgba8()),
            (_, false) => DynamicImage::ImageRgb8(image.to_rgb8()),
        };
        let mut out = Cursor::new(Vec::new());
        written.write_to(&mut out, target).map_err(Unfinished::Unencoded)?;
        Some(out.into_inner())
    };
    Ok(Finished::Raster {
        encoded,
        name,
        width,
        height,
        transparent,
        compression_skipped,
    })
}

/// Asks for the image, writes it to stdout in `format`, and says what came
/// back.
async fn make(invocation: &RpcInvocation, port: &PluginPort, ask: ImageAsk, format: Format) -> Result<u8, PluginError> {
    let aspect = ask.aspect;
    let size = ask.size;
    let resolution = ask.resolution.clone();
    let transparent = ask.transparent;
    let compression = ask.compression;
    let made = port
        .make_image(ask)
        .await
        .map_err(|failure| refused(MediaKind::Image, failure, aspect, invocation))?;
    let bytes = made.bytes.clone().into_bytes();
    let compressed = made.compressed;
    // Decoding takes the thread for a while; the shard's thread never
    // blocks (`crates/plugin-interface/src/plugin.rs`).
    let finished = tokio::task::spawn_blocking(move || finish(&bytes, format, compression, compressed))
        .await
        .map_err(|error| PluginError::failed(format!("the image's decoding stopped: {error}")))?;
    let finished = match finished {
        Ok(finished) => finished,
        Err(Unfinished::Unreadable) => {
            return Err(PluginError::failed(format!("{} returned an image that could not be read", made.vendor)));
        }
        Err(Unfinished::Unencoded(error)) => {
            return Err(PluginError::failed(format!(
                "the image could not be written as {name}: {error}",
                name = format_name(format)
            )));
        }
    };
    let rpc = port.rpc();
    let (headline, dims, has_transparency, compression_skipped) = match finished {
        Finished::Raster { encoded, name, width, height, transparent: alpha, compression_skipped } => {
            match encoded {
                Some(encoded) => rpc.stdout(encoded).await?,
                None => rpc.stdout(made.bytes.into_bytes()).await?,
            }
            (format!("{width}×{height} {name}"), Some((width, height)), Some(alpha), compression_skipped)
        }
        Finished::Svg { size_bytes } => {
            rpc.stdout(made.bytes.into_bytes()).await?;
            let size_label = if size_bytes >= 1024 {
                format!("{} KiB", size_bytes.div_ceil(1024))
            } else {
                format!("{size_bytes} B")
            };
            (format!("SVG ({size_label})"), None, None, false)
        }
        Finished::Gif { width, height, frames } => {
            rpc.stdout(made.bytes.into_bytes()).await?;
            let unit = if frames == 1 { "frame" } else { "frames" };
            (format!("{width}×{height} GIF ({frames} {unit})"), Some((width, height)), None, false)
        }
    };
    // A model the vendor does not confirm is the one asked of, not the one
    // that answered; the entry is named as Settings names it.
    let mut said = if made.confirmed {
        format!("{headline} from {} ({}", made.model, made.provider)
    } else {
        format!("{headline}, asked of {} ({}", made.model, made.provider)
    };
    if let Some(account) = &made.account {
        said.push_str(&format!(", {account}"));
    }
    said.push_str(")\n");
    let command = format!("jush {}", invocation.path.join(" "));
    if let Some((width, height)) = dims {
        if let Some(asked) = size
            && (width != asked.width || height != asked.height)
        {
            said.push_str(&format!(
                "{command}: warning: asked for {}×{}, got {width}×{height}\n",
                asked.width, asked.height
            ));
        }
        if let Some(asked) = aspect
            && !fits(asked, width, height)
        {
            said.push_str(&format!(
                "{command}: warning: asked for {}:{}, got {width}×{height}\n",
                asked.width, asked.height
            ));
        }
        if let Some(asked) = &resolution
            && !fits_resolution(asked, width, height)
        {
            said.push_str(&format!(
                "{command}: warning: asked for {asked}, got {width}×{height}\n"
            ));
        }
    }
    if let Some(has_transparency) = has_transparency
        && transparent
        && !has_transparency
    {
        said.push_str(&format!(
            "{command}: warning: asked for a transparent background, got an opaque image\n"
        ));
    }
    if compression_skipped {
        said.push_str(&format!(
            "{command}: warning: --compression was not applied (local WebP conversion is lossless)\n"
        ));
    }
    rpc.stderr(said).await?;
    Ok(0)
}

fn format_name(format: Format) -> &'static str {
    match format {
        Format::Png => "PNG",
        Format::Jpeg => "JPEG",
        Format::Webp => "WebP",
        Format::Svg => "SVG",
        Format::Gif => "GIF",
    }
}
