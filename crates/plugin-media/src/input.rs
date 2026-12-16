//! A media call's input: its arguments, its model, its prompt, its images
//! and its shape.

use jush_device_interface::RpcInvocation;
use jush_plugin_interface::{
    ImageAspect, ImageInput, ImageKind, ImageSizeAsk, PluginError, PluginPort, PortFailure, PortRefusal,
};
use jush_device_interface::{DeviceFile, DeviceRead};
use jush_shared_types::{B64Bytes, MediaKind, mp4};
use image::ImageFormat;
use serde::de::DeserializeOwned;
use serde_json::Value;

/// The largest image a call sends: it is held whole in memory and sent to a
/// vendor, whose APIs refuse an image over a few tens of megabytes.
pub const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024;

/// The largest video an edit or an extension sends: the call holds it
/// whole in memory, and a source a vendor takes, of at most 10 seconds as
/// Gemini Omni's, is a few MiB.
pub const MAX_VIDEO_BYTES: u64 = 64 * 1024 * 1024;

/// The largest prompt read from stdin, which is held whole in memory.
const MAX_PROMPT_BYTES: usize = 1024 * 1024;

/// The invocation's arguments, as the leaf declared them.
pub fn decode_args<T: DeserializeOwned>(invocation: &RpcInvocation) -> Result<T, PluginError> {
    serde_json::from_value(Value::Object(invocation.args.clone()))
        .map_err(|error| PluginError::failed(format!("the arguments do not decode as declared: {error}")))
}

/// The model the agent named: it always names one, so no media come from
/// a model nobody chose.
pub fn required_model(model: Option<String>, kind: MediaKind) -> Result<String, PluginError> {
    model
        .filter(|model| !model.trim().is_empty())
        .ok_or_else(|| PluginError::failed(format!("--model is required; jush {kind} models lists them")))
}

/// The call's prompt: the argument, or the whole of stdin for `-`.
pub async fn prompt(port: &PluginPort, prompt: String) -> Result<String, PluginError> {
    let prompt = if prompt == "-" { stdin_text(port).await? } else { prompt };
    if prompt.trim().is_empty() {
        return Err(PluginError::failed("the prompt is empty"));
    }
    Ok(prompt)
}

/// The whole of the call's stdin, as text.
async fn stdin_text(port: &PluginPort) -> Result<String, PluginError> {
    let rpc = port.rpc();
    let mut bytes = Vec::new();
    while let Some(chunk) = rpc.read_stdin().await? {
        bytes.extend_from_slice(&chunk);
        if bytes.len() > MAX_PROMPT_BYTES {
            return Err(PluginError::failed("the prompt on stdin is over 1 MiB"));
        }
    }
    String::from_utf8(bytes).map_err(|_| PluginError::failed("the prompt on stdin is not UTF-8 text"))
}

/// The shape `text` names as `W:H` (integers such as `16:9` or finite
/// decimals such as `19.5:9`); a call that cannot read it fails naming
/// `--aspect`.
pub fn parse_aspect(text: &str) -> Result<ImageAspect, PluginError> {
    jush_shared_types::parse_aspect_ratio(text)
        .map(|(width, height)| ImageAspect { width, height })
        .ok_or_else(|| PluginError::failed(format!("--aspect {text}: a shape is W:H, such as 16:9")))
}

/// The pixel dimensions `text` names as `WxH` (case-insensitive `x` or `×`),
/// each a positive whole number; a call that cannot read it fails naming `--size`.
pub fn parse_size(text: &str) -> Result<ImageSizeAsk, PluginError> {
    let parsed = text.split_once(['x', 'X', '×']).and_then(|(width, height)| {
        let width: u32 = width.trim().parse().ok()?;
        let height: u32 = height.trim().parse().ok()?;
        (width > 0 && height > 0).then_some(ImageSizeAsk { width, height })
    });
    parsed.ok_or_else(|| PluginError::failed(format!("--size {text}: a size is WxH, such as 3840x2160")))
}

/// Reads `paths` from the device the command runs on, enforcing `max_bytes`
/// and mapping device read failures to errors naming each path.
async fn read_device_files(
    port: &PluginPort,
    paths: &[String],
    max_bytes: u64,
    what: &str,
    limit_label: &str,
) -> Result<Vec<B64Bytes>, PluginError> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let reads = paths.iter().map(|path| DeviceRead::content(path.clone(), max_bytes)).collect();
    let files = match port.read_device_files(reads).await {
        Ok(files) => files,
        Err(PortFailure::Refused(PortRefusal::NotRunning)) => {
            return Err(PluginError::failed("the device is not running"));
        }
        Err(failure) => return Err(failure.into()),
    };
    let mut files = files.into_iter();
    paths
        .iter()
        .map(|path| {
            let named = |reason: &str| PluginError::failed(format!("{path}: {reason}"));
            match files.next() {
                Some(DeviceFile::File { size, .. }) if size > max_bytes => {
                    Err(named(&format!("the file is {size} bytes; {what} is at most {limit_label}")))
                }
                Some(DeviceFile::File { bytes, .. }) => Ok(bytes),
                Some(DeviceFile::Missing) | None => Err(named("no such file")),
                Some(DeviceFile::Directory { .. }) => Err(named("is a directory")),
                Some(DeviceFile::Unreadable { message }) => Err(named(&message)),
                Some(DeviceFile::Other) => Err(named("not a file")),
            }
        })
        .collect()
}

/// An inpainting mask PNG at `path`, read from the device the command runs on,
/// of at most 16 MiB.
pub async fn read_mask(port: &PluginPort, path: &str) -> Result<ImageInput, PluginError> {
    let bytes = read_device_files(port, &[path.to_owned()], MAX_IMAGE_BYTES, "a mask", "16 MiB")
        .await?
        .into_iter()
        .next()
        .expect("one path returns one file");
    if !matches!(image::guess_format(&bytes), Ok(ImageFormat::Png)) {
        return Err(PluginError::failed(format!("{path}: not a PNG image (a mask must be a PNG file)")));
    }
    Ok(ImageInput { kind: ImageKind::Png, bytes })
}

/// The images at `paths`, read together from the device the command runs
/// on, each relative to the shell's directory or absolute, as that device
/// resolves it: a PNG, JPEG or WebP file of at most 16 MiB each, else the
/// call fails naming it.
pub async fn read_images(port: &PluginPort, paths: &[String]) -> Result<Vec<ImageInput>, PluginError> {
    let files = read_device_files(port, paths, MAX_IMAGE_BYTES, "an image", "16 MiB").await?;
    paths
        .iter()
        .zip(files)
        .map(|(path, bytes)| {
            let kind = match image::guess_format(&bytes) {
                Ok(ImageFormat::Png) => ImageKind::Png,
                Ok(ImageFormat::Jpeg) => ImageKind::Jpeg,
                Ok(ImageFormat::WebP) => ImageKind::Webp,
                _ => return Err(PluginError::failed(format!("{path}: not a PNG, JPEG or WebP image"))),
            };
            Ok(ImageInput { kind, bytes })
        })
        .collect()
}

/// The video at `path`, read from the device the command runs on as
/// [`read_images`] reads an image: an MP4 file of at most 64 MiB, else the
/// call fails naming it.
pub async fn read_video(port: &PluginPort, path: &str) -> Result<B64Bytes, PluginError> {
    let bytes = read_device_files(port, &[path.to_owned()], MAX_VIDEO_BYTES, "a video", "64 MiB")
        .await?
        .into_iter()
        .next()
        .expect("one path returns one file");
    if mp4::read(bytes.as_bytes()).is_err() {
        return Err(PluginError::failed(format!("{path}: not an MP4 video")));
    }
    Ok(bytes)
}

/// Whether an image of `width`×`height` pixels has the shape `aspect`,
/// within 2%: a vendor rounds its sides to its own grid.
pub fn fits(aspect: ImageAspect, width: u32, height: u32) -> bool {
    if width == 0 || height == 0 {
        return false;
    }
    let asked = f64::from(aspect.width) / f64::from(aspect.height);
    let got = f64::from(width) / f64::from(height);
    (got / asked - 1.0).abs() <= 0.02
}

/// Whether an image of `width`×`height` pixels matches the asked resolution
/// tier (`0.5K`=512, `1K`=1024, `1.5K`=1536, `2K`=2048, `3K`=3072, `4K`=4096,
/// `8K`=8192): its geometric mean `sqrt(width × height)` within 25% of the
/// tier's base side.
pub fn fits_resolution(asked: &str, width: u32, height: u32) -> bool {
    if width == 0 || height == 0 {
        return false;
    }
    let Some(k) = asked
        .trim()
        .strip_suffix(['K', 'k'])
        .and_then(|num| num.parse::<f64>().ok())
        .filter(|&num| num > 0.0)
    else {
        return true;
    };
    let target = k * 1024.0;
    let geom = (f64::from(width) * f64::from(height)).sqrt();
    (geom / target - 1.0).abs() <= 0.25
}
