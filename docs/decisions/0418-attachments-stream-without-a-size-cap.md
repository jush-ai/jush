---
status: accepted
---

# Attachments stream without a size cap

## Problem

Alex pastes a 40 MB log into a conversation (which becomes `pasted-text.txt`),
or drops a 600 MB build archive or screen recording into the composer, or asks
an agent to deliver a 200 MB export with `jush attachment upload`. Today Jush
refuses every one of those at 25 MiB (`ATTACHMENT_MAX_BYTES`): the browser
rejects the file before sending a byte, the backend caps `POST /api/attachments`
at 25 MiB, and `jush attachment upload` rejects files over 25 MiB on the device.

The 25 MiB ceiling existed because every step of an attachment's life buffered
the whole file in memory and sent it in one HTTP request:

- The browser ran `crypto.subtle.digest('SHA-256', await file.arrayBuffer())`,
  reading the entire file into JavaScript memory before uploading.
- `POST /api/attachments` sent the entire file in one request body, which hits
  reverse-proxy limits such as Cloudflare's 100 MB single-request cap, and the
  backend buffered the whole body into `Bytes`.
- `UserBlobs` stored and read blobs only as full `Bytes` buffers, so `GET
  /api/blobs/:sha256` (including byte-range video seeks), `GET
  /api/shares/:token/blobs/:sha256`, `resolve_upload` on message send,
  `jush attachment upload`, and `jush attachment download` (`Offers`) all held
  every byte of the file in backend memory at once.
- `upload_blocks` forwarded every image, audio, video, and PDF attachment
  inline to the model provider, coupling the attachment storage limit to model
  vendors' inline media caps.

Raising the constant alone would break behind a 100 MB proxy, exhaust server
and browser memory on large transfers, and break model turns when a large PDF
or video is attached.

## Decision

Attachments have no file-size cap across web uploads, pasted text files,
`jush attachment upload`, and `jush attachment download`. Empty files are still
refused. Only inline media sent directly to a model provider keeps a ceiling
(`MODEL_MEDIA_MAX_BYTES = 25 MiB`), matching model vendors' payload limits and
bounded image decoding; larger media and all non-media files enter the message
as an `<attachment id="aN" ... />` record alone, so the agent fetches them on
demand with `jush attachment download`, while the web app previews and streams
them via byte ranges as before.

### User-visible behavior

- Dropping, picking, or pasting any non-empty file in the composer or edit
  composer succeeds regardless of size, showing smooth upload progress in the
  existing attachment capsule. Only a 0-byte file is refused (`"{name} is
  empty."`).
- `jush attachment upload` and `jush attachment download` transfer files of any
  size without hitting a 25 MiB limit.
- Clicking a large text attachment in the viewer still opens its opening via a
  byte range (`attachmentSource`), and playing a large video streams only the
  requested byte ranges.

### Upload protocol (chunked, resumable, content-addressed)

Small uploads (`<= UPLOAD_CHUNK_BYTES`, 8 MiB) and deduplication probes keep
using the existing single-request route `POST /api/attachments?name=&sha256=`.
Uploads over 8 MiB use chunked resumable uploads reusing Jush's existing IETF
resumable-upload headers (`Upload-Offset`, `Upload-Complete`,
`UPLOAD_CHUNK_BYTES = 8 MiB` from `crates/runner-protocol/src/wire/pipe_frames.rs`):

```text
Browser                                    Backend + ObjectStore (Local / S3)
  |                                           |
  |-- 1. Stream-hash file (4 MiB slices)      |
  |-- 2. POST /api/attachments?name=&sha256=  |  (empty body, dedup check)
  |<-- 201 { attachment }  [done, 0 B sent]   |
  |    or 200 { attachment: null }            |
  |                                           |
  |-- 3. POST /api/attachments/uploads?name=&sha256=&size= (empty body)
  |                                           |-- begin WriteMultipart(>= 8 MiB)
  |<-- 201 { kind: "pending", id, chunkBytes }|   at blobs/<user>/<sha256>
  |    or  { kind: "done", attachment }       |
  |                                           |
  |-- 4. PUT /api/attachments/uploads/{id}    |
  |      Upload-Offset: 0, Upload-Complete: ?0|
  |      body: file.slice(0, 8 MiB)           |-- Sha256 + WriteMultipart
  |<-- 204 Upload-Offset: 8388608             |
  |      ... repeat 8 MiB chunks ...          |
  |-- 5. PUT /api/attachments/uploads/{id}    |
  |      Upload-Offset: N, Upload-Complete: ?1|
  |      body: final slice                    |-- verify Sha256 == expected
  |                                           |-- finish() + record attachment
  |<-- 201 { attachment }                     |
  |                                           |
  |  (on drop: HEAD /api/attachments/uploads/{id} -> 204 Upload-Offset: K)
  |  (on mismatch: 409 Upload-Offset: K -> resume from K)
  |  (on cancel: DELETE /api/attachments/uploads/{id} -> abort multipart)
```

Why pre-hash on the client and name `sha256` before opening the upload:

- Deduplication avoids transferring bytes for any file the user already holds,
  even a 1 GiB archive.
- `object_store::ObjectStore::put_multipart` writes directly to the final key
  `blobs/<user>/<sha256>` on both local storage (which stages a temporary file
  and renames atomically on `complete()`) and S3 (avoiding S3's 5 GB
  `CopyObject` limit, double transfer cost, and staging-key garbage collection).
- The backend still hashes every arriving byte and verifies
  `actual == expected` before calling `complete()`. A mismatch calls `abort()`
  and returns `400 Bad Request`, so corrupt bytes never become visible.

### Interfaces and data ownership

1. **Web API protocol (`crates/web-api-protocol/src/attachments.rs`)**
   - Remove `ATTACHMENT_MAX_BYTES` as a global attachment limit.
   - Re-export `UPLOAD_CHUNK_BYTES` (8 MiB), `UPLOAD_OFFSET`, and
     `UPLOAD_COMPLETE` from `jush_runner_protocol::wire` (single source of
     truth).
   - Keep `LEGACY_SINGLE_UPLOAD_MAX_BYTES: usize = 25 * 1024 * 1024` solely for
     single-shot `POST /api/attachments` so older loaded pages continue to work
     until refreshed.
   - Add `AttachmentUploadQuery` (`name`, required `sha256: BlobRef`, optional
     `size: Option<u64>` so the backend can scale storage multipart part sizes
     above 10,000 parts for multi-hundred-GiB uploads) and:

     ```rust
     #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
     #[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase")]
     pub enum AttachmentUploadAnswer {
         /// The user's blobs already hold the bytes; no chunks need to be sent.
         Done { attachment: AttachmentDto },
         /// Send `chunkBytes`-sized chunks to `/api/attachments/uploads/{id}`.
         Pending { id: String, chunk_bytes: u64 },
     }
     ```

2. **Streaming blob store (`crates/backend-blobs/src/blobs.rs`, `store.rs`)**
   - `UserBlobs::begin_upload(&self, expected: &BlobRef, declared_size: Option<u64>) -> Result<BlobUpload, ObjectError>`:
     opens `objects.put_multipart(&location)` wrapped in `WriteMultipart` with
     `multipart_part_size(declared_size)` (8 MiB up to ~78 GiB, scaling up in
     8 MiB steps above S3/R2's 10,000-part ceiling up to 5 GiB parts),
     coalescing writes via `WriteMultipart::write` (preventing fragmented-chunk
     memory blow-up), a running `BlobHasher`, and a 64 KiB `opening` buffer.
     - `write(&mut self, bytes: Bytes) -> Result<(), ObjectError>`: awaits
       bounded part capacity before advancing digest/offset, and aborts and
       invalidates the upload on any background part failure.
     - `finish(self) -> Result<BlobUploadOutcome, ObjectError>` (`Stored { size, opening }`,
       `Empty`, or `Mismatch`): aborts on mismatch, empty, or pre-existing key,
       and runs `multipart.finish()` on a spawned task so a dropped HTTP future
       cannot orphan S3/R2 parts.
     - `abort(self)` and `Drop`: dropping an unfinished `BlobUpload` spawns a
       detached `abort()` task so cancelled CLI or HTTP requests clean up
       multipart parts.
   - `UserBlobs::claim_opening(&self, blob: &BlobRef)`: reads the 64 KiB
     opening and records `put_again` under the garbage-collection lock so
     deduplication cannot race deletion.
   - `UserBlobs::fetch_once_stream(&self, blob: &BlobRef, declared_size: Option<u64>, open)`:
     single-flight streaming upload from a runner pipe, replacing full-buffer
     `fetch_once` for attachment copies.
   - `UserBlobs::head_size`, `open_range`, and `open_from`: stream lazily in
     bounded 8 MiB sequential storage range windows (`open_windowed`), paired
     with an idle S3 read timeout (60 s, no whole-request cutoff) in
     `S3Config::builder()` so slow or multi-gigabyte downloads never time out
     while bytes are moving.

3. **In-flight chunked uploads (`crates/backend-http/src/attachments.rs`)**
   - `AttachmentUploads` held in `AppState`, mapping upload IDs to
     `Arc<tokio::sync::Mutex<Option<PendingUpload>>>` scoped to `owner: UserId`,
     with a shutdown admission gate (`closed`) closed before `abort_all()`
     drains so concurrent `start_upload` calls abort immediately during shutdown.
   - Routes:
     - `POST /api/attachments/uploads` (JSON-limit empty body)
     - `PUT /api/attachments/uploads/{id}` (`DefaultBodyLimit::max(UPLOAD_CHUNK_BYTES as usize)`,
       per-chunk stall timeout `TRANSFER_IDLE`; any storage write failure
       removes and aborts the session so retries restart cleanly)
     - `HEAD /api/attachments/uploads/{id}`
     - `DELETE /api/attachments/uploads/{id}`
   - Idle sessions (no chunk for 10 minutes) are evicted and aborted cleanly;
     graceful shutdown closes admission and aborts remaining sessions.
   - Single-shot `POST /api/attachments` stays capped at
     `LEGACY_SINGLE_UPLOAD_MAX_BYTES` (25 MiB) for small uploads and older pages.

4. **Streaming HTTP blob & share routes (`crates/backend-http/src/blobs.rs`, `shares.rs`)**
   - `GET /api/blobs/{sha256}` and `GET /api/shares/{token}/blobs/{sha256}` use
     `head_size` + `RangeAnswer::of` + `open_range` + `Body::from_stream`.
     A 64 KiB `Range` read on a 1 GiB file reads only 64 KiB from storage.

5. **Streaming runner offers, `jush attachment`, & `jush conversation history open` (`crates/runner-client/src/offers.rs`, `crates/backend-device-access/src/attachment_commands.rs`, `crates/backend-user-shard/src/conversation/history.rs`, `crates/backend-http/src/runners.rs`)**
   - Extend `Offers` in `runner-client` with a streaming source trait
     (`OfferStream`, keeping `runner-client` free of a dependency on
     `backend-blobs`) alongside in-memory `Bytes`. `GET /api/offers/{id}` serves
     `Range` requests by streaming from the requested offset via `Body::from_stream`.
   - `jush attachment upload` (and reply pictures) passes `u64::MAX` to
     `device.hash_file_in`, rejects empty files explicitly before opening storage,
     and streams `opened.body` into `blobs.fetch_once_stream`.
   - `jush attachment download` and `jush conversation history open` both share
     `blob_offer_stream` + `download_stream` instead of buffering `Bytes` in memory.

6. **Decoupling attachment storage from model inline media (`crates/shared-types/src/content.rs`, `crates/agent-store/src/{attachments,media}.rs`, `crates/agent-transcript/src/replay.rs`, `crates/backend-device-access/src/uploads.rs`)**
   - Define `pub const MODEL_MEDIA_MAX_BYTES: u64 = 25 * 1024 * 1024;` in
     `crates/shared-types` (re-exported by `agent-store` and generated into
     `@jush-ai/protocol` for the gallery).
   - `resolve_upload` reads `blobs.opening(&record.sha256)` (at most 64 KiB +
     `size`) first. Only when `size <= MODEL_MEDIA_MAX_BYTES` and the media type
     is model-readable (`image/*`, `video/*`, `audio/*`, `application/pdf`) or
     has pixel dimensions does it read the full bytes for `HeldMedia`, image
     fitting, and `pixel_size`. All other files and larger media emit only
     `UserContentBlock::Attachment` (with text snippet from `opening`), using
     constant memory.
   - `BlobStore::get_within` and `media::read` enforce `MODEL_MEDIA_MAX_BYTES`
     before reading any blob body into `HeldMedia`, so commenting on or quoting
     an oversized attachment (`MediaSource::Ref`) maps to `Held::TooLarge`
     without exhausting backend memory.

7. **Browser client & UI (`packages/web/src/api/{sha256,uploads}.ts`, `packages/web-ui`, `packages/web-gallery`)**
   - Add a small pure-TypeScript incremental SHA-256 helper for files over
     `UPLOAD_CHUNK_BYTES` (reads 4 MiB slices via `file.slice().arrayBuffer()`,
     keeping JS heap flat and reporting hashing progress); files
     `<= UPLOAD_CHUNK_BYTES` continue using `crypto.subtle.digest`.
   - For files over `UPLOAD_CHUNK_BYTES`, upload via
     `POST /api/attachments/uploads?name=&sha256=&size=` + sequential `8 MiB`
     `PUT` chunks with `Upload-Offset` / `Upload-Complete`, `HEAD` resume with
     exponential backoff on non-advancing retries, `409` offset resync, and
     `DELETE` cleanup on cancel, restart, or terminal error.
   - Update `attachmentFileError` to refuse only empty files, update the refusal
     strings across all locales, and align gallery error and composer specimens
     with `MODEL_MEDIA_MAX_BYTES` and chunk limits.

### Backwards compatibility

- **Older pages** still call single-shot `POST /api/attachments` up to 25 MiB,
  which continues to work unchanged.
- **Older runners** already stream-hash any file size in `FsHashFile` when given
  `limit = u64::MAX`, already upload pipes in 8 MiB resumable chunks, and
  already download `/api/offers/{id}` with HTTP `Range` resume. No runner
  upgrade is required.
- **Stored data** needs no schema migration: `size` columns in SQLite are
  64-bit integers and `ConversationAttachment.width`/`height` are already
  optional. `PictureFailure::TooLarge` stays in `crates/shared-types` so older
  transcript blocks deserialize cleanly.

## Spike

- **Pure-TypeScript streaming SHA-256 throughput**: tested a 55-line
  incremental SHA-256 over 4 MiB slices in Bun against `crypto.subtle.digest`
  on 64 MiB of data. Result: bit-for-bit identical digest at **200 MiB/s**
  (~0.5 s for 100 MiB, ~5.1 s for 1 GiB) with constant ~4 MiB slice allocation
  and zero external dependencies.
- **`object_store` multipart semantics**: inspected `object_store 0.14.2`
  (`src/local.rs` and `src/upload.rs`). `LocalFileSystem::put_multipart_opts`
  stages to a temporary file and atomically fsyncs + renames on `complete()`,
  while `WriteMultipart::new_with_chunk_size(..., 8 MiB)` buffers arbitrary
  input writes into fixed 8 MiB parts satisfying S3 and Cloudflare R2's
  equal-size `>= 5 MiB` part rule with bounded concurrency.

## Prior art

- **IETF Resumable Uploads (`draft-ietf-httpbis-resumable-upload`) and
  [tusd](https://github.com/tus/tusd/blob/main/pkg/handler/unrouted_handler.go)**:
  create an upload resource, append chunks carrying `Upload-Offset` and
  `Upload-Complete`, answer intermediate chunks with `204` + `Upload-Offset`,
  answer offset mismatches with `409`, and query progress with `HEAD`. Jush's
  runner pipe uploads (`crates/runner-protocol/src/wire/pipe_frames.rs`) already
  implement this exact convention. We depart from tus 1.0 by omitting
  `Tus-Resumable` version negotiation and using `PUT` with `Upload-Complete`
  matching Jush's existing pipe uploads.
- **[OCI Distribution Specification](https://github.com/opencontainers/distribution-spec/blob/main/spec.md)
  chunked blob upload**: content-addressed blob uploads verify the SHA-256
  digest before committing the blob into the namespace. We depart by naming
  `sha256` at upload creation rather than only at completion so S3 multipart
  uploads target the final content-addressed key directly without a post-upload
  `CopyObject` (which S3 caps at 5 GB).
- **Apache Arrow `object_store::WriteMultipart`**: fixed-size multipart part
  buffering with bounded `JoinSet` backpressure across LocalFS and S3.

## Alternatives

- **Raise `ATTACHMENT_MAX_BYTES` to 95 MiB without chunking**: leaves Jush
  blocked at reverse-proxy limits (Cloudflare's 100 MB cap) and cannot handle
  1 GiB recordings, datasets, or archives.
- **Add a configurable per-attachment size cap in Settings → Storage**: still
  requires the full streaming and chunked-upload architecture underneath, while
  introducing a setting mainstream messaging and file apps omit; total server
  storage is already visible in Settings → Storage.
- **Upload chunks without client pre-hashing (stage then rename/copy)**:
  forfeits zero-byte deduplication on large re-uploads and requires an extra
  copy-and-delete step on S3 (failing past 5 GB without multipart copy) plus
  orphan staging cleanup.

## Open questions

None.
