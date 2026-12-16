//! Seedream through an Ark key: `POST …/images/generations` makes an image from
//! a prompt, and edits one, or combines several, given as data URIs in `image`
//! ([Image generation
//! API](https://docs.byteplus.com/en/docs/modelark/image-generation-api)).
//!
//! - A shape asked is sent as the catalog's size of that shape, and none is
//!   sent without one, so the model's default stands.
//! - The answer is `data[0].b64_json`, or the `error` of an image Ark refused.
//! - Ark lists its models only to a request signed with an access key pair, so
//!   the models are the catalog's.
//! - A key is checked by an image request with no prompt, which Ark refuses for
//!   its body before making anything.

use std::sync::Arc;

use bytes::Bytes;
use jush_provider_common::{
    Secret, endpoint_url, request_id_in,
    images::{Aspect, ImageMaker, ImageRequest, MadeImage, OutputFormat, nearest_size},
    json_body,
    media::{
        Answered, Ask, Holding, IMAGE_REQUEST_TIMEOUT, MediaAnswer, MediaFailure, MediaMaker, MediaModelInfo,
        MediaVendor, REQUEST_TIMEOUT, catalog_models, unreadable,
    },
    media_catalog::{Catalog, CustomSize, ImageSize, MediaKind},
};
use jush_shared_types::{B64Bytes, Clock, VendorTrace};
use futures_util::future::BoxFuture;
use reqwest::Url;
use serde::{Deserialize, Serialize};

use crate::ark;

/// An Ark key's image role.
pub(crate) struct ArkImages {
    vendor: MediaVendor,
    key: Secret,
    generations: Url,
    clock: Arc<dyn Clock>,
}

impl ArkImages {
    pub(crate) fn new(vendor: MediaVendor, key: Secret, base: Url, clock: Arc<dyn Clock>) -> Self {
        Self { vendor, key, generations: endpoint_url(&base, "/images/generations"), clock }
    }

    pub(crate) fn label(&self) -> &'static str {
        self.vendor.name()
    }

    async fn send(
        &self,
        http: &jush_provider_common::ProviderHttp,
        body: Vec<u8>,
        timeout: std::time::Duration,
    ) -> MediaAnswer<Answered> {
        let headers = ark::headers(&self.key);
        ark::call(&*self.clock)
            .send_within(
                http,
                Ask::post_json(&self.generations, Bytes::from(body)),
                Holding::Json,
                timeout,
                |_| std::future::ready(Ok((headers.clone(), None))),
            )
            .await
    }
}

/// The models a key checked by `probe` has: the catalog's, `models`, when
/// the vendor refused the probe for its body, as it does a key it knows;
/// a refused key, a used-up one or no answer is the probe's failure.
pub(crate) fn checked<T>(probe: Result<T, MediaFailure>, models: Vec<MediaModelInfo>) -> Result<Vec<MediaModelInfo>, MediaFailure> {
    match probe {
        Ok(_) | Err(MediaFailure::Refused { .. } | MediaFailure::Shape { .. }) => Ok(models),
        Err(failure) => Err(failure),
    }
}

impl MediaMaker for ArkImages {
    fn name(&self) -> &str {
        self.label()
    }

    fn vendor(&self) -> Option<MediaVendor> {
        Some(self.vendor)
    }

    fn models<'a>(
        &'a self,
        _: &'a jush_provider_common::ProviderHttp,
        catalog: &'a Catalog,
    ) -> BoxFuture<'a, Result<Vec<MediaModelInfo>, MediaFailure>> {
        Box::pin(std::future::ready(Ok(catalog_models(catalog, self.vendor, MediaKind::Image))))
    }

    fn check_key<'a>(
        &'a self,
        http: &'a jush_provider_common::ProviderHttp,
        catalog: &'a Catalog,
    ) -> BoxFuture<'a, Result<Vec<MediaModelInfo>, MediaFailure>> {
        Box::pin(async move {
            let models = catalog_models(catalog, self.vendor, MediaKind::Image);
            let model = models.first().map_or("seedream", |model| model.id.as_str());
            let probe = self
                .send(http, json_body(&Probe { model, prompt: "" }), REQUEST_TIMEOUT)
                .await
                .result
                .map(|answered| answered.body);
            checked(probe, models)
        })
    }
}

impl ImageMaker for ArkImages {
    fn make<'a>(
        &'a self,
        http: &'a jush_provider_common::ProviderHttp,
        catalog: &'a Catalog,
        request: ImageRequest,
    ) -> BoxFuture<'a, MediaAnswer<MadeImage>> {
        Box::pin(async move {
            let size = resolve_size(catalog, self.vendor.id(), &request);
            let mut images: Vec<String> = request.images.iter().map(|image| image.data_url()).collect();
            let image = match images.len() {
                0 => None,
                1 => images.pop().map(Images::One),
                _ => Some(Images::Several(images)),
            };
            let output_format = if request.transparent {
                "png"
            } else if request.format == OutputFormat::Jpeg && request.compression.is_none() {
                "jpeg"
            } else {
                "png"
            };
            let body = json_body(&Body {
                model: &request.model,
                prompt: &request.prompt,
                image,
                size,
                seed: request.seed,
                background: request.transparent.then_some("transparent"),
                optimize_prompt_options: request
                    .thinking
                    .as_deref()
                    .map(|thinking| OptimizePromptOptions { thinking }),
                tools: if request.search { vec![Tool { kind: "web_search" }] } else { Vec::new() },
                response_format: "b64_json",
                watermark: false,
                sequential_image_generation: "disabled",
                output_format,
            });
            self.send(http, body, IMAGE_REQUEST_TIMEOUT)
                .await
                .and_then(|answered| read_answer(&answered.body, answered.trace_id))
        })
    }

    fn unsupported(&self, request: &ImageRequest) -> Option<String> {
        if request.quality.is_some() {
            return Some("takes no --quality".to_owned());
        }
        if request.mask.is_some() {
            return Some("takes no --mask".to_owned());
        }
        if request.input_fidelity.is_some() {
            return Some("takes no --input-fidelity".to_owned());
        }
        if request.moderation.is_some() {
            return Some("takes no --moderation".to_owned());
        }
        if request.format == OutputFormat::Svg {
            return Some("takes no --format svg".to_owned());
        }
        if request.format == OutputFormat::Gif {
            return Some("takes no --format gif".to_owned());
        }
        None
    }
}

/// Computes Seedream's single `size` field: an explicit `WxH`, a resolution
/// tier token when asked alone, a `WxH` at the asked tier's pixel area when
/// both `--aspect` and `--resolution` are given, or the nearest catalog size
/// when only `--aspect` is given.
fn resolve_size(catalog: &Catalog, vendor: &str, request: &ImageRequest) -> Option<String> {
    if let Some(size) = request.size {
        return Some(size.to_string());
    }
    let custom = catalog
        .model(vendor, &request.model)
        .and_then(|model| catalog.image(model))
        .and_then(|takes| takes.custom_size.as_ref());
    match (request.aspect, request.resolution.as_deref()) {
        (None, Some(resolution)) => Some(resolution.to_owned()),
        (Some(aspect), Some(resolution)) => Some(tier_size(aspect, resolution, custom).to_string()),
        (Some(aspect), None) => nearest_size(catalog, vendor, &request.model, aspect)
            .map(|size| size.to_string())
            .or_else(|| Some(tier_size(aspect, "2K", custom).to_string())),
        (None, None) => None,
    }
}

/// Pixel dimensions for `aspect` at `resolution`'s square-equivalent pixel
/// area (`1K` = 1024², `1.5K` = 1536², `2K` = 2048², `3K` = 3072², `4K` =
/// 4096²), snapped to multiples of `multiple_of` (default 16) and clamped to
/// `rule`'s bounds.
fn tier_size(aspect: Aspect, resolution: &str, rule: Option<&CustomSize>) -> ImageSize {
    let k = resolution
        .trim()
        .strip_suffix(['K', 'k'])
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| *value > 0.0)
        .unwrap_or(2.0);
    let side = k * 1024.0;
    let mut area = side * side;
    if let Some(min_px) = rule.and_then(|r| r.min_pixels) {
        area = area.max(min_px as f64);
    }
    if let Some(max_px) = rule.and_then(|r| r.max_pixels) {
        area = area.min(max_px as f64);
    }
    let ratio = f64::from(aspect.width) / f64::from(aspect.height);
    let mut w = (area * ratio).sqrt();
    let mut h = (area / ratio).sqrt();
    if let Some(max_edge) = rule.and_then(|r| r.max_edge) {
        let longest = w.max(h);
        if longest > f64::from(max_edge) {
            let scale = f64::from(max_edge) / longest;
            w *= scale;
            h *= scale;
        }
    }
    if let Some(min_edge) = rule.and_then(|r| r.min_edge) {
        let shortest = w.min(h);
        if shortest < f64::from(min_edge) {
            let scale = f64::from(min_edge) / shortest;
            w *= scale;
            h *= scale;
        }
    }
    let step = rule.and_then(|r| r.multiple_of).unwrap_or(16).max(1);
    let snap = |value: f64| ((value / f64::from(step)).round() as u32).max(1) * step;
    let mut width = snap(w);
    let mut height = snap(h);
    let lo = rule.and_then(|r| r.min_edge).map(|edge| edge.div_ceil(step) * step).unwrap_or(step);
    let hi = rule.and_then(|r| r.max_edge).map(|edge| (edge / step) * step).unwrap_or(u32::MAX);
    if lo <= hi {
        width = width.clamp(lo, hi);
        height = height.clamp(lo, hi);
    }

    let err = |ww: u32, hh: u32| ((f64::from(ww) / f64::from(hh)) / ratio - 1.0).abs();
    if let Some(max_px) = rule.and_then(|r| r.max_pixels) {
        while u64::from(width) * u64::from(height) > max_px {
            let can_w = width >= lo + step;
            let can_h = height >= lo + step;
            match (can_w, can_h) {
                (true, true) => {
                    if err(width - step, height) <= err(width, height - step) {
                        width -= step;
                    } else {
                        height -= step;
                    }
                }
                (true, false) => width -= step,
                (false, true) => height -= step,
                (false, false) => break,
            }
        }
    }
    if let Some(min_px) = rule.and_then(|r| r.min_pixels) {
        while u64::from(width) * u64::from(height) < min_px {
            let can_w = width.saturating_add(step) <= hi;
            let can_h = height.saturating_add(step) <= hi;
            match (can_w, can_h) {
                (true, true) => {
                    if err(width + step, height) <= err(width, height + step) {
                        width += step;
                    } else {
                        height += step;
                    }
                }
                (true, false) => width += step,
                (false, true) => height += step,
                (false, false) => break,
            }
        }
    }
    ImageSize { width, height }
}

#[derive(Serialize)]
struct Probe<'a> {
    model: &'a str,
    prompt: &'a str,
}

#[derive(Serialize)]
struct Body<'a> {
    model: &'a str,
    prompt: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    image: Option<Images>,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    seed: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    background: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    optimize_prompt_options: Option<OptimizePromptOptions<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<Tool>,
    response_format: &'static str,
    watermark: bool,
    sequential_image_generation: &'static str,
    output_format: &'static str,
}

#[derive(Serialize)]
struct OptimizePromptOptions<'a> {
    thinking: &'a str,
}

#[derive(Serialize)]
struct Tool {
    #[serde(rename = "type")]
    kind: &'static str,
}

/// An edit's images: one data URI, or an array of them.
#[derive(Serialize)]
#[serde(untagged)]
enum Images {
    One(String),
    Several(Vec<String>),
}

#[derive(Deserialize)]
struct Answer {
    data: Vec<Datum>,
}

#[derive(Deserialize)]
struct Datum {
    #[serde(default)]
    b64_json: Option<B64Bytes>,
    #[serde(default)]
    error: Option<DatumError>,
}

#[derive(Deserialize)]
struct DatumError {
    #[serde(default)]
    code: Option<String>,
    message: String,
}

/// The image of Seedream's answer: `data[0].b64_json`, or the refusal its
/// `error` says, traced by its code and the request ID its message quotes,
/// or else `trace_id`, the answer's headers'.
fn read_answer(body: &[u8], trace_id: Option<String>) -> Result<MadeImage, MediaFailure> {
    let answer: Answer =
        serde_json::from_slice(body).map_err(|error| unreadable(format!("its answer could not be read: {error}")))?;
    let Some(datum) = answer.data.into_iter().next() else {
        return Err(unreadable("its answer held no image".to_owned()));
    };
    match (datum.b64_json, datum.error) {
        (Some(image), _) => Ok(MadeImage {
            bytes: image.into_bytes(),
            usage: None,
            cost: None,
            vendor_id: None,
            compressed: false,
        }),
        (None, Some(error)) => {
            let id = request_id_in(&error.message).or(trace_id);
            let trace = VendorTrace { words: None, code: error.code, id }.with_words(Some(error.message));
            Err(MediaFailure::Refused { reason: None, code: None, trace })
        }
        (None, None) => Err(unreadable("its answer held no image".to_owned())),
    }
}
