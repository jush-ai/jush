---
status: accepted
---

# A media preview does not fetch the recording

Supersedes: 0463 (Image blobs serve cached WebP thumbnails), the image-only
presets and the use of the original in every hover card.

## Problem

Alex opens a reply with two recordings. To draw their waveforms the page
fetches and decodes both files, even in a hidden tab. A video tile asks the
browser for metadata, which can read a whole short clip. Resting the pointer
on a screenshot fetches the original even for a small card.

## Decision

Keep the tiles, hover cards, players, seek bars and times. Load a poster for a
video and the duration and loudness for a recording. Opening, playing, saving,
copying and dragging still use the original. No change to what a model gets.

```text
   [still ▶]    [▶ recording.wav   2:00]    pointer -> larger still
                [  ▂▃▂▅▃▆▃▂▁▅▃▂        ]    open    -> original
```

- The blob and share routes accept `thumb=sm|md|lg|xl|xxl|waveform`
  (`BlobPreview`). The first five return a WebP, fitting the longest side in
  160, 640, 1280, 2560 or 4096 pixels. The card chooses the first size that
  covers its display pixels, including the screen scale. PNG and WebP cards
  start at `lg` to keep animations playing: the two smaller keys can already
  hold stills of animations. Keep GIF and AVIF cards on the original. Use
  the original image when its size is unknown or no preset covers it.
- `waveform` returns `AudioWaveform { seconds: f64, levels: Vec<u8> }`. The
  levels describe the energy of equal parts across the recording; the player
  keeps its smoothing and contrast. The player can seek before playback.
- `UserBlobs` owns every derived object, under the same user's `thumbnails/`
  prefix. One generation per blob and preset at a time, under the same decode
  permits. The same storage count, collection, share check and cache policy
  apply. Neither the recording nor its preview rides a conversation update.
- A still uses the existing image decoder, including BMP. The `avif` and
  `avis` brands identify AVIF, not MP4. FFmpeg reads AVIF and the first
  video frame, and decodes audio in a stream. Give it an open input, not a
  URL or a user-supplied path. Allow only the file descriptor protocol and
  the media containers, bound its work and stop the process on timeout.
  A first frame comes through a pipe in PAM (Portable Arbitrary Map), which
  gives both the original display dimensions and RGBA for the same resizer
  as any still. The poster carries the dimensions as `source-size` metadata
  and the `X-Jush-Source-Size` response header, such as `1920x1080`.
- A local file is seekable as it stands. Before staging a remote recording,
  check for the decoder. Read bounded ranges into an unnamed file: only the
  ends of a movie, every sample of an audio recording. Both can have the
  index at the end. Keep at least half the temporary volume free even at
  full concurrency. Storage has its own deadlines, separate from decoding;
  a timeout is an error, not a request to download the original.
- Setup tries to install the distribution's FFmpeg; the container includes
  it. An upgrade never changes system packages. The operator of an existing
  machine can install FFmpeg with the `fd` input protocol. Where a decoder
  is unavailable the route answers no content for a poster or waveform, not
  the original with a preview's address. The page can then use the browser's
  previous preview path. A network failure is not a request for a large file.
- Old pages, their original URLs and existing `sm` and `md` image keys keep
  working. Existing files need no migration. Neither a runner nor a model
  has to make a preview. A page without blob routes can use local media.

## Spike

- In Chromium, showing four clips without playing read about 7.3 MB of
  uncached response bodies. Four 640-pixel WebP first frames took 35 KB.
- With a throttled object store, a waveform over a pipe hit the decoder's
  deadline before the last byte arrived. A late-index M4A could not seek
  back to its samples. Staging before decoding solves both problems.
- With only `fd` allowed, FFmpeg read both orders of the MP4 index, WebM and
  AVIF. A 175-second stereo WAV decoded at 24 kHz took about 50 ms and 36 MiB
  of process memory on the development machine. The page needs just 80 levels.

## Prior art

- [Immich](https://github.com/immich-app/immich/blob/main/server/src/services/media.service.ts)
  makes thumbnail and preview images for videos with FFmpeg. Like
  [Zulip](https://github.com/zulip/zulip/blob/main/zerver/lib/thumbnail.py),
  keep a fixed set of sizes. Generate on demand rather than at upload.
- [BBC audiowaveform](https://github.com/bbc/audiowaveform/blob/master/src/WaveformGenerator.cpp)
  reduces samples to intervals, and [wavesurfer.js](https://github.com/katspaugh/wavesurfer.js/blob/main/src/wavesurfer.ts)
  takes peaks and a duration instead of fetching audio. Keep root mean square
  loudness rather than peaks to match the existing player.

## Alternatives

- `preload="metadata"` alone: what it reads depends on the browser and file.
- Generate on the device: old files, shares and uploads from a page would
  still need a second path. Bundling a full codec suite would also add it to
  every server release.

## Open questions

None.
