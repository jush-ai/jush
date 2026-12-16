//! Codex's image role: the Codex backend's image endpoints, which the Codex
//! CLI's own image tool calls, with the account's headers as inference sends
//! them.
//!
//! Its wire schema is narrower than OpenAI's Images API: it accepts `size`,
//! `quality` (`low`/`medium`/`high`/`auto`), `background`, `images`, and GIF
//! output (`output_format: "gif"`, `frame_count`, `frame_duration_ms`), and
//! omits `xhigh`/`max` quality, `complexity`, `mask`, `input_fidelity`,
//! `moderation`, and `svg`. [`ImageMaker::entry_untaken`] refuses calls asking
//! for those options unpaid rather than silently dropping them.

use bytes::Bytes;
use jush_shared_types::Metered;
use jush_provider_common::{
    images::{ImageEntryLimits, ImageMaker, ImageRequest, MadeImage, OutputFormat, openai, read_data_answer},
    media::{
        IMAGE_REQUEST_TIMEOUT, MediaAnswer, MediaCall, MediaCredential, MediaFailure, MediaMaker, MediaModelInfo,
        MediaQuota, MediaVendor, subscription_models,
    },
    media_catalog::{Catalog, MediaKind, Subscription},
    json_body,
};
use futures_util::future::BoxFuture;
use serde::Serialize;

use crate::{CodexProvider, LABEL, failure::{read_codex_failure, with_usage_limit}, request::account_headers};

const CODEX_QUALITIES: [&str; 4] = ["low", "medium", "high", "auto"];

#[derive(Serialize)]
struct Body<'a> {
    prompt: &'a str,
    model: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    background: Option<&'static str>,
    quality: &'a str,
    size: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_format: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    frame_count: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    frame_duration_ms: Option<u32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    images: Vec<Image>,
}

#[derive(Serialize)]
struct Image {
    image_url: String,
}

fn encode(catalog: &Catalog, request: &ImageRequest) -> Bytes {
    let size = openai::size(catalog, &request.model, request.size, request.aspect);
    let background = if request.transparent {
        Some("transparent")
    } else if request.format == OutputFormat::Gif {
        None
    } else {
        Some("opaque")
    };
    let is_gif = request.format == OutputFormat::Gif;
    let body = Body {
        prompt: &request.prompt,
        model: &request.model,
        background,
        quality: request.quality.as_deref().unwrap_or("auto"),
        size,
        output_format: is_gif.then_some("gif"),
        frame_count: is_gif.then(|| request.gif.and_then(|gif| gif.frame_count)).flatten(),
        frame_duration_ms: is_gif.then(|| request.gif.and_then(|gif| gif.frame_duration_ms)).flatten(),
        images: request
            .images
            .iter()
            .map(|image| Image { image_url: image.data_url() })
            .collect(),
    };
    Bytes::from(json_body(&body))
}

impl MediaMaker for CodexProvider {
    fn name(&self) -> &str {
        "ChatGPT"
    }

    fn vendor(&self) -> Option<MediaVendor> {
        Some(MediaVendor::OpenAi)
    }

    /// The catalog's models of a ChatGPT subscription: the backend refuses
    /// every listing route.
    fn models<'a>(
        &'a self,
        _: &'a jush_provider_common::ProviderHttp,
        catalog: &'a Catalog,
    ) -> BoxFuture<'a, Result<Vec<MediaModelInfo>, MediaFailure>> {
        Box::pin(std::future::ready(Ok(subscription_models(catalog, Subscription::Chatgpt, MediaKind::Image))))
    }

    /// The backend's answer names no model, and it may answer with another
    /// than the one asked for.
    fn confirms_model(&self) -> bool {
        false
    }
}

impl ImageMaker for CodexProvider {
    fn make<'a>(
        &'a self,
        http: &'a jush_provider_common::ProviderHttp,
        catalog: &'a Catalog,
        request: ImageRequest,
    ) -> BoxFuture<'a, MediaAnswer<MadeImage>> {
        Box::pin(async move {
            let shared = &self.shared;
            let url = if request.images.is_empty() {
                &shared.image_generations_url
            } else {
                &shared.image_edits_url
            };
            let call = MediaCall {
                label: LABEL,
                credential: MediaCredential::Account { family: crate::auth::FAMILY },
                reader: read_codex_failure,
                used_up: with_usage_limit,
                clock: &*shared.clock,
                quota: Some(MediaQuota {
                    quota: &shared.quota,
                    metered: Metered::Images,
                }),
            };
            call.post_json_within(
                http,
                url,
                encode(catalog, &request),
                IMAGE_REQUEST_TIMEOUT,
                |refused| async move {
                    let credentials = shared.auth.credentials(http, refused.as_ref()).await?;
                    let headers = account_headers(&credentials, &shared.user_agent);
                    Ok((headers, Some(credentials.access_token)))
                },
            )
            .await
            .and_then(|body| read_data_answer(&body))
        })
    }

    fn entry_restriction(&self) -> Option<ImageEntryLimits> {
        Some(ImageEntryLimits {
            qualities: Some(CODEX_QUALITIES.iter().map(|q| (*q).to_owned()).collect()),
            no_thinking: true,
            no_mask: true,
            no_input_fidelity: true,
            no_moderation: true,
            no_svg: true,
        })
    }

    fn unsupported(&self, request: &ImageRequest) -> Option<String> {
        if request.resolution.is_some() {
            return Some("takes no --resolution (use --size WxH)".to_owned());
        }
        if request.seed.is_some() {
            return Some("takes no --seed".to_owned());
        }
        if request.search {
            return Some("takes no --search".to_owned());
        }
        None
    }
}
