---
status: accepted
---

# A picture gets sharper in place

Supersedes: 0505 (A media preview does not fetch the recording), the choice
of the original for an unsized or very large still and on opening it.
Extends 0518 (A device can serve a copy of an attachment).

## Problem

Alex pauses over a thumbnail of a panorama. Without the panorama's size the
card downloads the whole file. Opening it in a narrow pane downloads the
same file, with nothing to see until it arrives. Even a nearby device can
take seconds to send it. The page forgets anything larger than one transfer
window, so another look can cost just as much.

## Decision

Show the picture Alex clicked, then sharpen it where it stands. Copy and
Download still ask for the original. Neither the upload limit nor what a
model sees changes.

```text
                 hover        open                 zoom to detail
reply  [tile] -> [preview]    [tile -> preview] -> [preview -> original]
                              same frame, scale and point under the pointer
```

- The original URL identifies the picture, never a particular rendition.
  Carry the loaded tile into the viewer when available. Choose one existing
  preset for the displayed long side in device pixels, not every intervening
  size. A hover card and a fitted large picture stop at the largest preset,
  even without dimensions. Zooming past the presets or to actual size asks
  for the original. A picture already sharp enough stays sharp on zoom out.
- Keep drawing the last good image while decoding its replacement, including
  on a failed upgrade. A different picture or a closed viewer no longer owns
  the pending read. The pane, floating viewer, phone and share use the same
  sizing rule. Device files, outside URLs, vector images, animations and
  recordings keep their own paths.
- Read an image's display dimensions from the opening already held at upload
  when possible, independently of the model's inline budget. No new full-file
  read. A still, like a poster, returns `Preview.source_size` after rotation
  as `X-Jush-Source-Size` on both paths. A cached still without that metadata
  can use the original's opening. No migration. An older runner or response
  without dimensions still gives the proportions, not a size to put in the
  title. Don't reset the view when better information arrives.
- Distinguish an animation from an unavailable still. An original returned
  for a thumbnail carries `X-Jush-Original: 1`, so zooming doesn't fetch the
  animation again, even when both are WebP. An unavailable preview
  may leave a hover card with the tile, never an implicit full download. An
  explicit open can still show the original if the decoder cannot make a
  preview. A network error is not a request for more bytes. Old pages can
  still open pictures and unmodified tile URLs still work.
- Reuse the page's private direct cache for windows of a large image. Keep
  at most one such image up to the existing still decoder's source budget,
  apart from the small objects, so a large download neither flushes the
  thumbnails nor fills memory with a movie. Index by snapshot and interval,
  not device or file name. Only reuse checked windows for that account;
  don't persist them, share them with a public page or join two encodings.
  A hit on one window doesn't promise a hit on the next. Older workers
  that expect a cache hit to finish the response must still work.

## Spike

In Chromium a tile with no declared size requested a preview. Hovering
requested the original, leaving canceled it, and coming back requested it
again. With dimensions the same card requested a screen-sized preview.
Opening either version requested the original. A second read of a large
original over a local WebRTC connection transferred the bytes again.

## Prior art

[PhotoSwipe](https://github.com/dimsemenov/PhotoSwipe/blob/master/src/js/slide/content.js)
stretches a placeholder and raises the largest requested display size.
[OpenSeadragon](https://github.com/openseadragon/openseadragon/blob/master/src/tiledimage.js)
keeps lower-resolution tiles until sharper ones cover them. Use the same
handoff with the whole-image presets Jush already serves, not a tile server.

## Alternatives

- Require smaller uploads: loses detail and does nothing for old pictures.
- Fetch the original behind every preview: a glance still costs a download.
- Keep every original or assume a synthetic response enters the HTTP cache:
  the first has no memory bound and the second doesn't work for a direct read.

## Open questions

None.
