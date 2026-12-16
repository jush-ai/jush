//! The `jush image` group, whose leaves the plugin answers itself with
//! the request's whole port.

use jush_device_interface::{GroupBuilder, LeafBuilder};
use jush_plugin_interface::{CommandPlugin, Placement, PortHandled};
use jush_plugin_media::ModelsOutput;
use schemars::JsonSchema;
use serde::Deserialize;

const SUMMARY: &str = "Make and edit images through the user's provider entries, one image per call, written to stdout, and list the image models they offer.";

/// The group's entry in the model's capability index.
const ENTRY: &str = "Generates and edits images through the user's subscriptions or keys; the bytes go to stdout.";

const GENERATE_SUMMARY: &str = "Make one image from the prompt and write its bytes to stdout; stderr says its size, format, model and entry. An option the model or entry does not take, as `jush image models` shows, fails before anything is sent or paid; one the result does not honor adds a warning and still succeeds.";

const EDIT_SUMMARY: &str = "Make one image from the prompt and the images given, each changed, combined or used as a reference as the prompt says, and write its bytes to stdout. Each image is a PNG, JPEG or WebP file of this device of at most 16 MiB. An option the model or entry does not take fails before anything is sent or paid.";

const MODELS_SUMMARY: &str = "List the image models the user's provider entries offer, newest first, with the entry a call takes now and a TAKES summary of each model's options, or show one model with everything known of it: sizes, custom size bounds, aspect ratios, resolutions, qualities, thinking levels, edits, input images, mask, input fidelity, moderation, transparency, seed, search grounding, formats, prices per unit and currency, aliases, and the entries in the order a call tries them with any per-entry limits and why each would or would not be used now. PRICE is included for a subscription, whose images come with its plan, and listed for an API key, which pays for each as Prices says. A read.";

const PROMPT: &str = "What to make, or how to change the images; - reads it from stdin.";
const IMAGE: &str = "The images to edit, relative to the current directory or absolute.";
const MODEL: &str = "The image model, required: one `jush image models` lists.";
const PROVIDER: &str = "The entry to make it through, by its name in Settings or its id, when the user asked for one; without it, the first that can make the model now, subscriptions before API keys, each in the order of Settings > Providers.";
const ASPECT: &str = "The shape to ask for, as W:H, such as 16:9. Cannot be combined with --size.";
const SIZE: &str = "Exact pixel dimensions to ask for, as WxH, such as 3840x2160. Cannot be combined with --aspect or --resolution; `jush image models <model>` shows each model's sizes or custom-size bounds.";
const RESOLUTION: &str = "Resolution tier to ask for, such as 1K, 2K, 4K or 8K (case-insensitive); `jush image models <model>` shows the tiers each model takes. Cannot be combined with --size.";
const QUALITY: &str = "Rendering quality level, such as low, medium, high, xhigh, max or auto; `jush image models <model>` lists each model's.";
const THINKING: &str = "Pre-render planning or thinking depth (such as minimal, low, medium, high, disabled, auto or enabled); `jush image models <model>` lists each model's.";
const TRANSPARENT: &str = "Ask for a transparent background, which needs PNG, WebP or SVG.";
const MASK: &str = "A PNG mask image for inpainting, relative to the current directory or absolute, of at most 16 MiB. Cannot be combined with --format gif.";
const INPUT_FIDELITY: &str = "How closely the edit keeps to the input images (low or high), for models that take it.";
const MODERATION: &str = "Content moderation level (auto or low), for models that take it.";
const SEED: &str = "A random seed, for models that take one.";
const SEARCH: &str = "Ground image generation with web search, for models that take it. Cannot be combined with --format svg.";
const FORMAT: &str = "The format of the bytes written: png, jpeg, webp, svg or gif; png without it. svg and gif require models that state them.";
const COMPRESSION: &str = "Compression quality 0 to 100 for --format jpeg or webp.";
const FRAMES: &str = "Number of frames (2 to 16) for --format gif.";
const FRAME_MS: &str = "Delay per frame in milliseconds (20 to 2000) for --format gif.";
const SHOWN: &str = "The model to show; without it, every model is listed.";

const SUCCESS: &str = "the image's bytes on stdout; on stderr a line such as `864×1152 PNG from grok-imagine-image (Grok, alex@example.com)`, `SVG (42 KiB) from gpt-image-2.6-sunburst (OpenAI)`, `512×512 GIF (9 frames) from gpt-image-2.6-sunburst (OpenAI)`, or `1254×1254 PNG, asked of gpt-image-2 (ChatGPT, alex@example.com)` from a vendor that does not confirm the model, and a warning for each option the result does not honor";

const FAILURE: &str = "no --model, no provider that makes images, a model none makes, an option the model or entry does not take (before anything is sent), an entry --provider names that cannot make it now (with why and the entries that can), every entry that could used up, a refused API key, a refusal, a shape the vendor does not take (with the shapes it takes), an expired sign-in or a vendor that did not answer in 300 s, each named on stderr with exit status 1";

/// The format of the bytes `generate` and `edit` write.
#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Format {
    #[default]
    Png,
    Jpeg,
    Webp,
    Svg,
    Gif,
}

/// The input of `generate`.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) struct GenerateArgs {
    pub(crate) prompt: String,
    pub(crate) model: Option<String>,
    pub(crate) provider: Option<String>,
    pub(crate) aspect: Option<String>,
    pub(crate) size: Option<String>,
    pub(crate) resolution: Option<String>,
    pub(crate) quality: Option<String>,
    pub(crate) thinking: Option<String>,
    pub(crate) transparent: Option<bool>,
    pub(crate) moderation: Option<String>,
    pub(crate) seed: Option<u64>,
    pub(crate) search: Option<bool>,
    pub(crate) format: Option<Format>,
    #[schemars(range(min = 0, max = 100))]
    pub(crate) compression: Option<u8>,
    #[schemars(range(min = 2, max = 16))]
    pub(crate) frames: Option<u32>,
    #[schemars(range(min = 20, max = 2000))]
    pub(crate) frame_ms: Option<u32>,
}

/// The input of `edit`.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) struct EditArgs {
    pub(crate) prompt: String,
    #[schemars(length(min = 1))]
    pub(crate) image: Vec<String>,
    pub(crate) model: Option<String>,
    pub(crate) provider: Option<String>,
    pub(crate) aspect: Option<String>,
    pub(crate) size: Option<String>,
    pub(crate) resolution: Option<String>,
    pub(crate) quality: Option<String>,
    pub(crate) thinking: Option<String>,
    pub(crate) transparent: Option<bool>,
    pub(crate) mask: Option<String>,
    pub(crate) input_fidelity: Option<String>,
    pub(crate) moderation: Option<String>,
    pub(crate) seed: Option<u64>,
    pub(crate) search: Option<bool>,
    pub(crate) format: Option<Format>,
    #[schemars(range(min = 0, max = 100))]
    pub(crate) compression: Option<u8>,
    #[schemars(range(min = 2, max = 16))]
    pub(crate) frames: Option<u32>,
    #[schemars(range(min = 20, max = 2000))]
    pub(crate) frame_ms: Option<u32>,
}

/// The input of `models`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModelsArgs {
    pub(crate) model: Option<String>,
}

/// The plugin's commands: the `jush image` group.
pub(crate) fn commands() -> CommandPlugin {
    CommandPlugin::new(Placement::Jush, vec![image_group()])
        .expect("the image group is a valid declaration")
}

fn image_group() -> GroupBuilder {
    GroupBuilder::new("image", SUMMARY)
        .index_entry(ENTRY)
        .leaf(
            LeafBuilder::rpc("generate", GENERATE_SUMMARY)
                .input::<GenerateArgs>()
                .describe("prompt", PROMPT)
                .describe("model", MODEL)
                .describe("provider", PROVIDER)
                .describe("aspect", ASPECT)
                .describe("size", SIZE)
                .describe("resolution", RESOLUTION)
                .describe("quality", QUALITY)
                .describe("thinking", THINKING)
                .describe("transparent", TRANSPARENT)
                .describe("moderation", MODERATION)
                .describe("seed", SEED)
                .describe("search", SEARCH)
                .describe("format", FORMAT)
                .describe("compression", COMPRESSION)
                .describe("frames", FRAMES)
                .describe("frame-ms", FRAME_MS)
                .positionals(["prompt"])
                .success_output(SUCCESS)
                .failure_output(FAILURE)
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("edit", EDIT_SUMMARY)
                .input::<EditArgs>()
                .describe("prompt", PROMPT)
                .describe("image", IMAGE)
                .describe("model", MODEL)
                .describe("provider", PROVIDER)
                .describe("aspect", ASPECT)
                .describe("size", SIZE)
                .describe("resolution", RESOLUTION)
                .describe("quality", QUALITY)
                .describe("thinking", THINKING)
                .describe("transparent", TRANSPARENT)
                .describe("mask", MASK)
                .describe("input-fidelity", INPUT_FIDELITY)
                .describe("moderation", MODERATION)
                .describe("seed", SEED)
                .describe("search", SEARCH)
                .describe("format", FORMAT)
                .describe("compression", COMPRESSION)
                .describe("frames", FRAMES)
                .describe("frame-ms", FRAME_MS)
                .positionals(["prompt", "image"])
                .success_output(SUCCESS)
                .failure_output(format!("{FAILURE}; an image that is not a PNG, JPEG or WebP file, a mask that is not a PNG file, or any file over 16 MiB, named the same way"))
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("models", MODELS_SUMMARY)
                .input::<ModelsArgs>()
                .describe("model", SHOWN)
                .positionals(["model"])
                .json_output::<ModelsOutput>()
                .bind(PortHandled),
        )
}
