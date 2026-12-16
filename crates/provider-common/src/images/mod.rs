//! The image role of a provider.
//!
//! A provider that makes images lists its image models and makes one image for
//! its account or key; the backend chooses the entry and the account. The
//! request a vendor takes is the provider's own. What every vendor's call has
//! in common is in [`crate::media`], and the answer of the OpenAI-shaped image
//! APIs is here.

pub mod openai;
pub mod xai;

use std::fmt;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use bytes::Bytes;
use jush_shared_types::{B64Bytes, Cost, TokenUsage};
use futures_util::future::BoxFuture;
use serde::Deserialize;

use crate::media::jobs::Jobs;
use crate::media::{MediaAnswer, MediaFailure, MediaMaker, unreadable};
use crate::media_catalog::{Catalog, CustomSize, ImageCapabilities, ImageSize};

/// A provider's image role.
pub trait ImageMaker: MediaMaker {
    /// Makes one image for the provider's account or key, sending with
    /// `http`, the client of the shard that asks; `catalog` says what the
    /// model takes. A maker of [`ImageMaker::jobs`] waits for the job.
    fn make<'a>(
        &'a self,
        http: &'a crate::ProviderHttp,
        catalog: &'a Catalog,
        request: ImageRequest,
    ) -> BoxFuture<'a, MediaAnswer<MadeImage>>;

    /// Its images as jobs the vendor keeps by their ids, which outlive a
    /// restart of the server; none for a vendor that answers in one
    /// request only.
    fn jobs(&self) -> Option<&dyn Jobs<ImageRequest, MadeImage>> {
        None
    }

    /// Structured restrictions of an entry whose endpoint is narrower than
    /// its vendor's full API (such as a subscription backend). Carried across
    /// relays in [`crate::media::channel::Facts`] so local and borrowed
    /// entries share one source of truth.
    fn entry_restriction(&self) -> Option<ImageEntryLimits> {
        None
    }

    /// What `request` asks that this entry's endpoint cannot send, even when
    /// the model's full API takes it. Derived from [`Self::entry_restriction`].
    fn entry_untaken(&self, request: &ImageRequest) -> Option<String> {
        self.entry_restriction().and_then(|limits| limits.untaken(request))
    }

    /// Concise summary of options this entry omits relative to `takes`, shown
    /// in `jush image models <model>`'s Entries table. Derived from
    /// [`Self::entry_restriction`].
    fn entry_limits(&self, takes: &ImageCapabilities) -> Option<String> {
        self.entry_restriction().and_then(|limits| limits.describe(takes))
    }

    /// What `request` asks that this vendor's image API protocol literally
    /// cannot serialize at all (guarding uncataloged models from paying for
    /// dropped options).
    fn unsupported(&self, _request: &ImageRequest) -> Option<String> {
        None
    }
}

/// Structured restrictions of an entry narrower than the vendor's full image
/// API (for example, ChatGPT/Codex omitting `xhigh`/`max` quality,
/// `complexity`, `mask`, `input_fidelity`, `moderation`, and `svg`).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImageEntryLimits {
    /// Quality levels the entry accepts, when narrower than the full API.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qualities: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_thinking: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_mask: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_input_fidelity: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_moderation: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_svg: bool,
}

impl ImageEntryLimits {
    /// Why `request` cannot be sent through an entry with these restrictions.
    pub fn untaken(&self, request: &ImageRequest) -> Option<String> {
        if let (Some(asked), Some(allowed)) = (&request.quality, &self.qualities)
            && !allowed.iter().any(|q| q.eq_ignore_ascii_case(asked))
        {
            return Some(format!("takes --quality {}", either(allowed)));
        }
        if self.no_thinking && request.thinking.is_some() {
            return Some("takes no --thinking".to_owned());
        }
        if self.no_mask && request.mask.is_some() {
            return Some("takes no --mask".to_owned());
        }
        if self.no_input_fidelity && request.input_fidelity.is_some() {
            return Some("takes no --input-fidelity".to_owned());
        }
        if self.no_moderation && request.moderation.is_some() {
            return Some("takes no --moderation".to_owned());
        }
        if self.no_svg && request.format == OutputFormat::Svg {
            return Some("takes no --format svg".to_owned());
        }
        None
    }

    /// Concise summary of restrictions relevant to a model whose full API
    /// supports `takes`, shown in `jush image models <model>`'s LIMITS column.
    pub fn describe(&self, takes: &ImageCapabilities) -> Option<String> {
        let mut limits = Vec::new();
        if let (Some(model_qualities), Some(entry_qualities)) = (&takes.qualities, &self.qualities)
            && model_qualities
                .iter()
                .any(|quality| !entry_qualities.iter().any(|allowed| allowed.eq_ignore_ascii_case(quality)))
        {
            let highest = entry_qualities
                .iter()
                .rev()
                .find(|q| !q.eq_ignore_ascii_case("auto"))
                .map(String::as_str);
            match highest {
                Some(cap) => limits.push(format!("quality ≤{cap}")),
                None => limits.push("limited quality".to_owned()),
            }
        }
        if self.no_thinking && takes.thinking.as_deref().is_some_and(|levels| !levels.is_empty()) {
            limits.push("no thinking".to_owned());
        }
        if self.no_mask && takes.mask == Some(true) {
            limits.push("no mask".to_owned());
        }
        if self.no_input_fidelity && takes.input_fidelity.as_deref().is_some_and(|levels| !levels.is_empty()) {
            limits.push("no input-fidelity".to_owned());
        }
        if self.no_moderation && takes.moderation.as_deref().is_some_and(|levels| !levels.is_empty()) {
            limits.push("no moderation".to_owned());
        }
        if self.no_svg && takes.svg == Some(true) {
            limits.push("no svg".to_owned());
        }
        (!limits.is_empty()).then(|| limits.join(", "))
    }
}

/// The shape asked for, such as 16:9, which the plugin read and checks
/// the result against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, Deserialize, schemars::JsonSchema)]
pub struct Aspect {
    pub width: u32,
    pub height: u32,
}

impl Aspect {
    /// The shape `text` writes as `W:H`, supporting integers (`16:9`) and
    /// finite decimals (`19.5:9`, reduced to exact integers `13:6`); none for
    /// any other text, such as `adaptive`.
    pub fn parse(text: &str) -> Option<Self> {
        let (width, height) = jush_shared_types::parse_aspect_ratio(text)?;
        Some(Self { width, height })
    }

    /// Lowest terms of this shape, such as `32:18` reduced to `16:9`.
    pub fn reduced(self) -> Self {
        let mut a = u64::from(self.width);
        let mut b = u64::from(self.height);
        while b != 0 {
            let r = a % b;
            a = b;
            b = r;
        }
        let divisor = a.max(1) as u32;
        Self { width: self.width / divisor, height: self.height / divisor }
    }

    /// Whether `other` is the same shape, as `32:18` is `16:9`.
    pub fn same_shape(self, other: Self) -> bool {
        u64::from(self.width) * u64::from(other.height) == u64::from(other.width) * u64::from(self.height)
    }

    /// A size of this shape whose longer side is `long` pixels, each side a
    /// multiple of 16.
    pub fn size(&self, long: u32) -> (u32, u32) {
        let side = |part: u32, whole: u32| {
            let exact = f64::from(long) * f64::from(part) / f64::from(whole);
            ((exact / 16.0).round() as u32).max(1) * 16
        };
        if self.width >= self.height {
            (long, side(self.height, self.width))
        } else {
            (side(self.width, self.height), long)
        }
    }
}

/// The vendor's canonical aspect-ratio token for `aspect` (matching the
/// catalog's exact spelling such as `"16:9"` for `32:18`, or `"19.5:9"` for
/// `13:6`), falling back to `aspect.reduced().to_string()`.
pub fn aspect_token(catalog: &Catalog, vendor: &str, model: &str, aspect: Aspect) -> String {
    if let Some(ratios) = catalog
        .model(vendor, model)
        .and_then(|known| catalog.image(known))
        .and_then(|takes| takes.aspect_ratios.as_deref())
        && let Some(matched) = ratios.iter().find(|ratio| ratio_matches(ratio, aspect))
    {
        return matched.clone();
    }
    aspect.reduced().to_string()
}

/// The size of `vendor`'s `model` nearest the shape `aspect`, among the
/// only sizes the catalog says it takes, or the sizes it lists for each
/// shape; none when the catalog lists none.
pub fn nearest_size(catalog: &Catalog, vendor: &str, model: &str, aspect: Aspect) -> Option<ImageSize> {
    let sizes = catalog.model(vendor, model).and_then(|model| catalog.image(model)).and_then(|image| image.sizes.as_deref())?;
    let asked = f64::from(aspect.width) / f64::from(aspect.height);
    let off = |size: &ImageSize| (f64::from(size.width) / f64::from(size.height) / asked).ln().abs();
    sizes.iter().min_by(|a, b| off(a).total_cmp(&off(b))).copied()
}

impl fmt::Display for Aspect {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}:{}", self.width, self.height)
    }
}

/// The file format asked for of an image.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum OutputFormat {
    #[default]
    Png,
    Jpeg,
    Webp,
    Svg,
    Gif,
}

impl OutputFormat {
    /// The lowercase format token as vendors and `--format` name it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpeg",
            Self::Webp => "webp",
            Self::Svg => "svg",
            Self::Gif => "gif",
        }
    }

    /// Whether this format is a raster image decoded as a single pixel grid.
    pub fn is_raster(self) -> bool {
        matches!(self, Self::Png | Self::Jpeg | Self::Webp)
    }

    /// Whether `self` is the default PNG format (for serde skip).
    fn is_default(&self) -> bool {
        *self == Self::Png
    }
}

/// Animated GIF options, valid only with [`OutputFormat::Gif`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, Deserialize, schemars::JsonSchema)]
pub struct GifOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_duration_ms: Option<u32>,
}

/// One image to make.
#[derive(Debug, Clone, Default, serde::Serialize, Deserialize, schemars::JsonSchema)]
pub struct ImageRequest {
    pub model: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aspect: Option<Aspect>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<ImageSize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    #[serde(default)]
    pub transparent: bool,
    /// The images an edit changes, combines or follows; none for a
    /// generation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<InputImage>,
    /// An inpainting mask PNG for an edit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask: Option<InputImage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_fidelity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moderation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub search: bool,
    #[serde(default, skip_serializing_if = "OutputFormat::is_default")]
    pub format: OutputFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compression: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gif: Option<GifOptions>,
}

/// Normalizes case-insensitive option tokens on `request` to the exact
/// spellings stated by `takes`, so vendors with case-sensitive APIs (such as
/// Google's `"4K"` or xAI's `"2k"`) receive the spelling they require.
pub fn normalize(takes: &ImageCapabilities, request: &mut ImageRequest) {
    let canonical = |asked: &mut Option<String>, allowed: Option<&Vec<String>>| {
        if let (Some(value), Some(list)) = (asked.as_mut(), allowed)
            && let Some(matched) = list.iter().find(|entry| entry.eq_ignore_ascii_case(value))
        {
            *value = matched.clone();
        }
    };
    canonical(&mut request.resolution, takes.resolutions.as_ref());
    canonical(&mut request.quality, takes.qualities.as_ref());
    canonical(&mut request.thinking, takes.thinking.as_ref());
    canonical(&mut request.input_fidelity, takes.input_fidelity.as_ref());
    canonical(&mut request.moderation, takes.moderation.as_ref());
}

/// What `request` asks that the model's catalog entry `takes` says it does
/// not take, in a call's words, such as `takes --resolution 1K, 2K or 4K`,
/// the first in the order of the options; none when the entry excludes
/// nothing it asks. A fact the entry does not state excludes nothing.
pub fn untaken(takes: &ImageCapabilities, request: &ImageRequest) -> Option<String> {
    if !request.images.is_empty() {
        if takes.edits == Some(false) {
            return Some("edits no images".to_owned());
        }
        if let Some(most) = takes.max_input_images
            && request.images.len() > most as usize
        {
            return Some(format!("takes at most {most} input images"));
        }
    }
    if let Some(size) = request.size {
        if request.aspect.is_some() {
            return Some("takes --size or --aspect, not both".to_owned());
        }
        if request.resolution.is_some() {
            return Some("takes --size or --resolution, not both".to_owned());
        }
        if let Some(why) = untaken_size(takes, size, request.format == OutputFormat::Gif) {
            return Some(why);
        }
    }
    if let Some(aspect) = request.aspect {
        if let Some(ratios) = &takes.aspect_ratios {
            if !ratios.iter().any(|ratio| ratio_matches(ratio, aspect)) {
                return Some(match ratios.is_empty() {
                    true => "takes no --aspect".to_owned(),
                    false => format!("takes --aspect {}", either(ratios)),
                });
            }
        } else if let Some(rule) = &takes.custom_size
            && let Some(max_ratio) = rule.max_ratio
        {
            let (short, long) = (u64::from(aspect.width.min(aspect.height)), u64::from(aspect.width.max(aspect.height)));
            if long > short.saturating_mul(u64::from(max_ratio)) {
                return Some(format!("takes --aspect at most {max_ratio}:1"));
            }
        }
    }
    if let Some(asked) = &request.resolution {
        match &takes.resolutions {
            Some(resolutions) if resolutions.is_empty() => {
                return Some(no_resolution_hint(takes));
            }
            Some(resolutions) if !resolutions.iter().any(|named| named.eq_ignore_ascii_case(asked)) => {
                return Some(format!("takes --resolution {}", either(resolutions)));
            }
            None if takes.sizes.is_some() || takes.custom_size.is_some() => {
                return Some(no_resolution_hint(takes));
            }
            _ => {}
        }
    }
    if let Some(asked) = &request.quality
        && let Some(qualities) = &takes.qualities
        && !qualities.iter().any(|named| named.eq_ignore_ascii_case(asked))
    {
        return Some(match qualities.is_empty() {
            true => "takes no --quality".to_owned(),
            false => format!("takes --quality {}", either(qualities)),
        });
    }
    if let Some(asked) = &request.thinking
        && let Some(levels) = &takes.thinking
        && !levels.iter().any(|named| named.eq_ignore_ascii_case(asked))
    {
        return Some(match levels.is_empty() {
            true => "takes no --thinking".to_owned(),
            false => format!("takes --thinking {}", either(levels)),
        });
    }
    if request.transparent {
        if request.format == OutputFormat::Jpeg {
            return Some("takes no --transparent with --format jpeg".to_owned());
        }
        if request.format == OutputFormat::Gif {
            return Some("takes no --transparent with --format gif".to_owned());
        }
        if takes.transparent == Some(false) {
            return Some("takes no --transparent".to_owned());
        }
    }
    if request.mask.is_some() {
        if request.images.is_empty() {
            return Some("takes --mask only with jush image edit".to_owned());
        }
        if request.format == OutputFormat::Gif {
            return Some("takes no --mask with --format gif".to_owned());
        }
        if takes.mask == Some(false) {
            return Some("takes no --mask".to_owned());
        }
    }
    if let Some(asked) = &request.input_fidelity {
        if request.images.is_empty() {
            return Some("takes --input-fidelity only with jush image edit".to_owned());
        }
        if let Some(levels) = &takes.input_fidelity
            && !levels.iter().any(|named| named.eq_ignore_ascii_case(asked))
        {
            return Some(match levels.is_empty() {
                true => "takes no --input-fidelity".to_owned(),
                false => format!("takes --input-fidelity {}", either(levels)),
            });
        }
    }
    if let Some(asked) = &request.moderation
        && let Some(levels) = &takes.moderation
        && !levels.iter().any(|named| named.eq_ignore_ascii_case(asked))
    {
        return Some(match levels.is_empty() {
            true => "takes no --moderation".to_owned(),
            false => format!("takes --moderation {}", either(levels)),
        });
    }
    if request.seed.is_some() && takes.seed == Some(false) {
        return Some("takes no --seed".to_owned());
    }
    if request.search {
        if takes.search == Some(false) {
            return Some("takes no --search".to_owned());
        }
        if request.format == OutputFormat::Svg {
            return Some("takes no --search with --format svg".to_owned());
        }
    }
    if request.format == OutputFormat::Svg && takes.svg != Some(true) {
        return Some("takes no --format svg".to_owned());
    }
    if request.format == OutputFormat::Gif && takes.gif != Some(true) {
        return Some("takes no --format gif".to_owned());
    }
    if request.format == OutputFormat::Webp {
        if let Some(size) = request.size
            && (size.width > WEBP_MAX_EDGE || size.height > WEBP_MAX_EDGE)
        {
            return Some(format!(
                "takes no --format webp above {WEBP_MAX_EDGE} px per side (use --format png or jpeg)"
            ));
        }
        if let (Some(resolution), Some(aspect)) = (request.resolution.as_deref(), request.aspect)
            && webp_exceeds_edge(resolution, aspect)
        {
            return Some(format!(
                "takes no --format webp at {resolution} with {aspect} (WebP is capped at {WEBP_MAX_EDGE} px per side; use --format png or jpeg)"
            ));
        }
    }
    if let Some(gif) = request.gif {
        if request.format != OutputFormat::Gif {
            return Some("takes --frames and --frame-ms only with --format gif".to_owned());
        }
        if gif.frame_count.is_some_and(|count| !(2..=16).contains(&count)) {
            return Some("takes --frames 2 to 16".to_owned());
        }
        if gif.frame_duration_ms.is_some_and(|ms| !(20..=2000).contains(&ms)) {
            return Some("takes --frame-ms 20 to 2000".to_owned());
        }
    }
    if let Some(compression) = request.compression {
        if compression > 100 {
            return Some("takes --compression 0 to 100".to_owned());
        }
        if !matches!(request.format, OutputFormat::Jpeg | OutputFormat::Webp) {
            return Some("takes --compression only with --format jpeg or webp".to_owned());
        }
    }
    None
}

fn no_resolution_hint(takes: &ImageCapabilities) -> String {
    if takes.sizes.is_some() || takes.custom_size.is_some() {
        "takes no --resolution (use --size WxH)".to_owned()
    } else {
        "takes no --resolution".to_owned()
    }
}

fn untaken_size(takes: &ImageCapabilities, size: ImageSize, is_gif: bool) -> Option<String> {
    let fixed = takes.sizes.as_deref().unwrap_or(&[]);
    if fixed.contains(&size) {
        return None;
    }
    if let Some(rule) = &takes.custom_size {
        return check_custom_size(rule, size, is_gif);
    }
    if !fixed.is_empty() {
        let named: Vec<String> = fixed.iter().map(ToString::to_string).collect();
        return Some(format!("takes --size {}", either(&named)));
    }
    if takes.sizes.is_some() || takes.aspect_ratios.is_some() || takes.resolutions.is_some() {
        let has_res = takes.resolutions.as_deref().is_some_and(|r| !r.is_empty());
        let has_aspect = takes.aspect_ratios.as_deref().is_some_and(|r| !r.is_empty());
        return Some(match (has_aspect, has_res) {
            (true, true) => "takes no --size (use --aspect and --resolution)".to_owned(),
            (true, false) => "takes no --size (use --aspect)".to_owned(),
            (false, true) => "takes no --size (use --resolution)".to_owned(),
            (false, false) => "takes no --size".to_owned(),
        });
    }
    None
}

/// Maximum width or height supported by the WebP bitstream and encoder.
pub const WEBP_MAX_EDGE: u32 = 16_384;

/// Whether a resolution tier + aspect ratio produces a side longer than
/// [`WEBP_MAX_EDGE`] (for example, `8K` at `8:1` is 22528×2816).
pub fn webp_exceeds_edge(resolution: &str, aspect: Aspect) -> bool {
    let Some(k) = resolution
        .trim()
        .strip_suffix(['K', 'k'])
        .and_then(|num| num.parse::<f64>().ok())
        .filter(|&n| n > 0.0)
    else {
        return false;
    };
    let long = f64::from(aspect.width.max(aspect.height));
    let short = f64::from(aspect.width.min(aspect.height)).max(1.0);
    let expected_long = (k * 1024.0) * (long / short).sqrt();
    expected_long > f64::from(WEBP_MAX_EDGE) + 0.5
}

fn check_custom_size(rule: &CustomSize, size: ImageSize, is_gif: bool) -> Option<String> {
    if let Some(multiple) = rule.multiple_of.filter(|&m| m > 0)
        && (size.width % multiple != 0 || size.height % multiple != 0)
    {
        return Some(format!("takes --size with edges divisible by {multiple}"));
    }
    let short = size.width.min(size.height);
    let long = size.width.max(size.height);
    if let Some(min) = rule.min_edge
        && short < min
    {
        return Some(format!("takes --size with edges of at least {min}"));
    }
    if let Some(max) = rule.max_edge
        && long > max
    {
        return Some(format!("takes --size with edges of at most {max}"));
    }
    if let Some(ratio) = rule.max_ratio
        && u64::from(long) > u64::from(short).saturating_mul(u64::from(ratio))
    {
        return Some(format!("takes --size with aspect ratio at most {ratio}:1"));
    }
    let pixels = u64::from(size.width) * u64::from(size.height);
    // Animated GIF frames may be smaller than the still-image minimum pixel
    // floor (for example, 512x512 on GPT Image 2.6).
    let min_pixels = if is_gif { None } else { rule.min_pixels };
    match (min_pixels, rule.max_pixels) {
        (Some(min), Some(max)) if pixels < min || pixels > max => {
            return Some(format!("takes --size with {min} to {max} pixels (got {pixels})"));
        }
        (Some(min), None) if pixels < min => {
            return Some(format!("takes --size with at least {min} pixels (got {pixels})"));
        }
        (None, Some(max)) if pixels > max => {
            return Some(format!("takes --size with at most {max} pixels (got {pixels})"));
        }
        _ => {}
    }
    None
}

/// Whether `aspect` matches a catalog ratio string such as `"16:9"` or `"19.5:9"`.
fn ratio_matches(catalog_ratio: &str, aspect: Aspect) -> bool {
    if let Some(parsed) = Aspect::parse(catalog_ratio) {
        return parsed.same_shape(aspect);
    }
    let Some((w, h)) = catalog_ratio.split_once(':') else {
        return false;
    };
    let (Ok(w), Ok(h)) = (w.trim().parse::<f64>(), h.trim().parse::<f64>()) else {
        return false;
    };
    if w <= 0.0 || h <= 0.0 {
        return false;
    }
    let asked = f64::from(aspect.width) / f64::from(aspect.height);
    ((w / h) / asked - 1.0).abs() < 1e-3
}

/// `a`, `a or b`, `a, b or c`.
fn either(values: &[String]) -> String {
    match values {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
    }
}

/// An image an edit sends.
#[derive(Debug, Clone, serde::Serialize, schemars::JsonSchema)]
pub struct InputImage {
    /// One of [`INPUT_TYPES`].
    pub media_type: &'static str,
    pub bytes: Bytes,
}

/// The types of the images a request sends.
pub const INPUT_TYPES: [&str; 3] = ["image/png", "image/jpeg", "image/webp"];

/// An [`InputImage`] as it is read, whose type is checked.
#[derive(Deserialize)]
struct ReadImage {
    media_type: String,
    bytes: Bytes,
}

impl<'de> Deserialize<'de> for InputImage {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let image = ReadImage::deserialize(deserializer)?;
        let Some(media_type) = INPUT_TYPES.into_iter().find(|known| *known == image.media_type) else {
            let message = format!("{} is no type of an image a request sends", image.media_type);
            return Err(serde::de::Error::custom(message));
        };
        Ok(Self { media_type, bytes: image.bytes })
    }
}

impl InputImage {
    /// The image as a `data:` URL, as the OpenAI-shaped APIs take an
    /// edit's images.
    pub fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.media_type, self.base64())
    }

    /// The image's bytes in base64, as Gemini's inline data takes them.
    pub fn base64(&self) -> String {
        STANDARD.encode(&self.bytes)
    }
}

/// The image a vendor made, with what the usage ledger keeps of the call.
#[derive(Debug, Clone, serde::Serialize, Deserialize, schemars::JsonSchema)]
pub struct MadeImage {
    pub bytes: Bytes,
    /// The counts the vendor reported; none when it reported none.
    pub usage: Option<TokenUsage>,
    /// The vendor's id of the image, when it gives one; it never crosses a
    /// relay.
    #[serde(skip)]
    pub vendor_id: Option<String>,
    /// The cost the vendor reported, in its documented unit; none
    /// otherwise.
    pub cost: Option<Cost>,
    /// Whether the vendor already applied the requested `--compression`
    /// server-side (true for OpenAI API JPEG/WebP calls with compression).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compressed: bool,
}

/// The answer of the OpenAI-shaped image APIs, OpenAI's, xAI's and the
/// subscriptions': the image as base64, and the counts the vendor reports.
#[derive(Deserialize)]
struct Answer {
    data: Vec<Datum>,
    #[serde(default)]
    usage: Option<AnswerUsage>,
}

#[derive(Deserialize)]
struct Datum {
    b64_json: B64Bytes,
    #[serde(default)]
    generation_id: Option<String>,
}

#[derive(Deserialize)]
struct AnswerUsage {
    #[serde(default)]
    input_tokens: Option<u64>,
    #[serde(default)]
    output_tokens: Option<u64>,
}

/// Reads the answer of an OpenAI-shaped image API: `data[0].b64_json`, and
/// `usage`'s counts when it gives both.
pub fn read_data_answer(text: &[u8]) -> Result<MadeImage, MediaFailure> {
    let answer: Answer = serde_json::from_slice(text)
        .map_err(|error| unreadable(format!("its answer could not be read: {error}")))?;
    let Some(datum) = answer.data.into_iter().next() else {
        return Err(unreadable("its answer held no image".to_owned()));
    };
    let usage = answer.usage.and_then(|usage| {
        Some(TokenUsage {
            input_tokens: usage.input_tokens?,
            output_tokens: usage.output_tokens?,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        })
    });
    Ok(MadeImage {
        bytes: datum.b64_json.into_bytes(),
        usage,
        vendor_id: datum.generation_id,
        cost: None,
        compressed: false,
    })
}
