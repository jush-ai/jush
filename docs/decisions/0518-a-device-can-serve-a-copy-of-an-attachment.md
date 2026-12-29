---
status: accepted
---

# A device can serve a copy of an attachment

Extends 0095 (A medium a tool showed the model is an attachment) and 0505
(A media preview does not fetch the recording).

## Problem

A reply shows a picture the agent just checked with `jush file view`.
The picture sits on the laptop next to Alex. The browser fetches it from
another continent. The conversation kept the picture's name but not where
it came from. Uploading that file by path later doesn't help: identical
bytes take the same attachment number, and the new path is lost.

## Decision

The same URL opens the same snapshot. Check the browser's private cache
first. On a miss, the requesting page can ask a device it still reaches for
a copy. A moved, changed or missing file, a slow or missing decoder, or no
eligible peer leaves the request with the server. A file card that opens
today's file still does so. Finding a copy doesn't give a card that action.

```text
browser -> private cache -> current device with a copy -> stored snapshot
                                 |                         |
                                 +-- same preview decoder -+
```

- `MediumFacts.path: Option<String>` names the file a tool actually read,
  never standard input. Carry it through `JobMedium` to the attachment
  write. The job's device, not the current primary, owns the path. Keep it
  out of model input, ended command records, and shares. A runner speaks
  the new wire version; an older command need not supply the path.
- A conversation keeps `blob_copies(blob, device, path)` apart from an
  attachment's immutable `source`. Remember a copy even if an upload gets
  an existing number. An existing source is evidence too. Don't guess a
  path from a name or search the device for past pictures. Send `copies`
  with the owner's attachment descriptions, including for media references
  in history and live results. A fork and a message carrying an attachment
  carry the paths too, but no new rights. Announce new copies of old numbers
  on the same lane as new attachments. The first descriptions and the
  offline copy carry `copiesThrough`. On reconnect the page names the last
  position it applied and gets the changes, not another transcript. An old
  page ignores the extra fields and need not send a position.
- Serve only the signed-in user's `/api/blobs/<sha256>`, never a share.
  A path isn't authority. Check the current account and conversation
  binding, including when a peer is already open. Don't ask Cloud or a
  device set to Relay Only. A restricted device can't vouch for a preview
  or a stream: accept only originals small enough for the browser to check
  whole against the known digest before releasing any bytes.
- A `blob` channel names an absolute path, a SHA-256, a size, and a range
  or a preview preset. A full-access runner can reuse block digests from
  the pass that named an upload. Keep only digests in a bounded process
  cache, keyed by content, not by path. On a miss, verify the whole file
  before using its block digests. Check each complete covering block in
  memory before releasing the requested part. A concurrent edit can't
  change bytes already checked. Never require a large file in memory.
- `shared-previews` owns the existing still, poster, and waveform decoders.
  Decode verified bytes on the device under the same resource limits.
  On the device a recording decoder gets a private, seekable input, not
  the mutable file or its name. Check space for the whole recording and
  fill every byte from verified blocks. Carry the permit through the last
  slice a channel holds. A preview sends no original to the page. Keep
  the server's presets, download behavior, range semantics and inert media
  headers. The server still owns stored blobs and derived objects.
- A page or worker that doesn't know this path, or a request without its
  originating page, can still use the original server route. A stalled
  page must not strand a fetch.

## Spike

On a warm 256 MiB file, computing SHA-256 for the whole file and for each
1 MiB block in one pass took 0.22 seconds and 8 KiB of block digests.
Changing one byte and restoring the timestamp kept the old size and time
but failed the block check. A seek need only recheck the blocks it reads.
The file framing limit is smaller than even some original pictures, so the
bytes and the block list don't belong in transcript messages.

A two-frame 4K movie had a first frame wider in bytes than the opening
8 MiB. Filling the gap with zeros yielded a successful decode with black
rows. Staging the checked bytes produced the same WebP as the complete
movie. On Windows writing two bytes 32 MiB apart allocated 32 MiB, not
two blocks. Check the temporary volume there as well as on Unix.

## Prior art

[Syncthing](https://github.com/syncthing/syncthing/blob/main/lib/model/folder_sendrecv.go)
checks each block it reuses against its expected digest. Here the snapshot
already has a whole-file digest. A trusted runner derives the block list
from that identity rather than exchanging a directory index.
[Workbox](https://github.com/GoogleChrome/workbox/blob/v7/packages/workbox-range-requests/src/createPartialResponse.ts)
answers a range from a cached object. Slice a small checked answer that
way, but read a large original by range. Use the browser's
[cache-only fetch](https://fetch.spec.whatwg.org/#concept-request-cache-mode)
to try its HTTP cache without starting a network transfer.

## Alternatives

A filename, a size and a timestamp can't prove the bytes. Replacing the
card's source changes what a click opens. Keeping every viewed file on the
device doubles storage. Downloading a movie to make its tile undoes 0505.

## Open questions

None.
