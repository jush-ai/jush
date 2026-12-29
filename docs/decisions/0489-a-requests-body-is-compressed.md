---
status: accepted
---

# A request's body is compressed where the vendor reads it, and a picture enters small

## Problem

A request that must carry the whole conversation is plain JSON. Alex's
conversation of 200,000 tokens is 800 KB of text a request, which compresses to
200 KB, and its pictures are base64, a third larger than their bytes. A
screenshot enters the transcript as the PNG it came as, up to 500 KB, and every
request to every vendor replays it.

## Decision

- **Compression.** A body goes compressed to a vendor's own endpoint that reads
  it: zstd to OpenAI's Responses API, to Codex and to xAI; gzip to Anthropic
  and Google. Any other endpoint gets plain JSON, since a gateway may read no
  compressed body.
- **A vendor that stops reading it.** When a vendor refuses a compressed body
  (HTTP 415, or 400 before it ever read one), the same request goes again plain.
  When that passes, the entry's next ones go plain too, until the server
  restarts or the entry changes.
- **Pictures.** A PNG enters the transcript as lossless WebP when that is
  smaller: the same pixels, with their ICC profile. It does so only in a
  conversation whose endpoint is known to read WebP: a vendor's own, or a
  subscription. Any other endpoint gets the PNG, as before, and so does a model
  whose list of file types leaves WebP out.
- **A picture never changes its form** once it is in a transcript. JPEG, WebP
  and what is already there stay as they are. So no prompt cache breaks, and no
  signature of Anthropic's thinking blocks, which bind a picture as it was sent.

A conversation that moves from a vendor's own endpoint to one that reads no WebP
takes its WebP pictures along, which that endpoint refuses. A model whose list
leaves WebP out gets a line of text in their place, as for any file type it does
not read.

A body that would shrink more than 50 times goes plain: OpenAI refuses one of
more than 100 times, and Codex's service was seen to refuse some below that.

The design to build from:

- `jush_provider_common::form::BodyForm`, one for each entry, holds the table of
  the vendors' own endpoints: the coding each reads, and whether it reads WebP.
  It also knows whether the endpoint read or refused its coding.
- `jush_provider_common::Sending` codes the body and judges a refusal. It leaves
  out one thing at a time, first the names of files (0488, A picture is uploaded
  once, and named by its file ID after), then the coding, so the answer tells
  which it was. Codex, whose failures are its own, does the same on its HTTP
  path with the same `BodyForm`.
- `RequestLimits::webp` says it to the two places where a picture enters: a
  tool's result and a message's upload. `jush_agent_store::images::fit` repacks
  the PNG. Its `Change` tells a repacked picture, which the tool's result shows
  as it came, from a fitted one, whose size the result names.

## Spike

- One request with a picture on the vendors' own endpoints:

  | Vendor | gzip | zstd |
  | --- | --- | --- |
  | Anthropic | read | refused, HTTP 400 |
  | Google | read | refused, HTTP 415 |
  | xAI | read | read |
  | OpenAI, Responses | refused, HTTP 400 | read |
  | Codex | not tried | read |
  | OpenAI, Chat Completions | not tried | refused, HTTP 400 |
  | MiniMax, Ark | refused, HTTP 400 | refused, HTTP 400 |

- The prompt cache is the same for a compressed body: Anthropic and Google
  read from it what the plain one wrote.
- 832 KB of source text, and 5.8 MB of text with 20 pictures, by level:

  | Coding | Text | Text with pictures |
  | --- | --- | --- |
  | gzip 3 | 25.6%, 6 ms | 63.8%, 89 ms |
  | gzip 6 | 24.6%, 15 ms | 63.4%, 113 ms |
  | zstd 3 | 25.1%, 2 ms | 62.1%, 12 ms |
  | zstd 6 | 22.5%, 5 ms | 60.8%, 31 ms |

- 38 pictures of at most 2,000 px, 7.34 MB as PNG: 52% of that when each takes
  the smaller of PNG and the `image` crate's lossless WebP, equal pixels in all,
  a few milliseconds each. The gain depends on what wrote the PNG. Screenshots
  with an alpha channel shrink to 34% to 53%, and most of a browser's own to 58%
  to 90%. Two, with large smooth text, are smaller as PNG.
- libwebp's encoder reaches 28% on the same pictures, for a C library in the
  build.
- With its WebSocket refused, Codex read the 312 KB of a message with a picture
  as 221 KB of zstd, and the prompt cache held from one such request to the next.
- WebP with a color profile and in grayscale is read right by Anthropic, Google,
  xAI and Ark, and plain WebP through the Codex, Claude Code and Grok Build
  subscriptions and Antigravity's Claude models too. Its Gemini models were not
  tried, since the account had no quota left. Ollama's code names WebP among the
  types it takes.
- llama.cpp's server b13735 reads WebP through ffmpeg. Without it, all three of
  its APIs answer HTTP 400, `Failed to load image or audio file`.

## Prior art

- OpenAI [documents zstd](https://developers.openai.com/api/docs/guides/production-best-practices)
  for its Responses API; Codex's CLI sends it.
- Claude Code compresses its requests with gzip since 2.1.300, by its
  [changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md),
  and OpenCode does so to `api.anthropic.com`.

## Alternatives

- Compress to every endpoint and fall back when refused: a gateway that reads
  no compressed body answers with an error of its own, which looks like any
  other bad request.
- Lossy WebP or a smaller picture: text in a screenshot blurs, and the model
  misreads it.
- WebP to every endpoint, and PNG again after a refusal: one endpoint may serve
  models that read it and models that do not. A picture that changes its form
  later also breaks the caches and signatures above for the whole conversation.
- PNG at every request to an endpoint that is not known to read WebP: the same
  break when a conversation changes its endpoint, and each picture is encoded
  again for each request.

## Open questions

None.
