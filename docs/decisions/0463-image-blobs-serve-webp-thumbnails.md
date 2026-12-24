---
status: accepted
---

# Image blobs serve cached WebP thumbnails

Supersedes: nothing. Extends 0435 (Attachments offer Download apart from
preview) and 0032 (The viewer shows the attachment).

## Problem

Every image rendered small on a conversation or share page loads the blob's
full original bytes from `GET /api/blobs/{sha256}?type=…` or
`GET /api/shares/{token}/blobs/{sha256}?type=…`: a 20 px tool-row picture, a
14 px inline attachment capsule, a 160 × 96 px quoted comment picture, and a
248 × 240 px message tile.

When Alex attaches or captures twenty 4K PNG screenshots (5–10 MB each) over a
session, opening that conversation or share pulls over 100 MB over the network
and decodes hundreds of megabytes of full-resolution bitmaps in the browser
just to paint tiny strips and tiles.

## Decision

The blob routes accept an optional `thumb` preset (`sm` or `md`) and return a
cached WebP thumbnail, scaled down to fit within that preset's longest side
while keeping its aspect ratio and never enlarging. The original blob stays
unchanged, and every full-size view and download keeps using it.

| Surface | URL | Size |
| --- | --- | --- |
| Tool-row picture (`RowPicture`) | `thumb=sm` | At most 160 px on the longest side |
| Inline capsule (`AttachmentCapsule`) | `thumb=sm` | At most 160 px on the longest side |
| Message tile (`media-lone`, `media-run`) | `thumb=md` | At most 640 px on the longest side |
| Quoted comment picture (`UserBlock`) | `thumb=md` | At most 640 px on the longest side |
| Hover preview (`PicturePreview`) | Original (loaded lazily on hover) | Original |
| Media viewer (`MediaView`, `ImagePreview`) | Original | Original |
| Download (`download(url)`) | Original (omits `type` and `thumb`) | Original |

### Protocol and HTTP

`jush-web-api-protocol` defines the preset enum once and exports it to
`@jush-ai/protocol`:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThumbnailSize {
    /// Small thumbnails: 160 px longest side (row pictures, inline capsules).
    Sm,
    /// Medium thumbnails: 640 px longest side (message tiles, comment quotes).
    Md,
}
```

```ts
export type ThumbnailSize = 'sm' | 'md'
```

Both `GET /api/blobs/{sha256}` and `GET /api/shares/{token}/blobs/{sha256}`
share `stream_blob_answer`, which reads `thumb` from the query string:

- Absent: streams the original blob as before.
- `sm` or `md`: serves the cached or newly generated WebP thumbnail with
  `Content-Type: image/webp` and byte-range support (via `RangeAnswer::part_of`).
  The `/api/blobs` route keeps `Cache-Control: private, max-age=31536000, immutable`
  and `Vary: Cookie`; the share route keeps its existing `private, no-store`
  middleware headers.
- Any other value: responds with `400 Bad Request`.
- Missing original blob: responds with `404 Not Found` (shares still check
  `share_shows_blob` first).
- Non-raster, unsupported, oversized, or undecodable blob (such as
  `image/svg+xml`, HEIC, video, or corrupt bytes): falls back transparently to
  streaming the original blob with its requested `type`, never failing a valid
  blob with a server error.

### Generation, storage, and ownership

`jush-backend-blobs` owns thumbnail generation, caching, deduplication, and
cleanup. No SQLite table or message record stores thumbnail metadata.

```text
object store (local data directory or S3/R2 bucket)
+-- blobs/<userId>/<sha256>                 original immutable bytes
+-- thumbnails/<userId>/<sha256>-sm.webp    derived 160 px WebP cache
+-- thumbnails/<userId>/<sha256>-md.webp    derived 640 px WebP cache
```

On a thumbnail request for `(user, blob, size)`:

1. Skip generation immediately and fall back to the original if `type` is
   `image/svg+xml` (or another known non-raster type).
2. Read `thumbnails/<userId>/<sha256>-<size>.webp` from the object store. On
   hit, serve those bytes; on a cache-read error other than `NotFound`, log a
   warning and continue as a miss so a readable original still serves.
3. On miss, join an in-process singleflight map keyed by
   `(UserId, BlobRef, ThumbnailSize)`. The first caller spawns a detached task
   that owns the singleflight guard and semaphore permit so cancelling an HTTP
   request never frees a permit while a blocking decode is still running.
4. Inside the detached task, recheck the thumbnail cache once (avoiding
   duplicate decodes on delayed misses), then check `head_size` of
   `blobs/<userId>/<sha256>`. Return `404` if missing, or fall back to
   streaming the original if the blob exceeds `MAX_SOURCE_BYTES`.
5. Acquire an owned permit from a shared `tokio::sync::Semaphore`, read the
   original bytes, and run decoding, resizing, and WebP encoding on
   `tokio::task::spawn_blocking` (moving the permit into the closure; a panic
   in the blocking task is logged and falls back to the original):
   - Sniff the format from the bytes (`image::guess_format`), accepting PNG,
     JPEG, WebP, and GIF; anything else falls back.
   - Read header dimensions and `decoder.total_bytes()`, verify
     `decoded_bytes + width * height * 4 <= MAX_DECODE_BYTES` and reserve
     `decoded_bytes` against `Limits` before `DynamicImage::from_decoder`, then
     apply EXIF `Orientation`.
   - Compute target dimensions fitting inside `size.max_side()` on the longest
     side, preserving aspect ratio, clamping the shorter side to at least 1 px,
     and never enlarging smaller images.
   - Check whether any pixel has alpha `< 255`. Resize opaque images as `Rgb8`
     and transparent images as `Rgba8` via `fast_image_resize` (`CatmullRom`,
     relying on its built-in `mul_div_alpha: true` premultiplication).
   - Encode lossy WebP at quality 82 using Google's `libwebp` 1.5.0 statically
     compiled via `libwebp-sys2` (`WebPEncodeRGB` for opaque, `WebPEncodeRGBA`
     for transparent).
6. Lock `self.puts`, recheck that `blobs/<userId>/<sha256>` still exists (if
   GC removed it mid-decode, skip caching and return `Missing`), and store the
   WebP bytes at `thumbnails/<userId>/<sha256>-<size>.webp` with
   `PutMode::Create` (ignoring `AlreadyExists`; a transient cache write failure
   is logged and the generated bytes are still returned).

Fixed limits and why each exists:

- **Two fixed presets (`sm` = 160 px, `md` = 640 px)**: prevents arbitrary query
  dimensions from exhausting CPU and object-store space.
- **`MAX_SOURCE_BYTES = 64 MiB`**: thumbnail generation buffers the source blob
  to decode it; larger blobs fall back to streaming so a multi-gigabyte file
  cannot exhaust server memory.
- **`MAX_DECODE_BYTES = 256 MiB`**: stops decompression bombs from allocating
  unbounded pixel buffers, matching `crates/agent-store/src/images.rs`.
- **Concurrent generation semaphore (`available_parallelism().clamp(1, 4)`)**:
  caps peak decode memory and CPU when opening a conversation full of uncached
  screenshots on a small server (such as a 512 MB instance).

Garbage collection and storage accounting:

- `UserBlobs::delete_unless_put_again` deletes every known preset key
  (`thumbnails/<userId>/<sha256>-{sm,md}.webp`, ignoring `NotFound`) **before**
  deleting `blobs/<userId>/<sha256>`. This needs no extra `LIST` call and
  prevents a crash mid-deletion from leaving an orphaned thumbnail reachable
  without its original blob.
- `BlobStores::bytes_by_user` sums `blobs/` and `thumbnails/` per user so
  Settings › Storage accounts for derived thumbnail space as well.

### Frontend and gallery

- `BlobUrl` becomes `(ref: string, mediaType: string, thumb?: ThumbnailSize) => string`.
  `useMediaUrl` and `useMediaAddress` accept an optional `thumb?: ThumbnailSize`,
  applying it only when `source.type === 'ref'` and the media type is a raster
  image (`image/*` other than `image/svg+xml`).
- `packages/web/src/api/blobs.ts` appends `thumb` in `preview` for raster
  images and strips both `type` and `thumb` in `download(url)` so downloads
  always fetch the original file.
- `MessageAttachment` gains `thumbnailUrl?: string`, populated by
  `describedAttachment` (and gallery fixtures) with `blobUrl(blob, mediaType, 'md')`
  for raster images.
- `markdown/render.ts` renders message tiles with
  `<img src="thumbnailUrl ?? url" data-full-src="url">`, while `<a href>` and
  `attachmentMedium` keep the original `url`. `markdown/media-run.ts` keeps
  declared original dimensions ahead of `loadedSize` for tile layout and uses
  `data-full-src` (with `size = renderedSize`, never the thumbnail's pixel
  dimensions) for `PicturePreview`.
- `RowPicture`, `AttachmentCapsule`, `UserBlock` comment quotes, and message
  tiles attach `data-full-src` to every thumbnail `<img>`. `ContextMenu` (`Copy
  Image` and `Save Image`, including the iOS Home Screen share sheet) and
  comment/send-to-conversation actions (`pictures.ts`) resolve `data-full-src`
  and declared original dimensions so they always keep the original bytes and
  dimensions.
- On iOS Safari, long-pressing a feed thumbnail uses Safari's native
  `-webkit-touch-callout` menu, which operates on the displayed `<img>`; tapping
  the tile opens the full-resolution viewer where both Download and long-press
  save the original.
- `packages/web-gallery` updates `galleryBlobUrl` (appending `?thumb=<size>` for
  raster fixture URLs), `upload-sweep`, and `attachments` fixtures so gallery
  specimens exercise the same `data-full-src` and thumbnail branches.

### Compatibility

- **Older pages** omit `thumb` and receive original blobs unchanged.
- **Newer pages against an older backend** send `thumb=sm|md`; older backends
  parse only `type` and ignore unknown query parameters, returning the original
  image instead of failing.
- **Existing stored blobs** require no migration: thumbnails generate on first
  request and cache automatically.

## Spike

Uncertain points were whether `libwebp-sys2` (`0.1.11`, bundled `libwebp` 1.5.0,
`static` feature, BSD-3-Clause) compiles cleanly without system libraries, how
fast full decode-resize-encode runs on a 4K screenshot, and how `image` 0.25
handles alpha transparency, animated GIFs, and small icons.

Running a release-mode spike crate (`image` 0.25 + `fast_image_resize` 6 +
`libwebp-sys2` 0.1.11) on Apple Silicon showed:

- Clean static C build with no system `libwebp` dependency and a root `LICENSE`
  file matching `BSD-3-Clause` (`xtask notices`).
- Synthetic 4K opaque PNG (3840 × 2160, 7.65 MB) → `sm` (160 × 90): 1.93 KB in
  78 ms; `md` (640 × 360): 22.1 KB in 64 ms.
- Transparent 1024 × 1024 PNG (25.5 KB) → `sm` (160 × 160): 2.41 KB with alpha
  preserved via premultiplied resizing.
- Multi-frame animated GIF (640 × 480, 3 frames) → `sm` (160 × 120): 122 bytes
  from frame 1.
- Small 32 × 32 transparent PNG (223 bytes) → `md` (32 × 32, not upscaled):
  114 bytes.

## Prior art

- [Zulip](https://github.com/zulip/zulip/blob/main/zerver/lib/thumbnail.py) and
  its [upload view](https://github.com/zulip/zulip/blob/main/zerver/views/upload.py)
  serve immutable WebP thumbnails (`840x560.webp`), apply EXIF orientation, cap
  total pixels against decompression bombs, and produce static frames alongside
  originals. Jush departs from Zulip's asynchronous job queue and
  `ImageAttachment.thumbnail_metadata` database table: because Jush blobs are
  already immutable and content-addressed, on-demand generation into a
  deterministic object-store key covers every upload entry point and historical
  blob without extra database state or backfill jobs.
- [Matrix Synapse](https://github.com/element-hq/synapse/blob/develop/synapse/media/thumbnailer.py)
  (`media_repository.py`) generates discrete aspect-preserving `scale`
  thumbnails (such as 320 × 240 and 640 × 480) at quality 80 with pixel limits
  and request deduplication. Jush departs by accepting only the two named
  presets (`sm`, `md`) directly rather than arbitrary dimensions snapped to a
  configured table, and by storing no thumbnail index rows in the database.
- [Discourse](https://github.com/discourse/discourse/blob/main/app/models/optimized_image.rb)
  guards on-demand resizing with both a per-image lock and a host-level
  concurrency lock to prevent runaway CPU on web workers, and skips vector
  SVGs. Jush adopts the same two-level guard (singleflight per thumbnail plus a
  concurrency semaphore) while keeping thumbnails purely derived in object
  storage rather than tracked as database models.

## Alternatives

- **Embedded thumbnails (EXIF / HEIF `thmb`) or interlaced PNG / progressive
  JPEG**: browsers always download and decode the entire `<img>` file, PNG
  screenshots carry no EXIF thumbnail, Adam7-interlaced PNG files are typically
  10–30% larger, and content-addressed originals cannot be rewritten.
- **Eager generation on upload**: adds work to every blob producer (browser
  upload, CLI, tool results, generated images), computes thumbnails for images
  never viewed small, and still needs a backfill or lazy fallback for existing
  blobs.
- **Local-only LRU disk cache**: lost on container restart and not shared
  across instances in S3/R2 deployments.
- **Pure-Rust WebP encoders**: `zenwebp` is AGPL-3.0, which is outside the
  permissive licenses accepted by `xtask notices`; `image-webp` only supports
  lossless WebP encoding, which is far larger than lossy WebP for screenshots
  and photos.
- **Separate route path (`/api/blobs/{sha256}/thumbnails/{size}`)**: a newer
  web bundle talking to an older backend during an upgrade would fail with 404
  instead of falling back cleanly to the original blob.

## Open questions

None.
