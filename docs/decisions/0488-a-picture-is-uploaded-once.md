---
status: proposed
---

# A picture is uploaded once, and named by its file ID after

## Problem

Alex's conversation on a Gemini API key holds 40 screenshots of 200 KB. The API
has no WebSocket and no state, so each of the turn's 30 requests carries all 40
again as base64: 10.6 MB a request, 320 MB for the turn, for pictures the
vendor saw at the first.

## Decision

An entry whose API takes the whole conversation each time and has a Files API
uploads a picture once, and later requests name its file.

```text
request 1   ... picture (base64, 267 KB)          answered: POST /files
request 2   ... {"fileData": {"fileUri": "…"}}    100 bytes in its place
```

- **Who.** Google, xAI and Volcengine Ark, each at its own official endpoint.
  OpenAI needs none, since its requests carry only what is new (0487, A
  Responses entry sends only what is new, through a device too). A compatible
  endpoint, a subscription and a borrowed entry keep base64.
- **Not Anthropic**, whose Files API reads as well as the others'. A signature
  of its thinking blocks binds everything before the block as it was written,
  and a picture's base64 and each file of the same picture count as different
  content: once a picture changes its form, every later request is refused. Its
  bodies are compressed instead (0489, A request's body is compressed where the
  vendor reads it, and a picture enters small).
- **What.** Pictures, of a message and of a tool's result, and at Google every
  medium it takes: PDFs, videos and recordings.
- **A new picture waits for nothing.** The first request with it carries its
  bytes. Once the vendor begins to answer it, a copy goes up, so the two never
  share a slow link and nothing the vendor refuses is uploaded. The next
  request names the file, or carries the bytes once more when the copy is not
  there yet.
- **A picture an earlier request carried** whose file Jush does not have, as
  after a restart of the server, a change of model or a change of the entry,
  goes up before the request, eight at a time. A conversation with many pictures
  then never has to cross in one request, which a slow link may not finish in
  time. A video at Google goes as a new one does, since Google processes it
  before a request may name it, for seconds or minutes.
- **Only what a request carries is uploaded.** Google's requests replay another
  vendor's calls as text, without their pictures.
- An upload that fails, or takes more than two minutes, leaves its request's
  pictures as base64 for ten minutes.
- **The vendor deletes the file**: after 24 hours at xAI, as Jush asks at the
  upload; after 48 hours at Google and 7 days at Ark, their own terms. Ark
  refuses a file that ends within three days, so a request names one for four. A
  conversation that goes on later uploads its pictures again.
- **A file the vendor no longer has** fails the request. Jush sends every
  request that named a file and was refused, with HTTP 400, 403, 404 or 422,
  once more with the bytes. When that passes, the file was the reason: the
  picture goes as base64 for ten minutes, and is then uploaded again.
- **It is on for every such entry**, with no setting. Until a file ends, every
  key of the same project or team can read it.
- **The prompt cache** is lost from a picture on when the picture changes its
  form. A new picture changes it once, with the next request, when only one step
  follows it: about the picture's own 1,000 to 2,000 tokens are read again.

The design to build from:

- `jush_provider_common::files::Files`, one for each entry and its key, maps the
  picture's content hash to the file's ID and its end, in memory alone: the
  transcript holds the bytes, and a restarted server uploads again. Each
  provider gives it an upload of its own API.
- The body encoder asks for the name of each picture, of a message and of a
  tool's result (`Named::id`), and writes the ID when there is one with more
  than an hour left. What it asked for and got no name for is what the request
  carries: no other place decides what to upload.
- `jush_provider_common::Sending` is the one loop of the providers. It encodes a
  request, has the vendor hold the older pictures the body would carry
  (`Files::hold`) and encodes it again, sends it, sends it again with the bytes
  when it was refused, and has the new pictures copied once the vendor answers.

## Spike

One picture with a word and a number, asked for by base64 and by ID, on the
vendors' own endpoints:

| Vendor | By ID | In a tool's result |
| --- | --- | --- |
| Anthropic | read right | read right |
| Google | read right | read right |
| Ark | read right | read right |
| xAI | read right | read right |
| OpenAI | the ID was resolved; no answer, since the key has no credit | same |
| MiniMax | `file` as a source is refused; `mm_file://` not answered, since the key has no credit | not tried |

- **The cache**, with the picture before a long text, asked five times: the
  second base64 reads the cache (8,542 of 10,591 tokens at Google, 8,832 of
  8,921 at xAI). The first by ID reads none at Google and 128 at xAI, and the
  second reads it again. Ark's cache comes and goes with base64 alone, too, and
  read nothing by ID.
- **An upload** of 640 KB takes 0.7 to 1.1 seconds at xAI and Ark, and 1.9 to
  2.7 at Google; ten at once take 1.5 to 3.
- Ark reads an image by ID over Chat Completions too, as `image_url.file_id`.
- A PDF by ID is read right at Anthropic and at Google.
- A thinking block made after a picture as base64, or as file A, then replayed
  after the picture as base64, as file A, or as file B of the same bytes:
  Anthropic's Sonnet 5.6 and Opus 5.6 refuse the four of the six in which the
  form changed, with `Content before this block differs from when it was
  created`. Google's signed calls pass in all six. xAI's encrypted reasoning
  passed a change each way in a conversation.
- A deleted file fails with HTTP 404 at Anthropic, xAI, OpenAI and Ark, and with
  403 at Google.
- Ark refuses a file that ends before the response would, three days on by
  default even with `store: false`. A file is ready half a second after its
  upload. Its coding plan, at another path of the same host, answers an upload
  with HTTP 404.
- Google has a picture, a PDF and a recording ready with the upload's answer. A
  video of one second was processed for two seconds more.
- Claude Code's CLI hands a picture given by ID on to the vendor as it is. But
  only the account's sign-in can upload a file its account may read, and only
  the CLI may use that sign-in; the CLI has no command that uploads.

## Prior art

- Anthropic's [Files API](https://platform.claude.com/docs/en/build-with-claude/files)
  and Google's [Files API](https://ai.google.dev/gemini-api/docs/files) are
  for this case.
- OpenCode's issue 65171 asks for the same for Anthropic.

## Alternatives

- Anthropic's files from the first request on, uploaded before it: the ID must
  then hold for as long as the conversation does, across restarts, for a file
  the vendor may lose. A lost one ends the conversation, or costs its thinking
  (`prefix_mismatch_behavior: drop_block`, a beta).
- Upload each new picture before the first request, too: it crosses once, not
  twice, and never changes its form, but every step with a screenshot starts one
  to two seconds later.
- Files without an end, deleted by Jush: a server that is removed or loses its
  data leaves the user's pictures at the vendor for good.
- IDs kept in the conversation's database: they save one upload a picture and
  one loss of the prompt cache after a restart, and add a record that can go
  stale.

## Open questions

None.
