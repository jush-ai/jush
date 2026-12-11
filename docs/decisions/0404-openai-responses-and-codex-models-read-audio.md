---
status: accepted
---

# OpenAI Responses and Codex models read audio natively

Supersedes: 0355 (Gemini models read audio, and Antigravity's model reads
every medium Gemini reads), the wire table where OpenAI API carries only
images and PDFs and Codex carries only images.

## Problem

Alex attaches `standup.mp3` to a message or runs `jush file view standup.mp3`
while using GPT-6.3 Astra (`gpt-6.3-astra`) through Codex or an OpenAI API key.
Although the model advertises audio input (`input_modalities: ["text", "image",
"audio"]`), the recording reaches the model only as text: `provider-codex`
ignores `"audio"` in `input_modalities` and declares `MediaKinds::IMAGES`,
`provider-openai-api` declares `MediaKinds::IMAGES_AND_DOCUMENTS`, and
`provider-common`'s Responses encoder turns every audio part into
`unsent_text`. Conversely, `models.dev` expands OpenAI's `"audio"` modality to
all six Jush audio extensions, including `.flac` and `.aiff`, which OpenAI's
Responses endpoints reject with HTTP 400.

## Decision

### Encode supported audio as `input_audio` in Responses requests

`crates/provider-common/src/openai_request.rs` owns the single source of truth
for OpenAI Responses inline audio:

```rust
pub const RESPONSES_AUDIO_EXTENSIONS: [FileExtension; 4] = [
    FileExtension::Mp3,
    FileExtension::Wav,
    FileExtension::Ogg,
    FileExtension::M4a,
];

pub enum InputPart<'a> {
    InputText { text: Cow<'a, str> },
    InputImage { image_url: Cow<'a, str>, detail: &'static str },
    InputAudio { audio_url: String },
    InputFile { filename: &'a str, file_data: String },
}
```

- `supports_responses_audio(media_type)` matches `audio/mpeg`, `audio/wav`,
  `audio/ogg`, and `audio/mp4` directly against `RESPONSES_AUDIO_EXTENSIONS`.
- Supported recordings encode as `{"type": "input_audio", "audio_url":
  "data:<media_type>;base64,..."}` in user messages (`responses_user_parts`), in
  OpenAI API follow-up tool-media messages (`ToolMedia::FollowUp`), and inline
  inside Codex's `function_call_output.output` array (`ToolMedia::Inline`).
- Any unsupported audio type (such as `audio/flac` or `audio/aiff` on a
  custom-configured compatible model) falls back to `MediaBytes::unsent_text()`
  instead of sending a data URL the server rejects.
- Jush's existing attachment ceiling (`ATTACHMENT_MAX_BYTES = 25 MiB`, ~33.3
  MiB base64) and tool-view ceiling (`MEDIUM_CAP_BYTES = 16 MiB`, ~21.3 MiB
  base64) already sit below OpenAI's 50 MiB inline audio data URL limit.
  OpenAI also enforces a 20-minute per-clip duration limit and a 64 MiB
  per-request decoded-audio ceiling; as with Gemini audio and video, Jush does
  not demux recordings to enforce duration or decoded PCM size locally and
  relies on the vendor's refusal when a recording exceeds those bounds.

### Advertise audio only on wires and formats that accept it

- `crates/provider-common/src/contract.rs` adds `AudioFormats` (`All` and
  `Responses`), `MediaKinds::carries_media_type`, `MediaKinds::IMAGES_AND_AUDIO`,
  and `MediaKinds::IMAGES_AUDIO_AND_DOCUMENTS` (both with
  `AudioFormats::Responses`). Both `MediaKinds::reads` (used by `jush file
  view` and `viewable`) and `crates/agent-transcript/src/replay.rs` gate on
  `carries_media_type`, so even a custom OpenAI-compatible Responses model that
  manually lists `.flac` or `.aiff` refuses those formats cleanly rather than
  reporting `shown to you` while sending text.
- `crates/provider-codex/src/models.rs` expands `"audio"` in `input_modalities`
  to `RESPONSES_AUDIO_EXTENSIONS` alongside `"image"` ->
  `IMAGE_FILE_EXTENSIONS`, and `CodexRuntime::request_limits` declares
  `MediaKinds::IMAGES_AND_AUDIO` for both `messages` and `tool_results`.
- `ProviderFamily::vendor_audio_extensions` (`crates/provider-registry/src/families.rs`)
  feeds `VendorReading.audio_extensions` (`crates/provider-common/src/models_dev.rs`),
  and `OpenAiFamily` (`crates/backend/src/families.rs`) maps `"openai"` to
  `RESPONSES_AUDIO_EXTENSIONS` so `models.dev` entries for OpenAI list `.mp3`,
  `.wav`, `.ogg`, and `.m4a` without `.flac` or `.aiff`, leaving Gemini's six
  audio extensions unchanged.
- `OpenAiRuntime::request_limits` (`crates/provider-openai-api/src/lib.rs`)
  declares `MediaKinds::IMAGES_AUDIO_AND_DOCUMENTS` for both `messages` and
  `tool_results` when `wire == WireApi::Responses`, while keeping
  `MediaKinds::IMAGES_AND_DOCUMENTS` on `WireApi::ChatCompletions`, which does
  not accept Responses `input_audio` items.

| Wire | `messages` | `tool_results` |
| --- | --- | --- |
| Gemini API, Antigravity | every kind | every kind |
| OpenAI API (`WireApi::Responses`) | images, audio (MP3/WAV/OGG/M4A), PDFs | images, audio (MP3/WAV/OGG/M4A), PDFs |
| OpenAI API (`WireApi::ChatCompletions`), Anthropic API, Claude Code | images, PDFs | images, PDFs (API) / images (CLI) |
| Codex | images, audio (MP3/WAV/OGG/M4A) | images, audio (MP3/WAV/OGG/M4A) |
| Grok Build | images | images |

- `packages/web-gallery/src/fixtures/catalog.ts` and
  `packages/web-gallery/src/fixtures/settings.ts` update the audio-capable
  OpenAI/Codex specimen models to list `.mp3`, `.wav`, `.ogg`, and `.m4a`.

### Older data and persisted catalogs

- `crates/provider-registry/src/catalog.rs` bumps `CATALOG_FORMAT_VERSION` from
  `2` to `3` so persisted `model_catalogs` rows refresh immediately after
  upgrade and re-read Codex and OpenAI `accepted_extensions`.
- Messages with audio attached before this change already stored
  `UserContentBlock::Audio`; replay now delivers supported recordings natively
  on Responses and Codex models that accept them.

## Spike

Sent a spoken test recording (`"The code word is amber fox nine."`) encoded in
six formats to `chatgpt.com/backend-api/codex/responses` with `gpt-6.3-astra`:

| Placement and format | HTTP status | Model reply |
| --- | --- | --- |
| User message, `wav` (`audio/wav`) | 200 | Heard (`"Ember Fox Nine"`) |
| User message, `mp3` (`audio/mpeg`) | 200 | Heard (`"Ember Fox Nine"`) |
| User message, `m4a` (`audio/mp4`) | 200 | Heard (`"Ember Fox Nine"`) |
| User message, `ogg` (`audio/ogg`) | 200 | Heard (`"Ember Fox Nine"`) |
| User message, `flac` (`audio/flac`) | 400 | `invalid_value`: unsupported audio MIME type |
| User message, `aiff` (`audio/aiff`) | 400 | `invalid_value`: unsupported audio MIME type |
| Inline `function_call_output.output`, `mp3` (`audio/mpeg`) | 200 | Heard (`"Ember Fox Nine."`) |

## Prior art

- [OpenAI Codex](https://github.com/openai/codex)
  (`codex-rs/protocol/src/models.rs`, `codex-rs/utils/audio/src/lib.rs`) sends
  inline audio as `{"type": "input_audio", "audio_url": "data:<mime>;base64,..."}`
  in both user messages (`ContentItem::InputAudio`) and tool outputs
  (`FunctionCallOutputContentItem::InputAudio`), accepting `audio/wav`,
  `audio/mpeg`, `audio/mp4`, `audio/ogg`, and `audio/webm` up to 50 MiB.
- Jush follows the same wire shape and MIME allowlist over its closed
  `MODEL_MEDIA_TYPES` table (where `.webm` is classified as `video/webm`),
  keeping inline data URLs without introducing a separate OpenAI Files API
  upload lifecycle.

## Alternatives

- **Upload recordings through OpenAI's Files API (`file_id`).** Adds remote
  object lifecycle and deletion state across sessions and is unavailable on the
  stateless Codex backend for arbitrary Jush attachments; inline data URLs
  already cover Jush's 25 MiB attachment and 16 MiB tool-view caps.
- **Accept all six `AUDIO_FILE_EXTENSIONS` and fall back to text for FLAC and
  AIFF only in the request encoder.** Misleads the user and `jush file view`
  into thinking OpenAI models read `.flac` and `.aiff` natively, storing unused
  tool audio blobs that never reach the model.

## Open questions

None.
