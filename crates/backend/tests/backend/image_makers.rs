//! Each option an image model's catalog entry does not exclude reaches its
//! vendor. For every image model of the catalog, the maker of its vendor is
//! asked twice for each option, with two values of it, and the two asks must
//! differ: a maker that drops the option sends the same ask for both.
//!
//! Also verifies unpaid pre-call checks (`images::untaken`), case
//! normalization (`images::normalize`), vendor-specific wire invariants, and
//! Codex's per-entry limits (`entry_untaken` and `entry_limits`).

use std::{
    collections::BTreeMap,
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};

use bytes::Bytes;
use futures_util::future::{BoxFuture, LocalBoxFuture};
use jush_command_protocol::{ColorScheme, CommandCaller, CommandContext, CommandLocale};
use jush_device_interface::{DeviceFile, PortError, PortRequest, PortResponse, RpcInvocation};
use jush_plugin_image::Image as ImagePlugin;
use jush_plugin_interface::{
    CustomSizeRule, EntryStatus, ImageAspect, ImageAsk, ImageFacts, MadeImage as PortMadeImage, MediaListing,
    MediaModel, MediaRefusal, ModelEntry, Plugin, PluginFactory as _, PluginPort, PluginTransport, PortAnswer,
    PortMessage, PortRefusal, Reply, Request,
};
use jush_provider_bytedance::{Ark, ArkConfig, ArkProvider};
use jush_provider_codex::{CodexConfig, CodexProvider, CodexReleases};
use jush_provider_common::{
    ModelWires, Provider, ProviderHttp, Secret,
    credentials::{AccountMeta, CredentialPool as _, MemoryCredentialPool},
    images::{Aspect, GifOptions, ImageMaker as _, ImageRequest, InputImage, OutputFormat, normalize, untaken},
    media::{
        IMAGE_REQUEST_TIMEOUT, MediaFailure, MediaMaker as _, REQUEST_TIMEOUT,
        channel::{Call, Channel, Remote, Reply as ChannelReply, Roles, serve},
    },
    media_catalog::{Catalog, CustomSize, ImageCapabilities, ImageSize, MediaKind},
    quota::MemorySnapshots,
};
use jush_provider_google::{GoogleConfig, GoogleProvider};
use jush_provider_grok_build::{GrokConfig, GrokProvider, GrokReleases};
use jush_provider_minimax::{MinimaxConfig, MinimaxProvider, Region};
use jush_provider_openai_api::{OpenAiConfig, OpenAiProvider};
use jush_shared_types::{B64Bytes, Clock, SystemClock, WireApi};
use jush_web_api_protocol::ids::UserId;
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::vendor::{PNG, Vendor};

const CATALOG: &str = include_str!("../../../../catalog/media/v1/models.json");

#[tokio::test]
async fn each_option_an_image_model_takes_reaches_its_vendor() {
    let catalog: Catalog = serde_json::from_str(CATALOG).expect("the media catalog reads");
    let vendor = Vendor::start().await;
    let http = ProviderHttp::new(reqwest::Client::new());
    let mut dropped = Vec::new();
    let mut checked = 0;
    for model in catalog.models.iter().filter(|model| model.kind == MediaKind::Image) {
        let Some(takes) = catalog.image(model) else {
            continue;
        };
        let provider = maker(&model.vendor, &vendor.origin)
            .unwrap_or_else(|| panic!("no maker makes {}'s images, which the catalog lists", model.vendor));
        let images = provider.images().expect("provider makes images");
        let base = ImageRequest {
            model: model.id.clone(),
            prompt: "A red lighthouse on a rocky shore at sunrise.".to_owned(),
            ..ImageRequest::default()
        };
        for (option, mut one, mut other) in pairs(&model.vendor, takes, &base) {
            // Every option the catalog advertises must pass both `untaken` and
            // the maker's `unsupported` guard without being silently skipped.
            assert_eq!(
                untaken(takes, &one),
                None,
                "{} {} {option}: first sample refused by untaken",
                model.vendor,
                model.id
            );
            assert_eq!(
                untaken(takes, &other),
                None,
                "{} {} {option}: second sample refused by untaken",
                model.vendor,
                model.id
            );
            assert_eq!(
                images.unsupported(&one),
                None,
                "{} {} {option}: first sample refused by maker::unsupported",
                model.vendor,
                model.id
            );
            assert_eq!(
                images.unsupported(&other),
                None,
                "{} {} {option}: second sample refused by maker::unsupported",
                model.vendor,
                model.id
            );
            normalize(takes, &mut one);
            normalize(takes, &mut other);
            let one = vendor.asked_image(&*provider, &http, &catalog, one).await;
            let other = vendor.asked_image(&*provider, &http, &catalog, other).await;
            if one.is_empty() || one == other {
                dropped.push(format!("{} {}: {option}", model.vendor, model.id));
            }
            checked += 1;
        }
    }
    assert!(checked > 0, "the catalog lists no image model");
    assert!(dropped.is_empty(), "options the vendor never gets: {dropped:#?}");
}

#[tokio::test]
async fn vendor_wire_invariants_hold() {
    let catalog: Catalog = serde_json::from_str(CATALOG).expect("the media catalog reads");
    let vendor = Vendor::start().await;
    let http = ProviderHttp::new(reqwest::Client::new());

    // 1. MiniMax image-01: explicit size sends width & height and omits aspect_ratio; sends seed.
    let minimax = maker("minimax", &vendor.origin).expect("minimax maker");
    let req = ImageRequest {
        model: "image-01".to_owned(),
        prompt: "A compass on parchment.".to_owned(),
        size: Some(ImageSize { width: 1024, height: 768 }),
        seed: Some(42),
        ..ImageRequest::default()
    };
    let takes = catalog.image(catalog.model("minimax", "image-01").expect("image-01")).expect("takes");
    assert_eq!(untaken(takes, &req), None);
    let body = vendor.last_image_json(&*minimax, &http, &catalog, req).await;
    assert_eq!(body["width"], 1024);
    assert_eq!(body["height"], 768);
    assert_eq!(body["seed"], 42);
    assert!(body.get("aspect_ratio").is_none(), "MiniMax must omit aspect_ratio when width/height are sent");

    // Non-reduced aspect `32:18` canonicalizes to `"16:9"` on MiniMax.
    let mm_ratio = ImageRequest {
        model: "image-01".to_owned(),
        prompt: "A compass on parchment.".to_owned(),
        aspect: Some(Aspect { width: 32, height: 18 }),
        ..ImageRequest::default()
    };
    assert_eq!(untaken(takes, &mm_ratio), None);
    let body = vendor.last_image_json(&*minimax, &http, &catalog, mm_ratio).await;
    assert_eq!(body["aspect_ratio"], "16:9");

    // 2. Google Nano Banana 3: normalized 4K, transparent + png mime_type, thinking_level,
    //    hard mask annotations, search, and svg_layering (including transparent SVG omitting mime_type).
    let google = maker("google", &vendor.origin).expect("google maker");
    let nb3_takes = catalog
        .image(catalog.model("google", "gemini-nano-banana-3").expect("nb3"))
        .expect("takes");
    let mut masked = ImageRequest {
        model: "gemini-nano-banana-3".to_owned(),
        prompt: "Replace the masked area with stained glass.".to_owned(),
        aspect: Some(Aspect { width: 32, height: 18 }),
        resolution: Some("4k".to_owned()),
        thinking: Some("HIGH".to_owned()),
        transparent: true,
        images: vec![png()],
        mask: Some(png()),
        search: true,
        ..ImageRequest::default()
    };
    assert_eq!(untaken(nb3_takes, &masked), None);
    normalize(nb3_takes, &mut masked);
    let body = vendor.last_image_json(&*google, &http, &catalog, masked).await;
    assert_eq!(body["response_format"]["aspect_ratio"], "16:9");
    assert_eq!(body["response_format"]["image_size"], "4K");
    assert_eq!(body["response_format"]["background"], "transparent");
    assert_eq!(body["response_format"]["mime_type"], "image/png");
    assert_eq!(body["generation_config"]["thinking_level"], "high");
    assert_eq!(body["tools"][0]["type"], "google_search");
    let content = body["input"][0]["content"].as_array().expect("content array");
    assert_eq!(content[1]["annotations"][0]["reference_type"], "base_image");
    assert_eq!(content[2]["annotations"][0]["reference_type"], "mask");

    let svg_req = ImageRequest {
        model: "gemini-nano-banana-3".to_owned(),
        prompt: "A minimalist jazz poster.".to_owned(),
        transparent: true,
        format: OutputFormat::Svg,
        ..ImageRequest::default()
    };
    assert_eq!(untaken(nb3_takes, &svg_req), None);
    let body = vendor.last_image_json(&*google, &http, &catalog, svg_req).await;
    assert_eq!(body["generation_config"]["image_config"]["task"], "svg_layering");
    assert_eq!(body["response_format"]["background"], "transparent");
    assert!(
        body["response_format"].get("mime_type").is_none(),
        "Google SVG must omit mime_type: image/png even when --transparent is set"
    );

    // Google `0.5K` tier translates to wire token `"512"`.
    let flash_takes = catalog
        .image(catalog.model("google", "gemini-3.1-flash-image").expect("flash-image"))
        .expect("takes");
    let mut half_k = ImageRequest {
        model: "gemini-3.1-flash-image".to_owned(),
        prompt: "A paper crane.".to_owned(),
        resolution: Some("0.5k".to_owned()),
        ..ImageRequest::default()
    };
    assert_eq!(untaken(flash_takes, &half_k), None);
    normalize(flash_takes, &mut half_k);
    let body = vendor.last_image_json(&*google, &http, &catalog, half_k).await;
    assert_eq!(body["response_format"]["image_size"], "512");

    // 3. Seedream: aspect + resolution computes a valid WxH within custom_size bounds.
    let byteplus = maker("byteplus", &vendor.origin).expect("byteplus maker");
    let sd_takes = catalog
        .image(catalog.model("byteplus", "seedream-5-0-260128").expect("seedream-5-0"))
        .expect("takes");
    let mut sd_req = ImageRequest {
        model: "seedream-5-0-260128".to_owned(),
        prompt: "A skyline at dusk.".to_owned(),
        aspect: Some(Aspect { width: 16, height: 9 }),
        resolution: Some("4k".to_owned()),
        search: true,
        ..ImageRequest::default()
    };
    assert_eq!(untaken(sd_takes, &sd_req), None);
    normalize(sd_takes, &mut sd_req);
    let body = vendor.last_image_json(&*byteplus, &http, &catalog, sd_req).await;
    let sent_size = body["size"].as_str().expect("computed WxH");
    let parsed: ImageSize = sent_size.to_owned().try_into().expect("valid WxH");
    let rule = sd_takes.custom_size.as_ref().expect("custom_size");
    let pixels = u64::from(parsed.width) * u64::from(parsed.height);
    assert!(pixels >= rule.min_pixels.unwrap_or(0) && pixels <= rule.max_pixels.unwrap_or(u64::MAX));
    assert_eq!(parsed.width % 16, 0);
    assert_eq!(parsed.height % 16, 0);
    assert_eq!(body["tools"][0]["type"], "web_search");

    // 4. OpenAI GPT-Image-2.6: GIF with 512x512, frames, frame_ms; complexity & quality.
    let openai = maker("openai", &vendor.origin).expect("openai maker");
    let oai_takes = catalog
        .image(catalog.model("openai", "gpt-image-2.6-sunburst").expect("2.6-sunburst"))
        .expect("takes");
    let gif_req = ImageRequest {
        model: "gpt-image-2.6-sunburst".to_owned(),
        prompt: "A lantern swinging gently.".to_owned(),
        size: Some(ImageSize { width: 512, height: 512 }),
        quality: Some("high".to_owned()),
        thinking: Some("medium".to_owned()),
        format: OutputFormat::Gif,
        gif: Some(GifOptions { frame_count: Some(9), frame_duration_ms: Some(200) }),
        ..ImageRequest::default()
    };
    assert_eq!(untaken(oai_takes, &gif_req), None);
    let body = vendor.last_image_json(&*openai, &http, &catalog, gif_req).await;
    assert_eq!(body["size"], "512x512");
    assert_eq!(body["output_format"], "gif");
    assert_eq!(body["frame_count"], 9);
    assert_eq!(body["frame_duration_ms"], 200);
    assert_eq!(body["complexity"], "medium");
    assert_eq!(body["quality"], "high");

    // 5. xAI Grok 2.0: normalizes uppercase "2K" to "2k", sends quality, and maps
    //    decimal ratio `19.5:9` (`13:6`) back to the catalog's exact `"19.5:9"`.
    let xai = maker("xai", &vendor.origin).expect("xai maker");
    let xai_takes = catalog
        .image(catalog.model("xai", "grok-imagine-image-2.0").expect("grok 2.0"))
        .expect("takes");
    let phone_aspect = Aspect::parse("19.5:9").expect("decimal aspect parses");
    assert_eq!(phone_aspect, Aspect { width: 13, height: 6 });
    let mut xai_req = ImageRequest {
        model: "grok-imagine-image-2.0".to_owned(),
        prompt: "A mountain observatory.".to_owned(),
        aspect: Some(phone_aspect),
        resolution: Some("2K".to_owned()),
        quality: Some("MEDIUM".to_owned()),
        ..ImageRequest::default()
    };
    assert_eq!(untaken(xai_takes, &xai_req), None);
    normalize(xai_takes, &mut xai_req);
    let body = vendor.last_image_json(&*xai, &http, &catalog, xai_req).await;
    assert_eq!(body["aspect_ratio"], "19.5:9");
    assert_eq!(body["resolution"], "2k");
    assert_eq!(body["quality"], "medium");

    // 6. Codex subscription wire encoder (live against Vendor via seeded MemoryCredentialPool).
    let codex = signed_in_codex(&vendor.origin).await;
    let (line, body) = vendor
        .last_image_request(
            &*codex,
            &http,
            &catalog,
            ImageRequest {
                model: "gpt-image-2.6-sunburst".to_owned(),
                prompt: "A copper astrolabe.".to_owned(),
                size: Some(ImageSize { width: 2048, height: 1024 }),
                quality: Some("high".to_owned()),
                transparent: true,
                ..ImageRequest::default()
            },
        )
        .await;
    assert!(line.contains("/images/generations"), "line: {line}");
    assert_eq!(body["size"], "2048x1024");
    assert_eq!(body["quality"], "high");
    assert_eq!(body["background"], "transparent");
    assert!(body.get("output_format").is_none());

    let (line, body) = vendor
        .last_image_request(
            &*codex,
            &http,
            &catalog,
            ImageRequest {
                model: "gpt-image-2.6-sunburst".to_owned(),
                prompt: "Animate gentle snowfall.".to_owned(),
                size: Some(ImageSize { width: 512, height: 512 }),
                format: OutputFormat::Gif,
                gif: Some(GifOptions { frame_count: Some(8), frame_duration_ms: Some(150) }),
                images: vec![png()],
                ..ImageRequest::default()
            },
        )
        .await;
    assert!(line.contains("/images/edits"), "line: {line}");
    assert_eq!(body["output_format"], "gif");
    assert_eq!(body["frame_count"], 8);
    assert_eq!(body["frame_duration_ms"], 150);
    assert!(body.get("background").is_none());
    assert_eq!(body["images"].as_array().map(Vec::len), Some(1));

    // 7. Grok Build subscription wire encoder (live against Vendor via seeded MemoryCredentialPool).
    let grok = signed_in_grok(&vendor.origin).await;
    let (line, body) = vendor
        .last_image_request(
            &*grok,
            &http,
            &catalog,
            ImageRequest {
                model: "grok-imagine-image-2.0".to_owned(),
                prompt: "A twilight canyon.".to_owned(),
                aspect: Some(phone_aspect),
                resolution: Some("2k".to_owned()),
                quality: Some("medium".to_owned()),
                images: vec![png()],
                ..ImageRequest::default()
            },
        )
        .await;
    assert!(line.contains("/images/edits"), "line: {line}");
    assert_eq!(body["aspect_ratio"], "19.5:9");
    assert_eq!(body["resolution"], "2k");
    assert_eq!(body["quality"], "medium");
    assert_eq!(body["images"].as_array().map(Vec::len), Some(1));
}

#[test]
fn unpaid_catalog_and_codex_entry_checks_refuse_unsupported_options() {
    let catalog: Catalog = serde_json::from_str(CATALOG).expect("the media catalog reads");
    let takes_of = |vendor: &str, id: &str| {
        catalog
            .image(catalog.model(vendor, id).unwrap_or_else(|| panic!("missing {vendor}/{id}")))
            .expect("image capabilities")
    };

    // Pixel-only models refuse --resolution and point to --size WxH.
    let oai26 = takes_of("openai", "gpt-image-2.6-sunburst");
    let why = untaken(
        oai26,
        &ImageRequest { resolution: Some("4K".to_owned()), ..ImageRequest::default() },
    )
    .expect("must refuse --resolution on OpenAI");
    assert!(why.contains("--size WxH"), "got: {why}");

    // Still image below min_pixels is refused, while GIF at 512x512 is accepted.
    assert!(untaken(
        oai26,
        &ImageRequest { size: Some(ImageSize { width: 512, height: 512 }), ..ImageRequest::default() }
    )
    .is_some());
    assert_eq!(
        untaken(
            oai26,
            &ImageRequest {
                size: Some(ImageSize { width: 512, height: 512 }),
                format: OutputFormat::Gif,
                ..ImageRequest::default()
            }
        ),
        None
    );

    // Mask cannot combine with GIF.
    assert!(untaken(
        oai26,
        &ImageRequest {
            images: vec![png()],
            mask: Some(png()),
            format: OutputFormat::Gif,
            ..ImageRequest::default()
        }
    )
    .is_some());

    // Tier-only models refuse --size and point to --aspect and --resolution.
    let nb3 = takes_of("google", "gemini-nano-banana-3");
    let why = untaken(
        nb3,
        &ImageRequest { size: Some(ImageSize { width: 1024, height: 1024 }), ..ImageRequest::default() },
    )
    .expect("must refuse --size on Google NB 3");
    assert!(why.contains("--aspect") && why.contains("--resolution"), "got: {why}");

    // Google NB 3 forbids combining --search with --format svg.
    assert!(untaken(
        nb3,
        &ImageRequest { search: true, format: OutputFormat::Svg, ..ImageRequest::default() }
    )
    .is_some());

    // Grok 1 refuses --quality while Grok 2.0 accepts it.
    let grok1 = takes_of("xai", "grok-imagine-image");
    assert!(untaken(grok1, &ImageRequest { quality: Some("low".to_owned()), ..ImageRequest::default() }).is_some());
    let grok2 = takes_of("xai", "grok-imagine-image-2.0");
    assert_eq!(untaken(grok2, &ImageRequest { quality: Some("low".to_owned()), ..ImageRequest::default() }), None);

    // MiniMax image-01 enforces min_edge 512 and multiple_of 8.
    let mm = takes_of("minimax", "image-01");
    assert!(untaken(mm, &ImageRequest { size: Some(ImageSize { width: 256, height: 256 }), ..ImageRequest::default() }).is_some());
    assert!(untaken(mm, &ImageRequest { size: Some(ImageSize { width: 513, height: 512 }), ..ImageRequest::default() }).is_some());
    assert_eq!(untaken(mm, &ImageRequest { size: Some(ImageSize { width: 512, height: 512 }), ..ImageRequest::default() }), None);

    // Codex per-entry limits & refusal.
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let client = reqwest::Client::new();
    let releases = CodexReleases::new(
        Url::parse("http://127.0.0.1:9/latest").expect("url"),
        client.clone(),
        clock.clone(),
    );
    let codex = CodexProvider::new(
        CodexConfig::new(None, releases),
        Arc::new(MemoryCredentialPool::new()),
        Arc::new(MemorySnapshots::default()),
        ProviderHttp::new(client),
        clock,
    );
    let images = codex.images().expect("codex makes images");

    // Accepted on Codex.
    assert_eq!(
        images.entry_untaken(&ImageRequest {
            size: Some(ImageSize { width: 3840, height: 2160 }),
            quality: Some("high".to_owned()),
            transparent: true,
            ..ImageRequest::default()
        }),
        None
    );
    assert_eq!(
        images.entry_untaken(&ImageRequest {
            format: OutputFormat::Gif,
            gif: Some(GifOptions { frame_count: Some(9), frame_duration_ms: Some(200) }),
            ..ImageRequest::default()
        }),
        None
    );

    // Refused unpaid on Codex.
    assert!(images.entry_untaken(&ImageRequest { quality: Some("max".to_owned()), ..ImageRequest::default() }).is_some());
    assert!(images.entry_untaken(&ImageRequest { quality: Some("xhigh".to_owned()), ..ImageRequest::default() }).is_some());
    assert!(images.entry_untaken(&ImageRequest { thinking: Some("high".to_owned()), ..ImageRequest::default() }).is_some());
    assert!(images.entry_untaken(&ImageRequest { images: vec![png()], mask: Some(png()), ..ImageRequest::default() }).is_some());
    assert!(images.entry_untaken(&ImageRequest { images: vec![png()], input_fidelity: Some("high".to_owned()), ..ImageRequest::default() }).is_some());
    assert!(images.entry_untaken(&ImageRequest { moderation: Some("low".to_owned()), ..ImageRequest::default() }).is_some());
    assert!(images.entry_untaken(&ImageRequest { format: OutputFormat::Svg, ..ImageRequest::default() }).is_some());

    // Entry limits summary reflects the model's catalog entry.
    let limits26 = images.entry_limits(oai26).expect("2.6 limits on Codex");
    assert_eq!(limits26, "quality ≤high, no thinking, no mask, no moderation, no svg");
    let oai15 = takes_of("openai", "gpt-image-1.5");
    let limits15 = images.entry_limits(oai15).expect("1.5 limits on Codex");
    assert_eq!(limits15, "no mask, no input-fidelity, no moderation");

    // --transparent cannot combine with --format gif.
    assert!(untaken(
        oai26,
        &ImageRequest { transparent: true, format: OutputFormat::Gif, ..ImageRequest::default() }
    )
    .is_some());

    // WebP 16,384 px edge guard: refuses 8K at 8:1 and 1:8 (and explicit >16384 size),
    // while allowing 8K at 4:1 and 4K at 8:1.
    assert!(untaken(
        nb3,
        &ImageRequest {
            aspect: Some(Aspect { width: 8, height: 1 }),
            resolution: Some("8K".to_owned()),
            format: OutputFormat::Webp,
            ..ImageRequest::default()
        }
    )
    .is_some());
    assert!(untaken(
        nb3,
        &ImageRequest {
            aspect: Some(Aspect { width: 1, height: 8 }),
            resolution: Some("8K".to_owned()),
            format: OutputFormat::Webp,
            ..ImageRequest::default()
        }
    )
    .is_some());
    assert_eq!(
        untaken(
            nb3,
            &ImageRequest {
                aspect: Some(Aspect { width: 4, height: 1 }),
                resolution: Some("8K".to_owned()),
                format: OutputFormat::Webp,
                ..ImageRequest::default()
            }
        ),
        None
    );
    assert!(untaken(
        &ImageCapabilities::default(),
        &ImageRequest {
            size: Some(ImageSize { width: 16_400, height: 1024 }),
            format: OutputFormat::Webp,
            ..ImageRequest::default()
        }
    )
    .is_some());

    // Uncataloged models require affirmative svg/gif support, and each maker's
    // `unsupported` refuses protocol-unsupported options unpaid.
    let unknown = ImageCapabilities::default();
    assert!(untaken(&unknown, &ImageRequest { format: OutputFormat::Svg, ..ImageRequest::default() }).is_some());
    assert!(untaken(&unknown, &ImageRequest { format: OutputFormat::Gif, ..ImageRequest::default() }).is_some());

    let origin = Url::parse("http://127.0.0.1:9/").expect("origin");
    let oai_maker = maker("openai", &origin).expect("openai");
    assert!(oai_maker.images().unwrap().unsupported(&ImageRequest { resolution: Some("4K".to_owned()), ..ImageRequest::default() }).is_some());
    assert!(oai_maker.images().unwrap().unsupported(&ImageRequest { seed: Some(1), ..ImageRequest::default() }).is_some());
    assert!(oai_maker.images().unwrap().unsupported(&ImageRequest { search: true, ..ImageRequest::default() }).is_some());
    assert!(images.unsupported(&ImageRequest { resolution: Some("4K".to_owned()), ..ImageRequest::default() }).is_some());
    let xai_maker = maker("xai", &origin).expect("xai");
    assert!(xai_maker.images().unwrap().unsupported(&ImageRequest { size: Some(ImageSize { width: 1024, height: 1024 }), ..ImageRequest::default() }).is_some());
    assert!(xai_maker.images().unwrap().unsupported(&ImageRequest { transparent: true, ..ImageRequest::default() }).is_some());
    let google_maker = maker("google", &origin).expect("google");
    assert!(google_maker.images().unwrap().unsupported(&ImageRequest { size: Some(ImageSize { width: 1024, height: 1024 }), ..ImageRequest::default() }).is_some());
    assert!(google_maker.images().unwrap().unsupported(&ImageRequest { quality: Some("high".to_owned()), ..ImageRequest::default() }).is_some());
    let sd_maker = maker("byteplus", &origin).expect("byteplus");
    assert!(sd_maker.images().unwrap().unsupported(&ImageRequest { mask: Some(png()), images: vec![png()], ..ImageRequest::default() }).is_some());
    let mm_maker = maker("minimax", &origin).expect("minimax");
    assert!(mm_maker.images().unwrap().unsupported(&ImageRequest { resolution: Some("2K".to_owned()), ..ImageRequest::default() }).is_some());
    assert!(mm_maker.images().unwrap().unsupported(&ImageRequest { search: true, ..ImageRequest::default() }).is_some());

    // Verified catalog regressions: Flash Lite `search: false`, MiniMax `image-01-live`
    // omits `21:9`, and OpenAI enforces `maxInputImages: 16`.
    let flash_lite = takes_of("google", "gemini-3.1-flash-lite-image");
    assert_eq!(flash_lite.search, Some(false));
    assert!(untaken(flash_lite, &ImageRequest { search: true, ..ImageRequest::default() }).is_some());

    for vendor in ["minimax", "minimax-cn"] {
        let live = takes_of(vendor, "image-01-live");
        assert!(untaken(
            live,
            &ImageRequest { aspect: Some(Aspect { width: 21, height: 9 }), ..ImageRequest::default() }
        )
        .is_some());
    }

    assert_eq!(oai26.max_input_images, Some(16));
    assert_eq!(
        untaken(oai26, &ImageRequest { images: vec![png(); 16], ..ImageRequest::default() }),
        None
    );
    assert!(untaken(oai26, &ImageRequest { images: vec![png(); 17], ..ImageRequest::default() }).is_some());

    // Malformed `CustomSize` catalog rules fail deserialization cleanly instead of panicking.
    for bad in [
        r#"{"multipleOf": 0}"#,
        r#"{"minEdge": 2048, "maxEdge": 1024}"#,
        r#"{"minPixels": 1000000, "maxPixels": 500000}"#,
    ] {
        assert!(serde_json::from_str::<CustomSize>(bad).is_err(), "expected error for {bad}");
    }

    // Timeout split: general media stays at 120 s; synchronous image calls get 300 s.
    assert_eq!(REQUEST_TIMEOUT, Duration::from_secs(120));
    assert_eq!(IMAGE_REQUEST_TIMEOUT, Duration::from_secs(300));
}

#[tokio::test]
async fn relayed_codex_preserves_entry_limits_and_refuses_unpaid() {
    let catalog: Catalog = serde_json::from_str(CATALOG).expect("the media catalog reads");
    let vendor = Vendor::start().await;
    let http = ProviderHttp::new(reqwest::Client::new());
    let codex = signed_in_codex(&vendor.origin).await;

    struct Loopback {
        provider: Arc<dyn Provider>,
        catalog: Catalog,
    }
    impl Channel for Loopback {
        fn name(&self, vendor: Option<&str>) -> String {
            match vendor {
                Some(name) => format!("{name} on peer"),
                None => "peer".to_owned(),
            }
        }
        fn call<'a>(
            &'a self,
            http: &'a ProviderHttp,
            _: jush_shared_types::MediaKind,
            call: Call,
        ) -> BoxFuture<'a, Result<ChannelReply, MediaFailure>> {
            Box::pin(async move {
                let images = self.provider.images().expect("codex makes images");
                let roles = Roles { media: images, images: Some(images), videos: None, audio: None };
                Ok(serve(roles, http, &self.catalog, call).await)
            })
        }
        fn worded(&self, _: jush_shared_types::MediaKind, failure: MediaFailure) -> MediaFailure {
            failure
        }
    }

    let channel = Arc::new(Loopback { provider: codex.clone(), catalog: catalog.clone() });
    let remote = Remote::new(channel, jush_shared_types::MediaKind::Image);
    let listed = remote.models(&http, &catalog).await.expect("relayed facts load");
    assert!(!listed.is_empty());

    let oai26 = catalog
        .image(catalog.model("openai", "gpt-image-2.6-sunburst").expect("2.6-sunburst"))
        .expect("takes");
    assert_eq!(remote.entry_restriction(), codex.images().unwrap().entry_restriction());
    assert_eq!(
        remote.entry_limits(oai26).as_deref(),
        Some("quality ≤high, no thinking, no mask, no moderation, no svg")
    );
    assert!(remote.entry_untaken(&ImageRequest { format: OutputFormat::Svg, ..ImageRequest::default() }).is_some());
    assert!(remote.entry_untaken(&ImageRequest { quality: Some("max".to_owned()), ..ImageRequest::default() }).is_some());

    // Even if a request reaches the lender directly, `channel::serve` refuses
    // both `unsupported` and `entry_untaken` unpaid without calling upstream.
    vendor.clear();
    let codex_images = codex.images().expect("codex makes images");
    let roles = Roles { media: codex_images, images: Some(codex_images), videos: None, audio: None };
    let svg_reply = serve(
        roles,
        &http,
        &catalog,
        Call::Image(ImageRequest {
            model: "gpt-image-2.6-sunburst".to_owned(),
            prompt: "logo".to_owned(),
            format: OutputFormat::Svg,
            ..ImageRequest::default()
        }),
    )
    .await;
    assert!(matches!(svg_reply, ChannelReply::Image(Err(MediaFailure::Refused { .. }))));
    let res_reply = serve(
        roles,
        &http,
        &catalog,
        Call::Image(ImageRequest {
            model: "gpt-image-unlisted".to_owned(),
            prompt: "poster".to_owned(),
            resolution: Some("4K".to_owned()),
            ..ImageRequest::default()
        }),
    )
    .await;
    assert!(matches!(res_reply, ChannelReply::Image(Err(MediaFailure::Refused { .. }))));
    assert_eq!(vendor.recorded_count(), 0, "lender must refuse before any upstream HTTP request");
}

#[tokio::test]
async fn plugin_image_formats_warnings_refusals_and_models() {
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let user: UserId = serde_json::from_value(json!("user-1")).expect("user id");
            let plugin = ImagePlugin::new().instance(&user);

            // 1. `jush image models` table includes TAKES column and ChatGPT limits note.
            let listing = sample_listing();
            let transport = Rc::new(FakeTransport::listing(listing.clone()));
            let out = run_plugin(&*plugin, &transport, &["image", "models"], json!({})).await.expect("models list");
            assert!(out.stdout_text().contains("TAKES"), "stdout:\n{}", out.stdout_text());
            assert!(
                out.stdout_text().contains("size (≤3840), quality (low..max), thinking, transparent, mask, moderation, svg, gif"),
                "stdout:\n{}",
                out.stdout_text()
            );
            assert!(
                out.stderr_text().contains("ChatGPT omits some options"),
                "stderr:\n{}",
                out.stderr_text()
            );

            // 2. `jush image models gpt-image-2.6-sunburst` shows all capabilities and LIMITS column.
            let transport = Rc::new(FakeTransport::listing(listing));
            let out = run_plugin(&*plugin, &transport, &["image", "models"], json!({"model": "gpt-image-2.6-sunburst"}))
                .await
                .expect("model detail");
            let text = out.stdout_text();
            for expected in [
                "Qualities",
                "low, medium, high, xhigh, max, auto",
                "Thinking",
                "low, medium, high",
                "Mask",
                "Moderation",
                "Formats",
                "png, jpeg, webp, svg, gif",
                "LIMITS",
                "quality ≤high, no thinking, no mask, no moderation, no svg",
            ] {
                assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
            }

            // 3. Valid SVG passes through verbatim; corrupt SVG is refused.
            let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><circle cx="5" cy="5" r="4"/></svg>"#;
            let transport = Rc::new(FakeTransport::image("OpenAI", "OpenAI", "gpt-image-2.6-sunburst", svg.to_vec()));
            let out = run_plugin(
                &*plugin,
                &transport,
                &["image", "generate"],
                json!({"prompt": "logo", "model": "gpt-image-2.6-sunburst", "format": "svg"}),
            )
            .await
            .expect("valid svg");
            assert_eq!(out.stdout, svg);
            assert!(out.stderr_text().starts_with(&format!("SVG ({} B) from gpt-image-2.6-sunburst (OpenAI)", svg.len())));
            assert!(!out.stderr_text().contains("warning:"));

            let transport = Rc::new(FakeTransport::image("OpenAI", "OpenAI", "gpt-image-2.6-sunburst", b"not an svg".to_vec()));
            let err = run_plugin(
                &*plugin,
                &transport,
                &["image", "generate"],
                json!({"prompt": "logo", "model": "gpt-image-2.6-sunburst", "format": "svg"}),
            )
            .await
            .expect_err("corrupt svg must fail");
            assert!(err.contains("could not be read"), "got: {err}");

            // 4. Valid 2-frame GIF passes through with frame count and --size mismatch warning.
            let transport = Rc::new(FakeTransport::image("OpenAI", "OpenAI", "gpt-image-2.6-sunburst", TWO_FRAME_GIF.to_vec()));
            let out = run_plugin(
                &*plugin,
                &transport,
                &["image", "generate"],
                json!({
                    "prompt": "loop",
                    "model": "gpt-image-2.6-sunburst",
                    "format": "gif",
                    "size": "16x16",
                    "frames": 4,
                    "frame-ms": 100
                }),
            )
            .await
            .expect("valid gif");
            assert_eq!(out.stdout, TWO_FRAME_GIF);
            assert!(out.stderr_text().contains("2×2 GIF (2 frames) from gpt-image-2.6-sunburst (OpenAI)"));
            assert!(out.stderr_text().contains("warning: asked for 16×16, got 2×2"));

            // 5. Local JPEG compression: quality 30 produces smaller output than quality 95.
            let gradient = hex::decode(GRADIENT_PNG_HEX).expect("gradient png");
            let low_transport = Rc::new(FakeTransport::image("Google", "Google", "gemini-nano-banana-3", gradient.clone()));
            let low = run_plugin(
                &*plugin,
                &low_transport,
                &["image", "generate"],
                json!({"prompt": "grad", "model": "gemini-nano-banana-3", "format": "jpeg", "compression": 30}),
            )
            .await
            .expect("jpeg q30");
            let high_transport = Rc::new(FakeTransport::image("Google", "Google", "gemini-nano-banana-3", gradient.clone()));
            let high = run_plugin(
                &*plugin,
                &high_transport,
                &["image", "generate"],
                json!({"prompt": "grad", "model": "gemini-nano-banana-3", "format": "jpeg", "compression": 95}),
            )
            .await
            .expect("jpeg q95");
            assert!(low.stdout.starts_with(&[0xFF, 0xD8]), "JPEG SOI header");
            assert!(high.stdout.starts_with(&[0xFF, 0xD8]), "JPEG SOI header");
            assert!(
                low.stdout.len() < high.stdout.len(),
                "expected q30 ({}) < q95 ({})",
                low.stdout.len(),
                high.stdout.len()
            );

            // 6. Local WebP conversion with --compression emits lossless warning,
            //    while a vendor-compressed WebP (even relayed as "OpenAI on peer")
            //    passes through verbatim with no warning.
            let webp_transport = Rc::new(FakeTransport::image("Google", "Google", "gemini-nano-banana-3", gradient.clone()));
            let webp = run_plugin(
                &*plugin,
                &webp_transport,
                &["image", "generate"],
                json!({"prompt": "grad", "model": "gemini-nano-banana-3", "format": "webp", "compression": 70}),
            )
            .await
            .expect("webp");
            assert!(webp.stdout.starts_with(b"RIFF"), "WebP RIFF header");
            assert!(
                webp.stderr_text().contains("--compression was not applied (local WebP conversion is lossless)"),
                "stderr:\n{}",
                webp.stderr_text()
            );

            let relayed_oai = Rc::new(FakeTransport::compressed_image(
                "OpenAI on peer",
                "OpenAI on peer",
                "gpt-image-2.6-sunburst",
                webp.stdout.clone(),
            ));
            let relayed_out = run_plugin(
                &*plugin,
                &relayed_oai,
                &["image", "generate"],
                json!({"prompt": "grad", "model": "gpt-image-2.6-sunburst", "format": "webp", "compression": 70}),
            )
            .await
            .expect("relayed compressed webp");
            assert_eq!(relayed_out.stdout, webp.stdout);
            assert!(
                !relayed_out.stderr_text().contains("warning:"),
                "relayed vendor-compressed WebP must not warn; stderr:\n{}",
                relayed_out.stderr_text()
            );

            // 7. --resolution mismatch warns when returned image is far from asked tier.
            let res_transport = Rc::new(FakeTransport::image("Google", "Google", "gemini-nano-banana-3", PNG.to_vec()));
            let res = run_plugin(
                &*plugin,
                &res_transport,
                &["image", "generate"],
                json!({"prompt": "hi", "model": "gemini-nano-banana-3", "resolution": "4K"}),
            )
            .await
            .expect("res mismatch warns");
            assert!(res.stderr_text().contains("warning: asked for 4K, got 1×1"), "stderr:\n{}", res.stderr_text());

            // 8. Pre-flight CLI argument conflicts fail before calling the port.
            for (path, args, expected) in [
                (
                    &["image", "generate"][..],
                    json!({"prompt": "a", "model": "m", "size": "1024x1024", "aspect": "16:9"}),
                    "--size and --aspect cannot be used together",
                ),
                (
                    &["image", "generate"][..],
                    json!({"prompt": "a", "model": "m", "size": "1024x1024", "resolution": "4K"}),
                    "--size and --resolution cannot be used together",
                ),
                (
                    &["image", "generate"][..],
                    json!({"prompt": "a", "model": "m", "transparent": true, "format": "jpeg"}),
                    "--transparent cannot be used with --format jpeg",
                ),
                (
                    &["image", "generate"][..],
                    json!({"prompt": "a", "model": "m", "transparent": true, "format": "gif"}),
                    "--transparent cannot be used with --format gif",
                ),
                (
                    &["image", "generate"][..],
                    json!({"prompt": "a", "model": "m", "frames": 4}),
                    "--frames and --frame-ms can only be used with --format gif",
                ),
                (
                    &["image", "generate"][..],
                    json!({"prompt": "a", "model": "m", "search": true, "format": "svg"}),
                    "--search cannot be used with --format svg",
                ),
                (
                    &["image", "edit"][..],
                    json!({"prompt": "a", "image": ["a.png"], "model": "m", "mask": "m.png", "format": "gif"}),
                    "--mask cannot be used with --format gif",
                ),
            ] {
                let transport = Rc::new(FakeTransport::image("OpenAI", "OpenAI", "m", PNG.to_vec()));
                let err = run_plugin(&*plugin, &transport, path, args).await.expect_err("must fail pre-flight");
                assert!(err.contains(expected), "expected {expected:?}, got {err:?}");
                assert!(transport.asked.lock().unwrap().is_none(), "must not call port on pre-flight error");
            }

            // 9. Refusal wording: Untaken uses `jush image models` and EntryUntaken names --provider.
            let untaken_transport = Rc::new(FakeTransport::refusal(MediaRefusal::Untaken {
                model: "gemini-nano-banana-3".to_owned(),
                takes: "takes no --size (use --aspect and --resolution)".to_owned(),
            }));
            let err = run_plugin(
                &*plugin,
                &untaken_transport,
                &["image", "generate"],
                json!({"prompt": "a", "model": "gemini-nano-banana-3", "size": "1024x1024"}),
            )
            .await
            .expect_err("untaken");
            assert!(
                err.contains("jush image models gemini-nano-banana-3 shows what it takes"),
                "got: {err}"
            );

            let entry_transport = Rc::new(FakeTransport::refusal(MediaRefusal::EntryUntaken {
                provider: "ChatGPT".to_owned(),
                model: "gpt-image-2.6-sunburst".to_owned(),
                takes: "takes no --format svg".to_owned(),
                can: vec!["OpenAI".to_owned()],
            }));
            let err = run_plugin(
                &*plugin,
                &entry_transport,
                &["image", "generate"],
                json!({"prompt": "a", "model": "gpt-image-2.6-sunburst", "format": "svg"}),
            )
            .await
            .expect_err("entry untaken");
            assert_eq!(
                err,
                "ChatGPT takes no --format svg for gpt-image-2.6-sunburst; nothing was sent; OpenAI takes it — pass --provider OpenAI"
            );

            // Shell quoting for provider labels containing metacharacters uses POSIX single quotes.
            let quoted_transport = Rc::new(FakeTransport::refusal(MediaRefusal::EntryUntaken {
                provider: "ChatGPT".to_owned(),
                model: "gpt-image-2.6-sunburst".to_owned(),
                takes: "takes no --format svg".to_owned(),
                can: vec!["OpenAI $(id)".to_owned()],
            }));
            let err = run_plugin(
                &*plugin,
                &quoted_transport,
                &["image", "generate"],
                json!({"prompt": "a", "model": "gpt-image-2.6-sunburst", "format": "svg"}),
            )
            .await
            .expect_err("quoted entry untaken");
            assert!(err.ends_with("pass --provider 'OpenAI $(id)'"), "got: {err}");

            // 10. Decimal --aspect (e.g. Grok's 19.5:9) is accepted by CLI parsing.
            let decimal_transport = Rc::new(FakeTransport::image("xAI", "xAI", "grok-imagine-image-2.0", PNG.to_vec()));
            let _ = run_plugin(
                &*plugin,
                &decimal_transport,
                &["image", "generate"],
                json!({"prompt": "phone wallpaper", "model": "grok-imagine-image-2.0", "aspect": "19.5:9"}),
            )
            .await
            .expect("decimal aspect accepted");
            assert_eq!(
                decimal_transport.asked.lock().unwrap().as_ref().and_then(|ask| ask.aspect),
                Some(ImageAspect { width: 13, height: 6 })
            );

            // 11. Mask PNG validation in `jush image edit`: truncated PNG and
            //     dimension-mismatched mask fail pre-flight unpaid; matching mask succeeds.
            let mut truncated = PNG[..24].to_vec();
            truncated.extend_from_slice(b"bad");
            let bad_mask_transport = Rc::new(
                FakeTransport::image("OpenAI", "OpenAI", "gpt-image-2.6-sunburst", PNG.to_vec())
                    .with_file("base.png", PNG.to_vec())
                    .with_file("corrupt.png", truncated)
                    .with_file("mismatch.png", gradient)
                    .with_file("ok.png", PNG.to_vec()),
            );
            let err = run_plugin(
                &*plugin,
                &bad_mask_transport,
                &["image", "edit"],
                json!({"prompt": "fix", "image": ["base.png"], "mask": "corrupt.png", "model": "gpt-image-2.6-sunburst"}),
            )
            .await
            .expect_err("corrupt mask must fail");
            assert!(err.contains("invalid or corrupt PNG mask"), "got: {err}");
            assert!(bad_mask_transport.asked.lock().unwrap().is_none(), "must not bill corrupt mask");

            let err = run_plugin(
                &*plugin,
                &bad_mask_transport,
                &["image", "edit"],
                json!({"prompt": "fix", "image": ["base.png"], "mask": "mismatch.png", "model": "gpt-image-2.6-sunburst"}),
            )
            .await
            .expect_err("mismatched mask dimensions must fail");
            assert!(err.contains("mask dimensions (16×16) must match the base image (1×1)"), "got: {err}");
            assert!(bad_mask_transport.asked.lock().unwrap().is_none(), "must not bill mismatched mask");

            let _ = run_plugin(
                &*plugin,
                &bad_mask_transport,
                &["image", "edit"],
                json!({"prompt": "fix", "image": ["base.png"], "mask": "ok.png", "model": "gpt-image-2.6-sunburst"}),
            )
            .await
            .expect("matching mask succeeds");
            assert!(bad_mask_transport.asked.lock().unwrap().as_ref().and_then(|ask| ask.mask.as_ref()).is_some());
        })
        .await;
}

#[derive(Debug)]
struct PluginOutput {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl PluginOutput {
    fn stdout_text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

async fn run_plugin(
    plugin: &dyn Plugin,
    transport: &Rc<FakeTransport>,
    path: &[&str],
    args: Value,
) -> Result<PluginOutput, String> {
    let args: Map<String, Value> = match args {
        Value::Object(map) => map,
        _ => panic!("args must be a JSON object"),
    };
    let invocation = RpcInvocation {
        job_id: "job-1".to_owned(),
        path: path.iter().map(|s| (*s).to_owned()).collect(),
        argv: path.iter().map(|s| (*s).to_owned()).collect(),
        args,
        json: false,
        device: "dev-1".to_owned(),
        cwd: "/Users/alex".to_owned(),
        env: BTreeMap::new(),
        context: CommandContext {
            conversation: "conv-1".to_owned(),
            caller: CommandCaller::User {},
            locale: CommandLocale { languages: vec!["en".to_owned()], time_zone: "UTC".to_owned(), share_local_time: true },
            color_scheme: ColorScheme::Light,
            browser_profile: None,
            settings: Default::default(),
        },
        caller: None,
        stdin: false,
        call_id: "call-1".to_owned(),
        resumed: false,
        pipes: None,
        woken_by: None,
        call_block: None,
    };
    let port = PluginPort::new(transport.clone(), CancellationToken::new());
    let user: UserId = serde_json::from_value(json!("user-1")).expect("user id");
    let reply = plugin
        .call(Request::Command { user, invocation: Box::new(invocation) }, port)
        .await
        .map_err(|error| error.to_string())?;
    match reply {
        Reply::Exit { code: 0 } => Ok(PluginOutput {
            stdout: transport.stdout.lock().unwrap().clone(),
            stderr: transport.stderr.lock().unwrap().clone(),
        }),
        other => Err(format!("unexpected reply: {other:?}")),
    }
}

enum FakeAnswer {
    Listing(MediaListing),
    Image(PortMadeImage),
    Refusal(MediaRefusal),
}

struct FakeTransport {
    answer: FakeAnswer,
    files: BTreeMap<String, Vec<u8>>,
    stdout: Mutex<Vec<u8>>,
    stderr: Mutex<Vec<u8>>,
    asked: Mutex<Option<ImageAsk>>,
}

impl FakeTransport {
    fn listing(listing: MediaListing) -> Self {
        Self {
            answer: FakeAnswer::Listing(listing),
            files: BTreeMap::new(),
            stdout: Mutex::new(Vec::new()),
            stderr: Mutex::new(Vec::new()),
            asked: Mutex::new(None),
        }
    }

    fn image(vendor: &str, provider: &str, model: &str, bytes: Vec<u8>) -> Self {
        Self::make_image(vendor, provider, model, bytes, false)
    }

    fn compressed_image(vendor: &str, provider: &str, model: &str, bytes: Vec<u8>) -> Self {
        Self::make_image(vendor, provider, model, bytes, true)
    }

    fn make_image(vendor: &str, provider: &str, model: &str, bytes: Vec<u8>, compressed: bool) -> Self {
        Self {
            answer: FakeAnswer::Image(PortMadeImage {
                bytes: B64Bytes::from(bytes),
                model: model.to_owned(),
                provider: provider.to_owned(),
                vendor: vendor.to_owned(),
                account: None,
                confirmed: true,
                compressed,
            }),
            files: BTreeMap::new(),
            stdout: Mutex::new(Vec::new()),
            stderr: Mutex::new(Vec::new()),
            asked: Mutex::new(None),
        }
    }

    fn refusal(refusal: MediaRefusal) -> Self {
        Self {
            answer: FakeAnswer::Refusal(refusal),
            files: BTreeMap::new(),
            stdout: Mutex::new(Vec::new()),
            stderr: Mutex::new(Vec::new()),
            asked: Mutex::new(None),
        }
    }

    fn with_file(mut self, path: &str, bytes: Vec<u8>) -> Self {
        self.files.insert(path.to_owned(), bytes);
        self
    }
}

impl PluginTransport for FakeTransport {
    fn request(&self, message: PortMessage) -> LocalBoxFuture<'_, Result<PortAnswer, PortError>> {
        Box::pin(async move {
            match message {
                PortMessage::Rpc { request: PortRequest::Stdout { bytes } } => {
                    self.stdout.lock().unwrap().extend_from_slice(bytes.as_bytes());
                    Ok(PortAnswer::Rpc { response: PortResponse::Written {} })
                }
                PortMessage::Rpc { request: PortRequest::Stderr { bytes } } => {
                    self.stderr.lock().unwrap().extend_from_slice(bytes.as_bytes());
                    Ok(PortAnswer::Rpc { response: PortResponse::Written {} })
                }
                PortMessage::ReadDeviceFiles { reads, .. } => {
                    let files = reads
                        .into_iter()
                        .map(|read| match self.files.get(&read.path) {
                            Some(bytes) => DeviceFile::File {
                                size: bytes.len() as u64,
                                bytes: B64Bytes::from(bytes.clone()),
                            },
                            None => DeviceFile::Missing,
                        })
                        .collect();
                    Ok(PortAnswer::DeviceFiles { files })
                }
                PortMessage::MediaModels { .. } => match &self.answer {
                    FakeAnswer::Listing(listing) => Ok(PortAnswer::MediaModels { listing: listing.clone() }),
                    _ => Err(PortError::Failed("unexpected MediaModels".to_owned())),
                },
                PortMessage::MakeImage { ask } => {
                    *self.asked.lock().unwrap() = Some(ask);
                    match &self.answer {
                        FakeAnswer::Image(image) => Ok(PortAnswer::Image { image: image.clone() }),
                        FakeAnswer::Refusal(refusal) => Ok(PortAnswer::Refused {
                            refusal: PortRefusal::Media { refusal: refusal.clone() },
                        }),
                        _ => Err(PortError::Failed("unexpected MakeImage".to_owned())),
                    }
                }
                other => Err(PortError::Failed(format!("unexpected port message: {other:?}"))),
            }
        })
    }
}

fn sample_listing() -> MediaListing {
    MediaListing {
        models: vec![MediaModel {
            id: "gpt-image-2.6-sunburst".to_owned(),
            vendor: Some("OpenAI".to_owned()),
            vendor_id: Some("openai".to_owned()),
            name: Some("GPT-Image-2.6 Sunburst".to_owned()),
            description: Some("Image generation and editing for detailed visual work".to_owned()),
            released: Some("2026-11-04".to_owned()),
            alias_of: None,
            aliases: Vec::new(),
            image: Some(ImageFacts {
                sizes: None,
                custom_size: Some(CustomSizeRule {
                    multiple_of: Some(16),
                    min_edge: None,
                    max_edge: Some(3840),
                    max_ratio: Some(3),
                    min_pixels: Some(655_360),
                    max_pixels: Some(8_294_400),
                }),
                aspect_ratios: None,
                resolutions: None,
                qualities: Some(vec![
                    "low".to_owned(),
                    "medium".to_owned(),
                    "high".to_owned(),
                    "xhigh".to_owned(),
                    "max".to_owned(),
                    "auto".to_owned(),
                ]),
                thinking: Some(vec!["low".to_owned(), "medium".to_owned(), "high".to_owned()]),
                edits: Some(true),
                max_input_images: None,
                mask: Some(true),
                input_fidelity: Some(Vec::new()),
                moderation: Some(vec!["auto".to_owned(), "low".to_owned()]),
                transparent: Some(true),
                seed: Some(false),
                search: Some(false),
                svg: Some(true),
                gif: Some(true),
            }),
            video: None,
            audio: None,
            price: None,
            entries: vec![
                ModelEntry {
                    provider: "ChatGPT".to_owned(),
                    provider_id: "codex-1".to_owned(),
                    subscription: true,
                    account: Some("alex@example.com".to_owned()),
                    confirmed: false,
                    limits: Some("quality ≤high, no thinking, no mask, no moderation, no svg".to_owned()),
                    status: EntryStatus::Now,
                },
                ModelEntry {
                    provider: "OpenAI".to_owned(),
                    provider_id: "openai-1".to_owned(),
                    subscription: false,
                    account: None,
                    confirmed: true,
                    limits: None,
                    status: EntryStatus::Next,
                },
            ],
        }],
        unlisted: Vec::new(),
        none: None,
    }
}

/// Valid 2×2 2-frame GIF89a image.
const TWO_FRAME_GIF: &[u8] = &[
    71, 73, 70, 56, 57, 97, 2, 0, 2, 0, 128, 0, 0, 255, 0, 0, 0, 0, 255, 33, 249, 4, 0, 10, 0, 0, 0, 44, 0, 0, 0, 0,
    2, 0, 2, 0, 0, 2, 2, 68, 92, 0, 33, 249, 4, 0, 10, 0, 0, 0, 44, 0, 0, 0, 0, 2, 0, 2, 0, 0, 2, 2, 68, 92, 0, 59,
];

/// Valid 16×16 colorful RGB PNG for JPEG compression and WebP conversion checks.
const GRADIENT_PNG_HEX: &str = "89504e470d0a1a0a0000000d4948445200000010000000100802000000909168360000031b4944415478da011003effc000000ff111df2223ae53357d84474cb5591be66aeb177cba488e89799058aaa227dbb3f70cc5c63dd7956ee9649ffb33c001f1d063000f94157ec523adf6391d27474c585cbb896aeaba7059eb8e891c93f84da2277eb796afc5c5d0db3501e9643003e3a0d4f57006000f3711de682aed993cbcca474bfb591b2c622a5d73f98e8e88bf9057e0a96711bb3642c5c573d794a005d57146e3a077f1dfa9000eda1cbe0b2aed3c391c6d474b9e53facf6229f07059218e88529b3783a966b4b795e5c5c51007c741b8d910e9eae01afcbf4c000e7d11ddae23acdf357c0045cb31579a626969937b38c48e87f5905726a22657b3f58009b9122ac7415bdcb08ceaefbdf1deef000e10157d4123ac72379ba345cad45b3a056969367058678e879893f6c9a225f00baae29cbcb1cdc740fed9102fe3af50f57e82000db311dce4296c153b3b4645ca775799a86228d973f80a8e873b9056600d9cb30eaae23fb91160c74091d57fc2e3aef3f1de25000d561b3c87296bb8379ae945ca1a53f94b62287c7057ad8e86d00f8e83709052a1a221d2b3f103c5c034d79f65e96e96fb3dc8000cf911dc2a23ab5b357a8c4749bd5918ee6ae81f7cb740017053e28e831393f244a22175b790a6c5cfd7db3f08e96e39f1dd6b000c9c157bcd23aafe391a2f4749505cb8816ae7b00362245473f3858e82b69051e7a96118bb3049c5cf7ad79eabe3addcf57d0e000c3f11db602aea913cb9c24748f35918200553f4c66223f77053288e82599b318aa960bbb79fecc5cf1dd57e4ee3ad7ff1dca1000bd21cbb032aea343919654748900745c53857946969639a7b32cb8e81fc90512da2205eb3ff8fc74eb0d91de1eaed12fcbc44000b7511daa623a9d7357900093795aa45c4db5b340c69633d70526e8e819f93f0c0a22ff1b91f22c74e53dcbd84eaecb5f1dbe7000b18157a4923a9700b29661c3b354d45c47e5793af6222d073f2018e8132905063aaef94bcbec5c74df6d91d27e3ac58f57b8a000abb11d9e00d1b368e2965bf3794e045c41153f3426222737051a48e80d59cb006aaef37b91e68c74d99d57ccae3abfbf1db2d000a591237390cb6a83d00000000049454e44ae426082";

/// The provider whose maker makes `vendor`'s images, its endpoint at `origin`.
fn maker(vendor: &str, origin: &Url) -> Option<Arc<dyn Provider>> {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let key = || Some(Secret::try_from("example-key".to_owned()).expect("a key"));
    let at = |path: &str| Some(origin.join(path).expect("an endpoint"));
    let ark = |ark| -> Arc<dyn Provider> {
        Arc::new(ArkProvider::new(
            ArkConfig { ark, api_key: key(), base_url: at("api/v3"), makes_images: true, makes_videos: false, text: None },
            clock.clone(),
        ))
    };
    let openai = |vendor: &str| -> Arc<dyn Provider> {
        Arc::new(OpenAiProvider::new(
            OpenAiConfig {
                api_key: key(),
                base_url: at("v1"),
                wire: WireApi::Responses,
                models: ModelWires::default(),
                vendor_id: Some(vendor.to_owned()),
                entry_id: vendor.to_owned(),
                label: vendor.to_owned(),
                makes_images: true,
                makes_videos: false,
                makes_audio: false,
                cache_ttl: None,
                lists_models: false,
            },
            clock.clone(),
        ))
    };
    Some(match vendor {
        "openai" => openai(vendor),
        "google" => Arc::new(GoogleProvider::new(
            GoogleConfig {
                api_key: key(),
                base_url: at("v1beta"),
                makes_images: true,
                makes_videos: false,
                makes_audio: false,
                models: ModelWires::default(),
            },
            clock,
        )),
        "xai" => openai(vendor),
        "byteplus" => ark(Ark::Byteplus),
        "volcengine" => ark(Ark::Volcengine),
        _ => {
            let region = Region::of(vendor)?;
            Arc::new(MinimaxProvider::new(
                MinimaxConfig { region, api_key: key(), base_url: at("v1"), makes_images: true, makes_videos: false, makes_audio: false },
                openai(vendor),
                clock,
            ))
        }
    })
}

/// Two valid asks for each option `takes` permits.
fn pairs(vendor: &str, takes: &ImageCapabilities, base: &ImageRequest) -> Vec<(&'static str, ImageRequest, ImageRequest)> {
    let with = |set: &dyn Fn(&mut ImageRequest)| {
        let mut request = base.clone();
        set(&mut request);
        request
    };
    let mut pairs = Vec::new();

    // Size (fixed or custom).
    if let Some(sizes) = &takes.sizes
        && sizes.len() >= 2
    {
        pairs.push(("size", with(&|r| r.size = Some(sizes[0])), with(&|r| r.size = Some(sizes[1]))));
    } else if let Some(rule) = &takes.custom_size {
        let (a, b) = sample_custom_sizes(rule);
        pairs.push(("size", with(&|r| r.size = Some(a)), with(&|r| r.size = Some(b))));
    }

    // Aspect ratio.
    let aspects: Vec<Aspect> = takes
        .aspect_ratios
        .as_deref()
        .map(|ratios| ratios.iter().filter_map(|r| Aspect::parse(r)).collect())
        .unwrap_or_else(|| vec![Aspect { width: 1, height: 1 }, Aspect { width: 16, height: 9 }]);
    if aspects.len() >= 2 {
        pairs.push(("aspect", with(&|r| r.aspect = Some(aspects[0])), with(&|r| r.aspect = Some(aspects[1]))));
    }

    // Resolution tier.
    if let Some(resolutions) = &takes.resolutions
        && !resolutions.is_empty()
    {
        let first = resolutions[0].clone();
        if resolutions.len() >= 2 {
            let last = resolutions[resolutions.len() - 1].clone();
            pairs.push((
                "resolution",
                with(&|r| r.resolution = Some(first.clone())),
                with(&|r| r.resolution = Some(last.clone())),
            ));
            // Also aspect + resolution together when supported.
            if aspects.len() >= 2 {
                pairs.push((
                    "aspect + resolution",
                    with(&|r| {
                        r.aspect = Some(aspects[0]);
                        r.resolution = Some(last.clone());
                    }),
                    with(&|r| {
                        r.aspect = Some(aspects[1]);
                        r.resolution = Some(last.clone());
                    }),
                ));
            }
        } else {
            pairs.push(("resolution", base.clone(), with(&|r| r.resolution = Some(first.clone()))));
        }
    }

    // Quality.
    if let Some(qualities) = &takes.qualities
        && qualities.len() >= 2
    {
        let a = qualities[0].clone();
        let b = qualities[1].clone();
        pairs.push(("quality", with(&|r| r.quality = Some(a.clone())), with(&|r| r.quality = Some(b.clone()))));
    }

    // Thinking.
    if let Some(thinking) = &takes.thinking
        && thinking.len() >= 2
    {
        let a = thinking[0].clone();
        let b = thinking[thinking.len() - 1].clone();
        pairs.push(("thinking", with(&|r| r.thinking = Some(a.clone())), with(&|r| r.thinking = Some(b.clone()))));
    }

    // Transparent background.
    if takes.transparent == Some(true) {
        pairs.push(("transparent", base.clone(), with(&|r| r.transparent = true)));
    }

    // Edits.
    if takes.edits == Some(true) {
        pairs.push(("edits", base.clone(), with(&|r| r.images = vec![png()])));
    }

    // Mask.
    if takes.mask == Some(true) {
        pairs.push((
            "mask",
            with(&|r| r.images = vec![png()]),
            with(&|r| {
                r.images = vec![png()];
                r.mask = Some(png());
            }),
        ));
    }

    // Input fidelity.
    if let Some(levels) = &takes.input_fidelity
        && !levels.is_empty()
    {
        let level = levels[0].clone();
        pairs.push((
            "input_fidelity",
            with(&|r| r.images = vec![png()]),
            with(&|r| {
                r.images = vec![png()];
                r.input_fidelity = Some(level.clone());
            }),
        ));
    }

    // Moderation.
    if let Some(levels) = &takes.moderation
        && !levels.is_empty()
    {
        let level = levels.last().expect("non-empty").clone();
        pairs.push(("moderation", base.clone(), with(&|r| r.moderation = Some(level.clone()))));
    }

    // Seed.
    if takes.seed == Some(true) {
        pairs.push(("seed", base.clone(), with(&|r| r.seed = Some(42))));
    }

    // Search.
    if takes.search == Some(true) {
        pairs.push(("search", base.clone(), with(&|r| r.search = true)));
    }

    // SVG & GIF.
    if takes.svg == Some(true) {
        pairs.push(("svg", base.clone(), with(&|r| r.format = OutputFormat::Svg)));
    }
    if takes.gif == Some(true) {
        pairs.push((
            "gif",
            base.clone(),
            with(&|r| {
                r.format = OutputFormat::Gif;
                r.gif = Some(GifOptions { frame_count: Some(6), frame_duration_ms: Some(150) });
            }),
        ));
    }

    // Compression (OpenAI sends output_compression natively; other vendors apply JPEG compression locally).
    if vendor == "openai" {
        pairs.push((
            "compression",
            with(&|r| r.format = OutputFormat::Jpeg),
            with(&|r| {
                r.format = OutputFormat::Jpeg;
                r.compression = Some(75);
            }),
        ));
    }

    pairs
}

fn sample_custom_sizes(rule: &CustomSize) -> (ImageSize, ImageSize) {
    let step = rule.multiple_of.unwrap_or(16).max(1);
    let min_edge = rule.min_edge.unwrap_or(512);
    let min_px = rule.min_pixels.unwrap_or(0);
    let side_a = ((min_px as f64).sqrt().ceil() as u32).max(min_edge).div_ceil(step) * step;
    let a = ImageSize { width: side_a, height: side_a };
    let b_w = ((f64::from(side_a) * 1.25).ceil() as u32).div_ceil(step) * step;
    let b_h = side_a;
    let b = ImageSize { width: b_w, height: b_h };
    (a, b)
}

fn png() -> InputImage {
    InputImage { media_type: "image/png", bytes: Bytes::from_static(PNG) }
}

async fn signed_in_codex(origin: &Url) -> Arc<dyn Provider> {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let pool = Arc::new(MemoryCredentialPool::new());
    let now = clock.now();
    let secret = json!({
        "accessToken": "example-codex-token",
        "idToken": "example-id-token",
        "accountId": "acct-1",
        "lastRefresh": now,
    })
    .to_string();
    pool.write(
        AccountMeta {
            id: "acct-1".to_owned(),
            label: "alex@example.com".to_owned(),
            detail: Some("chatgpt".to_owned()),
            updated_at: now,
            source: "test".to_owned(),
            identity_key: Some("acct-1".to_owned()),
            signed_out: false,
            device: None,
        },
        Some(secret),
    )
    .await
    .expect("seed codex credential");
    let client = reqwest::Client::new();
    let releases = CodexReleases::new(
        Url::parse("http://127.0.0.1:9/latest").expect("url"),
        client.clone(),
        clock.clone(),
    );
    let mut config = CodexConfig::new(Some("acct-1".to_owned()), releases);
    config.backend_url = origin.join("backend-api").expect("backend url");
    config.auth_url = origin.join("auth").expect("auth url");
    Arc::new(CodexProvider::new(
        config,
        pool,
        Arc::new(MemorySnapshots::default()),
        ProviderHttp::new(client),
        clock,
    ))
}

async fn signed_in_grok(origin: &Url) -> Arc<dyn Provider> {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let pool = Arc::new(MemoryCredentialPool::new());
    let now = clock.now();
    let secret = json!({
        "accessToken": "example-grok-token",
        "issuer": origin.as_str(),
        "clientId": "example-client",
    })
    .to_string();
    pool.write(
        AccountMeta {
            id: "acct-1".to_owned(),
            label: "alex@example.com".to_owned(),
            detail: None,
            updated_at: now,
            source: "test".to_owned(),
            identity_key: Some("acct-1".to_owned()),
            signed_out: false,
            device: None,
        },
        Some(secret),
    )
    .await
    .expect("seed grok credential");
    let client = reqwest::Client::new();
    let releases = GrokReleases::new(
        Url::parse("http://127.0.0.1:9/stable").expect("url"),
        client.clone(),
        clock.clone(),
    );
    let mut config = GrokConfig::new(Some("acct-1".to_owned()), releases);
    config.proxy_url = origin.join("v1").expect("proxy url");
    config.issuer_url = origin.clone();
    Arc::new(GrokProvider::new(
        config,
        pool,
        Arc::new(MemorySnapshots::default()),
        ProviderHttp::new(client),
        clock,
    ))
}
