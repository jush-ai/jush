---
status: accepted
---

# A page receives compressed updates without waiting for the next one

Supersedes: 0120 (A page reaches the backend over one socket), the encoding
of a text piece from the backend to a page that asks for compression.

## Problem

Alex reads an answer that arrives a word at a time. A six-byte word comes
with about 230 bytes that say where to put it and when it came. A 1,500-byte
answer in 250 parts took 83,586 bytes of WebSocket messages per page. A
background page keeps up too, so switching to it needs no read (0359).

## Decision

Keep every follow, message and dispatch time. Compress **after** selecting
one lane's next piece, **before** writing it. No timer, batching, extra
round trip or change to the credit, priority or 16 KiB turn of each lane.

The page asks for `pieces=deflate` on `/api/connect`. An old backend ignores
it. Without it the backend sends the old format. Only backend-to-page text
can change. The page never sends compressed data. Runner sockets, binary
data, control frames and live pictures keep their formats.

The two bits above `binary` and `more` in the data flags name a coding:

| Bits 3–2 | Body | What the lane remembers |
| --- | --- | --- |
| 00 | Original piece | No change |
| 01 | Independent DEFLATE | No change |
| 10 | DEFLATE starting a series | Replace with the decoded piece |
| 11 | DEFLATE with the remembered piece as its dictionary | Replace with the decoded piece |

Each compressed body is the original size as a big-endian `u16`, then one
complete raw DEFLATE stream. If the whole body wouldn't be smaller, or
encoding fails, send the original. Each writer thread reuses one encoder,
reset for each piece. It never keeps a compressor per lane. A lane keeps at
most one decoded piece, not a slice that retains a large message. Closing
or forgetting the lane drops it. Nothing survives reconnect or goes to disk.

The sender chooses from the typed message, not a search of its JSON:

- The agent's output, progress, usage and state updates can compress, even
  in a batch with the acknowledgement of a follow. Only a single text append
  without attached facts, or a running command's progress, can form a series.
  The key is the node and block position in consecutive transcript versions,
  or the node and command ID. Mixed batches never form a series.
- The synchronization channel can compress sidebar summaries, their order,
  devices and the model catalog. Only summaries of the same conversation
  without tab or window data can form a series.
- Everything else stays plain. In particular, drafts, share links, account
  and credential updates, signaling, debugging and plugin streams neither
  use nor populate a dictionary. Series never cross lanes. The writer starts
  a new one when the key differs. An independent update such as a token
  count doesn't displace the last word.

The page and the product-check log use one synchronous decoder. It bounds
output by the advertised size, allowing one extra byte to detect overflow,
and checks the size before assembly. A missing dictionary, a decoding error
or a wrong size breaks the connection like any other protocol error. A
piece for a closed lane is still discarded. Decode UTF-8 only after every
piece of the message is back in place.

## Spike

Replaying the same captured pieces independently with zlib took 61.5 KB
for the answer. Keeping a continuous stream per lane took 12.1 KB but
would put unrelated data into the same history. With one previous piece
per active series, the Rust encoder at level 2 took 16.7 KB for the answer,
19.7 KB for an 85.9 KB command run and 20.2 KB for 105.3 KB of updates with
multilingual output. Level 1 took 24.1 KB for the command run. Level 3 took
19.3 KB but more than doubled the median time for large pieces.

The development encoder's median was 42 microseconds below 300 bytes and
319 microseconds above 10 KB. Chromium restored all 370 compressed pieces
byte for byte. In repeated passes, those two groups averaged about 1 and
39 microseconds per piece in the median pass. The size figures count
WebSocket payloads, not TCP, TLS or WebSocket headers.

A reconnect bundled the acknowledgement of an open with 11.5 KB of missed
text updates or 13.2 KB of command output. Skipping the batch because of
that acknowledgement left it all uncompressed. Regenerating an answer put
its first append at the position of the old one. The intervening revisions
distinguish the two streams, even though the position is the same. On the
next run, both catch-up batches compressed independently and both answers
started with a fresh dictionary. A page that never disconnected received
the same transcript and the same final 4,096 characters of command output.

Two conversations streaming at once took 161.5 KB on a plain page and
33.9 KB on each of two pages with compression. All 404 appends matched,
including on a hidden page. Switching back needed no transcript read. In a
separate run, 131 appends and 919 binary picture pieces shared one socket.
Only the text compressed. A backend with command progress but without
compression sent only plain pieces to a page that requested compression.

A single 7 KB script ran on a device with four pages watching. Including
all the updates of the turn, the original format took 438 KB, command
progress alone took 94.5 KB, and adding compression took 21.3 KB on the
visible page and 21 KB on the hidden page. All 33 command views matched.

## Prior art

- [Chromium](https://github.com/chromium/chromium/blob/main/net/websockets/websocket_deflater.cc)
  and [ws](https://github.com/websockets/ws/blob/master/lib/permessage-deflate.js)
  flush raw DEFLATE at message boundaries and can reset history between
  messages. A WebSocket-wide history can't separate this page's lanes.
- [Discord.js](https://github.com/discordjs/discord.js/blob/main/packages/ws/src/ws/WebSocketShard.ts)
  decodes a negotiated stream above WebSocket framing. Here the existing
  piece boundary is the flush point. Neither a slow lane nor a dropped lane
  can hold up another lane's decoder.

## Alternatives

- Delay or merge small updates. This would change when the reader sees them.
- Keep a codec per conversation. A page can have 64 lanes. An encoder with
  a 32 KiB window and its lookup tables costs much more than one word's
  update, even when idle.
- Require a WebSocket subprotocol. An older backend wouldn't select it, so
  the browser would refuse the connection instead of taking plain pieces.

## Open questions

None.
