---
status: accepted
---

# An image takes what its catalog entry states, and a call outside it fails unpaid

## Problem

Alex asks an agent for a 4K widescreen city map poster using OpenAI's
`gpt-image-2.5-sunburst-2026-09-08`. The model's catalog entry states that it
takes any `WxH` multiple of 16 up to `3840×2160`, and OpenAI's API takes
`quality` up to `max`, `complexity`, `moderation`, `mask`, `input_fidelity`,
`output_compression`, `svg`, and `gif`. Yet `jush image generate` accepts only
`--aspect`, `--transparent`, and `--format png|jpeg|webp`:

- `provider-common/src/images/openai.rs` hardcodes `LONG_SIDE = 1536`, so
  `--aspect 16:9` always sends `size: "1536x864"` and `quality: "auto"`. Alex
  cannot ask for `3840x2160` or `high`/`max` quality at all.
- Google's Nano Banana models (`gemini-nano-banana-3`, `gemini-nano-banana-2.1`,
  `gemini-3-pro-image`, `gemini-3.1-flash-image`) take `image_size` (`0.5K` to
  `8K`), `thinking_level`, `google_search`, and on Nano Banana 3 native RGBA
  `background: "transparent"`, pixel-locked hard masks, and editable layered
  SVG. `provider-google/src/images.rs` sends only `aspect_ratio`, so every call
  gets the 1K default and ignores even `--transparent`.
- xAI's `grok-imagine-image-2.0` (through an xAI key or a Grok Build
  subscription) takes `resolution` (`1k`, `1.5k`, `2k`) and `quality` (`low`,
  `medium`, `auto`, where `auto` defaults to `low` for generation). Jush sends
  neither, so generations always run at 1K low quality.
- Volcengine Ark / BytePlus Seedream takes explicit `WxH` sizes, resolution
  tiers (`1K`–`4K`), `background: "transparent"` (5.0-flash / 5.0-pro), and
  `web_search` (5.0-lite). Jush picks only from the 2K fixed size list by
  `--aspect`.
- MiniMax `image-01` takes custom `width` and `height` (`512`–`2048`, multiple
  of 8) and `seed`. Jush sends only `aspect_ratio`.
- Unlike `jush video` (0259), `jush image` does not check options against the
  model's catalog entry before calling the vendor, so unsupported options are
  silently dropped and paid for, and `catalog/media/v1/models.json` lacks
  entries for newer models such as `gpt-image-2.6-sunburst`,
  `gpt-image-2.6-flare`, and `gemini-nano-banana-3`.

## Decision

**`jush image generate` and `jush image edit` expose the size, resolution,
quality, planning/thinking, transparency, mask, seed, search, fidelity,
moderation, compression, SVG, and animated GIF controls their vendors support.
The catalog entry is the single authority on what each image model takes, and a
call outside it fails before anything is sent, unpaid:**

```text
jush image generate: gemini-nano-banana-3 takes no --size (use --aspect and --resolution); nothing was sent, and jush image models gemini-nano-banana-3 shows what it takes
```

### What the model reads

`jush image generate` gains:

```text
jush image generate <prompt>
  --model <model>
  [--provider <provider>]
  [--aspect <W:H>]
  [--size <WxH>]
  [--resolution <tier>]
  [--quality <level>]
  [--thinking <level>]
  [--transparent]
  [--seed <n>]
  [--search]
  [--moderation <auto|low>]
  [--format <png|jpeg|webp|svg|gif>]
  [--compression <0..100>]
  [--frames <2..16>]
  [--frame-ms <ms>]
```

`jush image edit` gains the same options plus two edit-only options:

```text
jush image edit <prompt> <image>...
  ...
  [--mask <image>]
  [--input-fidelity <low|high>]
```

Option rules checked before any vendor call:

- **Dimensions (`--size`, `--resolution`, `--aspect`)**:
  - `--size <WxH>` (case-insensitive `x` or `×`, positive integers) sets exact
    pixel dimensions. It cannot be combined with `--aspect` or `--resolution`
    (the dimensions already determine both). It is accepted only when the
    catalog lists `sizes` or `custom_size`, and must either appear in `sizes`
    or satisfy every stated `custom_size` bound (`multiple_of`, `min_edge`,
    `max_edge`, `max_ratio`, `min_pixels`, `max_pixels`).
  - `--resolution <tier>` (case-insensitive, matched to the catalog's canonical
    spelling such as `2K`, `4K`, `8K`, `1k`, `2k`) is accepted only when the
    catalog lists `resolutions` and includes that tier.
  - `--aspect <W:H>` is checked against `aspect_ratios` when listed, or against
    `custom_size.max_ratio` when only custom sizes are supported.
  - When a Seedream model receives both `--aspect` and `--resolution` (its API
    accepts only one `size` field, never a separate `aspect_ratio`), the maker
    computes the matching `WxH` at that tier's pixel area (`1K` = 1024²,
    `1.5K` = 1536², `2K` = 2048², `3K` = 3072², `4K` = 4096², edges rounded to
    multiples of 16 and clamped within `custom_size` bounds) so neither option
    is lost. When `--resolution` is passed alone to Seedream, the tier token
    (`"2K"`, `"4K"`, etc.) is sent directly.
  - Without `--size`, an OpenAI model with `--aspect` keeps today's `1536`
    long-side fallback (or nearest fixed size for fixed-size models) so
    existing `--aspect`-only callers keep working; without `--aspect` or
    `--size`, `"auto"` is sent.
- **Quality (`--quality`)**: checked against the model's catalog `qualities`
  (e.g., `low`, `medium`, `high`, `xhigh`, `max`, `auto` for OpenAI 2.5/2.6;
  `low`, `medium`, `high`, `auto` for OpenAI 1.5/2; `low`, `medium`, `auto` for
  Grok 2.0).
- **Thinking / planning depth (`--thinking`)**: one CLI option for pre-render
  planning depth, validated against each model's catalog `thinking` values:
  - OpenAI 2.6: `low`, `medium`, `high` → sent as `complexity`.
  - Google Gemini: `minimal`, `medium`, `high` on Nano Banana 3 and 2.1;
    `minimal`, `high` on Gemini 3.1 Flash Image and 3.1 Flash Lite Image →
    sent as `generation_config.thinking_level`.
  - Seedream (when a catalog entry enables it): `disabled`, `auto`, `enabled`
    → sent as `optimize_prompt_options.thinking`.
- **Transparency (`--transparent`)**: refused when `--format jpeg` is asked or
  when the catalog states `transparent: false`. Sent as:
  - OpenAI / Codex: `background: "transparent"`.
  - Google Nano Banana 3: `response_format.background: "transparent"` and
    `response_format.mime_type: "image/png"`.
  - Seedream (5.0-flash / 5.0-pro / 5.5): `background: "transparent"` and
    `output_format: "png"`.
- **Mask (`--mask <image>`, `edit` only)**: reads a PNG file up to 16 MiB from
  the device. Refused when the catalog states `mask: false` or when combined
  with `--format gif`. Sent as:
  - OpenAI `/images/edits`: `mask: { image_url: "data:image/png;base64,..." }`.
  - Google Nano Banana 3: tags the first input image with
    `annotations: [{ type: "image_metadata", reference_type: "base_image" }]`
    and appends the mask image with `reference_type: "mask"`.
- **Input fidelity (`--input-fidelity <low|high>`, `edit` only)**: checked
  against the catalog's `input_fidelity` list (OpenAI `gpt-image-1.5` and
  `gpt-image-1-mini`) and sent as `input_fidelity`.
- **Moderation (`--moderation <auto|low>`)**: checked against the catalog's
  `moderation` list (OpenAI GPT Image models) and sent as `moderation`.
- **Seed (`--seed <n>`)**: checked against catalog `seed` (MiniMax `image-01`
  and `image-01-live`) and sent as `seed`.
- **Web search grounding (`--search`)**: checked against catalog `search`
  (Google Gemini 3/3.1/NB 2.1/NB 3, Seedream 5.0 lite). Refused if combined with
  `--format svg` on Google (whose `svg_layering` task forbids search tools).
  Sent as `tools: [{ type: "google_search" }]` on Google and
  `tools: [{ type: "web_search" }]` on Seedream.
- **Output formats (`--format`, `--compression`, `--frames`, `--frame-ms`)**:
  - `png`, `jpeg`, `webp`: supported by every model (converted locally if the
    vendor returns another raster format, and requested natively via
    `output_format` / `mime_type` where the vendor supports it to avoid extra
    re-encoding). `--format webp` fails unpaid when the requested `--size` or
    `--resolution` + `--aspect` exceeds WebP's 16,384 px per-side limit (for
    example, `8K` with `8:1` or `1:8`).
  - `--compression <0..100>`: valid only with `--format jpeg` or `--format
    webp`. Sent as `output_compression` to OpenAI API, and used by the plugin's
    local JPEG encoder when converting another vendor's raster output to JPEG.
    If local conversion produces lossless WebP (because the `image` crate's
    built-in WebP encoder is lossless), a warning notes that `--compression`
    was not applied.
  - `--format svg`: accepted only when the catalog states `svg: true`
    (OpenAI `gpt-image-2.6-*` via `output_format: "svg"`, Google Nano Banana 3
    via `generation_config.image_config.task: "svg_layering"`). The plugin
    validates UTF-8 SVG markup (containing `<svg`), writes the raw XML bytes
    to stdout without raster decoding, and reports e.g.
    `SVG (42 KiB) from gpt-image-2.6-sunburst (OpenAI)`.
  - `--format gif`: accepted only when the catalog states `gif: true`
    (OpenAI `gpt-image-2.6-*` and Codex via `output_format: "gif"`).
    `--frames <2..16>` maps to `frame_count` and `--frame-ms <20..2000>` maps
    to `frame_duration_ms`; both require `--format gif`. `--transparent` and
    `--mask` are refused with `--format gif`. Smaller frame sizes (such as
    `512x512`) bypass the still-image `min_pixels` floor while still checking
    `multiple_of`, `max_edge`, `max_ratio`, and `max_pixels`. The plugin
    validates
    the GIF stream with `image`'s GIF decoder, writes the raw GIF bytes to
    stdout, and reports e.g.
    `1024×1024 GIF (9 frames) from gpt-image-2.6-sunburst (OpenAI)`.
- **Result warnings on stderr**:
  - When `--size` was asked and the returned raster/GIF dimensions differ, warn
    `asked for W×H, got W2×H2`.
  - When `--resolution` was asked and the geometric mean `sqrt(W×H)` is more
    than 25% away from the asked tier (`0.5K`=512, `1K`=1024, `1.5K`=1536,
    `2K`=2048, `3K`=3072, `4K`=4096, `8K`=8192), warn
    `asked for 4K, got 1344×756`.
  - Existing `--aspect` and `--transparent` warnings remain (skipped for SVG,
    which has no raster pixel grid).
- **`jush image models`** (the list table) adds a compact **`TAKES`** column
  summarizing what each model supports right in the listing—such as
  `size (≤3840), quality (low..max), thinking, transparent, mask, moderation,
  svg, gif` or `aspect, resolution (1K–8K), thinking, transparent, mask,
  search, svg`—so an agent perceives each model's parameters on its first
  listing call instead of guessing.
- **`jush image models <model>`** displays the new capability fields
  (`Qualities`, `Thinking`, `Mask`, `Input fidelity`, `Moderation`, `Seed`,
  `Search`, `Formats` for `svg`/`gif`) alongside `Sizes`, `Custom size`,
  `Aspect ratios`, `Resolutions`, `Edits`, `Max input images`, and
  `Transparent background`, and shows a `LIMITS` column on the `Entries:` table
  whenever an entry (such as a subscription backend) omits options the model's
  full API supports.
- **Strict catalog check (no implicit `--resolution` → `--size` conversion)**:
  asking `--resolution` on a model whose catalog entry states only `sizes` or
  `custom_size` (OpenAI, MiniMax) fails unpaid before sending, pointing to
  `--size WxH` and `jush image models <model>`.
- **No silent switch from subscription to paid API key**: when the chosen entry
  (e.g., an included Codex subscription) cannot send an asked option (such as
  `--mask`, `--format svg`, `--thinking`, `--moderation`, `--input-fidelity`,
  or `--quality xhigh`/`max`), the call fails unpaid rather than silently
  routing to a paid API key. The error names the entry's limit and any ready
  entry that supports the option with `--provider <entry>`.
- **`MediaRefusal::Untaken`** generalizes its message from `jush video models`
  to `jush {kind} models` so image and video pre-call refusals share one
  format.
- **Request timeout**: synchronous image generation and edit requests use a
  dedicated `provider_common::media::IMAGE_REQUEST_TIMEOUT` (`300 s`) via
  `MediaCall::post_json_within`/`send_within` so high-resolution (`3840×2160`,
  `quality: max`), 16-frame GIF, and SVG calls do not time out after being
  billed, while `REQUEST_TIMEOUT` remains `120 s` for model listings, audio,
  and video calls.

### The design to build from

#### 1. Catalog (`crates/provider-common/src/media_catalog.rs` and `catalog/media/v1/models.json`)

`CustomSize` and `ImageCapabilities` gain optional fields (keeping the catalog
v1 schema backward-compatible):

```rust
pub struct CustomSize {
    pub multiple_of: Option<u32>,
    pub min_edge: Option<u32>,
    pub max_edge: Option<u32>,
    pub max_ratio: Option<u32>,
    pub min_pixels: Option<u64>,
    pub max_pixels: Option<u64>,
}

pub struct ImageCapabilities {
    pub sizes: Option<Vec<ImageSize>>,
    pub custom_size: Option<CustomSize>,
    pub aspect_ratios: Option<Vec<String>>,
    pub resolutions: Option<Vec<String>>,
    pub qualities: Option<Vec<String>>,
    pub thinking: Option<Vec<String>>,
    pub edits: Option<bool>,
    pub max_input_images: Option<u32>,
    pub mask: Option<bool>,
    pub input_fidelity: Option<Vec<String>>,
    pub moderation: Option<Vec<String>>,
    pub transparent: Option<bool>,
    pub seed: Option<bool>,
    pub search: Option<bool>,
    pub svg: Option<bool>,
    pub gif: Option<bool>,
}
```

`catalog/media/v1/models.json` is updated with:
- New entries for `gpt-image-2.6-sunburst`, `gpt-image-2.6-flare`, and
  `gemini-nano-banana-3` (with their documented capabilities and prices).
- Complete capability fields for all OpenAI, Google, xAI, BytePlus, Volcengine,
  and MiniMax image models, including `maxInputImages: 16` for OpenAI,
  `minEdge: 512` for MiniMax `image-01`, `qualities` for OpenAI and Grok 2.0,
  `resolutions` including `1.5k` on xAI and `8K` on Nano Banana 3, `thinking`
  on OpenAI 2.6 and Google, `mask` on OpenAI and Nano Banana 3, `transparent`
  on OpenAI, Nano Banana 3, and Seedream 5.0-flash/pro, `seed` on MiniMax,
  `search` on Google (excluding Flash Lite) and Seedream 5.0-lite, and
  `svg`/`gif` on OpenAI 2.6 and `svg` on Nano Banana 3.

#### 2. Shared request & pre-call check (`crates/provider-common/src/images/mod.rs`)

```rust
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum OutputFormat {
    #[default]
    Png,
    Jpeg,
    Webp,
    Svg,
    Gif,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GifOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_duration_ms: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<InputImage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask: Option<InputImage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_fidelity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moderation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    #[serde(default)]
    pub search: bool,
    #[serde(default)]
    pub format: OutputFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compression: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gif: Option<GifOptions>,
}
```

`images::untaken(takes: &ImageCapabilities, request: &ImageRequest) -> Option<String>`
mirrors `videos::untaken` (0259): it checks `edits`, `max_input_images`,
`size`, `aspect`, `resolution`, `quality`, `thinking`, `transparent`, `mask`,
`input_fidelity`, `moderation`, `seed`, `search`, `svg`, and `gif` against the
catalog entry, plus normalizes case-insensitive tokens (`resolution`,
`quality`, `thinking`, `input_fidelity`, `moderation`) to the catalog's exact
spelling (e.g. `4k` → `4K` for Google/Seedream, `2K` → `2k` for xAI).

`ImageCall::check` in `crates/backend-user-shard/src/shard/media.rs` calls
`images::untaken` before sending anything to the vendor (just as `VideoCall::check`
does), refusing with `MediaRefusal::Untaken`.

#### 3. Plugin interface & relay compatibility

- `ImageAsk`, `ImageFacts`, and `MadeImage` (`compressed: bool`) in
  `crates/plugin-interface/src/providers.rs` gain matching optional fields with
  `#[serde(default, skip_serializing_if = ...)]`, keeping persisted job
  snapshots and catalog v1 entries backward-compatible.
- `ImageRequest`, `MadeImage`, and `Facts` (`image_limits: Option<ImageEntryLimits>`)
  cross `provider-common/src/media/channel.rs` (relay). Because
  `provider-relay/src/wire.rs` hashes the JSON Schema of `Call` and `Reply`
  into its wire protocol version, lender and borrower upgrade together across
  this change; `Facts.image_limits` lets borrowed subscription entries enforce
  and advertise the exact same per-entry limits as local ones.
- Subscription entries whose backend accepts a narrower subset than the
  vendor's API key (such as Codex for `mask`, `moderation`, `complexity`,
  `svg`, `input_fidelity`, and `xhigh`/`max` quality) report those limits via
  `ImageMaker::entry_restriction` (driving `entry_untaken` and `entry_limits`).
  Each maker also implements `ImageMaker::unsupported` to guard uncataloged
  models from paying for options its wire protocol cannot serialize.
  `ImageCall::check` refuses unpaid when the chosen entry cannot send an asked
  option, naming any ready entry that can with `--provider <entry>`, never
  silently switching from an included subscription to a paid API key.

#### 4. Provider makers

- **OpenAI API** (`crates/provider-openai-api/src/images.rs`): sends `size`
  (explicit `--size`, else existing `openai::size`), `quality`, `complexity`
  (from `thinking`), `background`, `moderation`, `output_format` (`png`,
  `jpeg`, `webp`, `svg`, `gif`), `output_compression` (for `jpeg`/`webp`,
  reporting `MadeImage::compressed = true` so the plugin preserves the bytes
  even across relays), `frame_count` & `frame_duration_ms` (for `gif`), `mask`
  (on edits), and `input_fidelity` (on edits).
- **Codex subscription** (`crates/provider-codex/src/images.rs`): sends `size`,
  `quality`, `background`, and `output_format: "gif"` with `frame_count` &
  `frame_duration_ms`, matching `openai/codex`'s `ImageGenerationRequest` /
  `ImageEditRequest`.
- **Google Gemini** (`crates/provider-google/src/images.rs`): sends
  `response_format.aspect_ratio` (normalized to the catalog's exact spelling
  via `images::aspect_token`), `response_format.image_size` (translating
  `0.5K` to the wire token `"512"`), `response_format.background`
  (`"transparent"` when asked), `response_format.mime_type` (`"image/png"` /
  `"image/jpeg"`, omitted on `--format svg`), `generation_config.thinking_level`,
  `generation_config.image_config.task: "svg_layering"` (for `--format svg`),
  `tools: [{ type: "google_search" }]`, and hard mask `annotations`
  (`base_image` + `mask`) on edits. `read_image` prefers an `image/svg+xml`
  output block when present so layered SVG returns the vector XML instead of
  its flattened PNG preview.
- **xAI API & Grok Build subscription** (`crates/provider-openai-api/src/images.rs`
  and `crates/provider-grok-build/src/images.rs`): send `aspect_ratio`
  (canonicalized via `images::aspect_token`, including decimal tokens such as
  `"19.5:9"`), `resolution`, and `quality`.
- **Volcengine Ark / BytePlus Seedream** (`crates/provider-bytedance/src/images.rs`):
  sends `size` (explicit `WxH`, resolution tier token, or computed `WxH` when
  both `--aspect` and `--resolution` are given), `background` (`"transparent"`
  when asked), `output_format` (`"png"` / `"jpeg"`), and `tools: [{ type:
  "web_search" }]`, plus `seed` and `optimize_prompt_options.thinking` for any
  Seedream model whose catalog entry enables them (Seedream 4.0–5.0 in the
  catalog set `seed: false` and `thinking: []`).
- **MiniMax** (`crates/provider-minimax/src/images.rs`): sends `width` and
  `height` (omitting `aspect_ratio`) when `--size` is asked, else
  `aspect_ratio` (canonicalized via `images::aspect_token`); sends `seed`.

#### 5. Tests

- Mirroring 0259's contract test for videos: one catalog-driven test reads
  `catalog/media/v1/models.json` and verifies for every image model and every
  maker that requests exercising each supported option pass `images::untaken`
  and serialize the expected vendor request fields, while unsupported options
  fail unpaid.
- Unit tests in `plugin-image` covering SVG validation, GIF frame reading,
  JPEG compression encoding, and `--size`/`--resolution` mismatch warnings.

## Spike

None needed for API schemas: every field, value range, and constraint was
verified against the vendors' current official API references and SDK source
code (OpenAI Images API, `openai/codex`, Google Nano Banana 2.1/3 Interactions
API, xAI/Grok Images API, BytePlus ModelArk Go SDK & docs, MiniMax Image
OpenAPI).

## Prior art

- **Vercel AI SDK** ([`packages/openai/src/image/openai-image-model.ts`](https://github.com/vercel/ai/blob/main/packages/openai/src/image/openai-image-model.ts),
  [`packages/xai/src/xai-image-model.ts`](https://github.com/vercel/ai/blob/main/packages/xai/src/xai-image-model.ts)):
  exposes `size`, `aspectRatio`, `mask`, and `seed` as top-level parameters and
  puts vendor-specific options (`quality`, `resolution`, `moderation`,
  `input_fidelity`) in `providerOptions`, emitting post-call `unsupported`
  warnings when an option is ignored. Jush departs in two ways: (1) common
  controls such as `--resolution`, `--quality`, `--thinking`, and `--search`
  are first-class CLI flags so agents do not have to guess per-vendor JSON
  keys, and (2) unsupported options fail before the vendor call (as in 0259)
  instead of warning after billing.
- **OpenAI Codex** ([`codex-rs/codex-api/src/images.rs`](https://github.com/openai/codex/blob/main/codex-rs/codex-api/src/images.rs)):
  models the ChatGPT/Codex backend's `ImageGenerationRequest` and
  `ImageEditRequest` with `size`, `quality`, `background`, and `GifOptions`
  (`output_format: "gif"`, `frame_count`, `frame_duration_ms`). Jush's
  `provider-codex` matches these exact wire fields.
- **LobeHub** ([`lobehub/lobehub`](https://github.com/lobehub/lobehub)):
  keeps per-model image parameters in a single model catalog rather than
  hardcoding them in callers. Jush follows the same single-source-of-truth
  pattern in `catalog/media/v1/models.json`.

## Alternatives

- **One `--size` flag that accepts both `3840x2160` and `4K`.** Confuses two
  different vendor contracts: pixel sizes forbid `--aspect`, while resolution
  tiers combine with `--aspect` (`--aspect 16:9 --resolution 4K`). Keeping
  `--size <WxH>` and `--resolution <tier>` distinct also matches `jush video
  --resolution` and the separate `Sizes`/`Custom size` and `Resolutions` fields
  already printed by `jush image models`.
- **Separate `--complexity` and `--thinking` flags.** OpenAI 2.6's `complexity`
  and Google's `thinking_level` control the exact same thing (pre-render
  planning computation, distinct from rendering quality). One `--thinking` flag
  with per-model allowed values from the catalog keeps the CLI smaller without
  lossy translation.
- **Translate `--resolution` into `WxH` on custom-size models (OpenAI,
  MiniMax).** Implicit pixel scaling disagrees with model caps (OpenAI's 8.29M
  pixel limit caps 1:1 at 2880×2880, not 4096×4096) and hides the exact
  dimensions. Showing each model's capabilities directly in `jush image models`
  lets callers pass `--size` where the model takes pixels and `--resolution`
  where it takes tiers.
- **Silently fall through from a subscription to a paid API key when an option
  is unsupported by the subscription.** A caller that expects an included
  subscription would be billed on an API key without asking. Refusing unpaid
  and naming `--provider <entry>` keeps billing explicit while exposing entry
  limits up front in `jush image models`.

## Open questions

None.
