---
status: accepted
---

# A large original can use local TCP

Supersedes: 0526 (Two runners talk directly over QUIC), the assumption
that every byte between a page and a runner must use WebRTC. Extends 0518
(A device can serve a copy of an attachment) and 0519 (A read can change
paths without repeating a write).

## Problem

Alex zooms in on a panorama from a PC across the room. The preview is
sharp enough to fit the window, but reading the labels needs the original.
Even with a direct connection, sending the whole picture through WebRTC
can take several times as long as sending it over TCP on the same network.
A cache hit doesn't improve that first read.

## Decision

Keep the same picture, URL, download and choice of device. The page can
use the browser's own TCP stack for the **bytes** of a large original.
WebRTC still authenticates the device and carries each request and key.

```text
page                 authenticated WebRTC                 runner
  | -- blob: snapshot, copy, offset and length ------------> |
  | <--- checked length, single-use ticket, key and nonce -- |
  |                                                         |
  | -- local HTTP GET /<ticket> ---------------------------> |
  | <--- one encrypted window and its authentication tag --- |
  |                                                         |
  +-- authenticate, then deliver to the existing reader      |
```

### When the browser can ask

- Only the signed-in page can opt in. Try the cache first. Require an
  original image attachment larger than one transfer window (currently
  8 MiB), so a first grant can still help the same read. Require a
  current, full-access device already selected for direct reads. Never
  change the route to get TCP. Shares, previews, device files, Cloud,
  restricted devices, Relay Only and mapped or relayed connections keep
  their paths.
- In a secure top-level page, check `local-network` for this fetch, not
  loopback or the combined permission. If granted, use it. If denied or
  unsupported, use WebRTC. Refusal of a fetch doesn't tell us that WebRTC
  failed. Don't close a working peer or prevent its next connection on
  that evidence. Respect browser policy on both transports.
- If the browser would ask, allow one prompt on a deliberate zoom to
  original detail, Copy Image or Download of that picture. The action
  must name the same picture. The browser grants access to the site,
  not just that picture. Each read still needs its own authorization
  from the paired device. No prompt on page load, hover, fitting,
  restoring a view, a cache hit or a background retry. Never ask from
  the service worker. Don't repeat a dismissed prompt on this page.
- While the prompt is open, transfer the current window over WebRTC as
  usual. Its answer can also carry a ticket for an empty GET that checks
  local access, not a second copy of the window. If allowed, the next
  requested window can use TCP. Closing or ignoring the prompt never holds
  up a read.

### How a window travels

`runner-direct` owns the temporary listener on the files peer. The page
opts in with the data channel's `protocol`, leaving the `blob` header
unchanged. The ordinary answer still means binary WebRTC messages follow.
An older runner ignores the subprotocol. An older page never opts in.

```ts
type Protocol = '' | 'jush.blob.check.v1' | 'jush.blob.v1'
type Delivery =
  | { kind: 'check'; ticket: string }
  | { kind: 'sealed'; ticket: string; key: string; nonce: string }
type Answer = BlobOpened & { delivery?: Delivery & { binding: string } }
```

- Both ends must agree on the current ICE pair, the addresses WebRTC
  selected. Bind TCP on demand to that exact private IPv4 interface and
  UDP port number. The page gets the destination from its connection,
  never a URL or port from the reply. Require two UDP host candidates,
  not loopback, a public mapping or a relay. The runner excludes known
  tunnel interfaces. A private route, including one over a VPN, doesn't
  prove that two devices share a physical network. Never infer a route
  from a shared address prefix, probe other addresses or try to open a
  new path through NAT.
  Match the runner's address and port and the browser's UDP port against
  `binding`. The browser can hide its own IP behind mDNS: never resolve
  the name or reveal that IP to the page. The runner checks that both
  addresses are private and accepts only the source IP it actually sees.
  If either end can't establish the pair or the port is busy, keep WebRTC.
- Accept only the paired client's IP, the exact Host and the runner's
  configured HTTPS origin. Require a GET for a fresh random ticket. Remove
  it atomically on use. The listener can't name, open, list or write a
  file. A check returns no content. Otherwise the only possible payload
  is a window already checked by the usual attachment reader. No public
  listener, fixed port, certificate installation or firewall change.
- For each window, use a fresh AES-256-GCM key and random nonce through
  `aws-lc-rs`. Send those only on that window's encrypted channel. Use
  Web Crypto to authenticate the entire window before using any of it.
  Don't log or persist tickets, keys or local URLs. HTTP exposes traffic
  sizes, timing, the origin and a disposable ticket, not the file name,
  path, digest, user credentials, key or plaintext.
- Fetch with `targetAddressSpace: 'local'`, no credentials, referrer,
  redirects or caching. Require status 200, exactly the requested length
  plus the tag and no transformation. Bound the actual bytes read, not
  just the declared length. Reject a missing, longer or invalid answer.
- During a local read the page can ask the runner to prepare one more
  checked window of the same request. Don't fetch it until the worker
  pulls that exact range. A cache hit, cancellation, changed binding or
  failed window releases the outstanding work. The worker knows no local
  address, key or ticket. Older workers can still pull one window at a time.
  Prefer the prepared copy if it's still eligible. If its ticket expires
  before the pull, ask for a new one on demand. Closing the ticket channel
  after the GET starts doesn't cancel the body.
- Reuse the connection across pulls, not an unbounded queue. The checked
  plaintext keeps the reader's permit through encryption. Give ciphertext
  its own budget across all peers, one window per possible peer in total.
  Keep that permit through the last socket write. Never make a new read
  wait for a paused browser to pull. If the budget is full, use ordinary
  WebRTC for that pull without ruling out TCP on later reads. Bound accepted
  connections and header reads. Expire unused tickets and idle sockets.
  Cancel on loss of the binding, peer or selected pair. Close the listener
  when idle. Keep keys and transport details out of the service worker.
- On a failed local fetch, stall or authentication failure, discard that
  window. If still authorized, retry just that offset once on ordinary
  WebRTC. Skip TCP on that peer for the rest of this response, not for
  other pictures or later reads. A stalled WebRTC request affects both
  paths. Switch to the server and wait for a new choice, not the same
  unresponsive peer.
  Cancel means stop, not retry. The worker alone advances the offset and
  counts delivered bytes. No migration or new persistent setting.

## Spike

One Windows process sent a synthetic 42 MiB file to a Mac over Wi-Fi.
The Mac initiated each connection. Each read requested five 8 MiB windows
and a final 2 MiB. TCP served memory. Both browser paths read from disk
and checked 1 MiB blocks against a warm index. Each result passed a final
SHA-256 comparison. No preview, cache hit or compression counted.

In the last two interleaved runs, each file started with a fresh connection.
The table excludes initial peer or baseline socket setup. Local HTTP setup,
sealing and browser decryption are inside the timed window reads.

| Path | Files | Median | Range |
| --- | ---: | ---: | ---: |
| TCP | 12 | 2.99 s | 2.01–4.71 s |
| Encrypted local HTTP | 12 | 3.26 s | 2.39–4.65 s |
| WebRTC data channels | 4 | 10.23 s | 9.82–12.15 s |

Including setup, the medians were 3.01, 3.34 and 10.29 seconds. The
ratio of median transfer times before setup puts encrypted HTTP at 92%
of TCP throughput across both runs. In the four three-way comparisons
alone the medians were 2.18, 3.03 and 10.23 seconds: only 72% of TCP
throughput. The wireless link varied too much to claim line rate.

### Why WebRTC fell behind

In three 8 MiB transfers the Mac's system count of datagrams discarded
for full socket buffers rose by 19, 14 and 6. The sender retransmitted
19, 14 and 6 chunks. With a temporary browser requesting a 1 MiB receive
buffer, all four transfers had zero retransmissions. Throughput rose from
2.6–3.8 to 5.6–7.7 MB/s. This isn't a setting on the page.

The main cost was slowing down after a loss, not sending a few bytes twice.
Two 42 MiB reads entered fast recovery 20 and 17 times. On each entry
the sender roughly halves the amount it can have in flight. To isolate
this effect, a replay paired the SCTP sender with a simulated receiver,
a 14 MiB/s payload rate and a 20 ms round trip. Losing 90 of 41,664 chunks
in 3 groups took 5.66 seconds, in 18 groups 13.72 seconds. Increasing
the channel queue from 256 KiB to 1 MiB helped without losses (4.29 to
3.22 seconds), but not nearly enough with 18 groups (13.72 to 12.44).

### Why the prototype still took longer

Across the 12 encrypted reads, the median time outside HTTP was 301 ms.
The page finished each window before asking over WebRTC for the next
one. Each request put another round trip, disk verification and sealing
before the next GET. The receiver also had to decrypt the previous window.

To separate this cost from Wi-Fi variation, the browser and sender ran
on loopback, with the same simulated delay and payload rate for the TCP
baseline and the encrypted reads. Both requested six windows. The times
exclude peer setup. Each read passed a final check of all 42 MiB.

| Rate | Round trip | TCP | Sequential | Prepare one ahead |
| --- | ---: | ---: | ---: | ---: |
| 14 MiB/s | 0 ms | 3,011 ms | 3,088 ms | 3,017 ms |
| 14 MiB/s | 20 ms | 3,130 ms | 3,333 ms | 3,159 ms |
| 14 MiB/s | 30 ms | 3,191 ms | 3,456 ms | 3,230 ms |
| 28 MiB/s | 20 ms | 1,630 ms | 1,824 ms | 1,660 ms |

In these small sets (two or three reads per cell), each extra 10 ms of
round-trip time cost about 60 ms more than TCP. Preparing one window
while receiving the previous one hid most of this cost. It didn't
consistently improve total time on Wi-Fi. That comparison can't isolate
radio conditions, TCP behavior or browser overhead. Don't infer a fixed
percentage loss from either Wi-Fi run.

### Permission and fallback

A test browser treated a secure page as public. Chromium could connect
with WebRTC even when it refused local fetches. With permission the page
received all six windows. Without it, the same peer delivered the file.
A spent ticket returned 404. Interrupting the second window or changing
one byte before decryption left the first window intact. In both cases
WebRTC delivered just the remainder and the final digest matched.

### Product comparison

The measurements above are from a prototype. A separate test used a
paired runner, the built page and its controlling worker on one machine.
The browser treated the HTTPS site as public. Excluding loopback from
its test candidates left a private host pair. Chromium's network emulator
applied the same settings before each connection. The peer was ready
before timing. The device preferred direct reads. Each trial used a new
page, warmed the path with a different small file and read the same
43,452,019-byte synthetic PNG. The baseline was one HTTP GET from memory.
The two product paths read and verified the file on disk. Timing ended
when the browser had the entire response, before decoding or comparing
SHA-256. Every digest matched. No image cache or relay bytes counted.

Medians of seven interleaved trials per cell:

| Rate | Latency | One GET | Local TCP | WebRTC | TCP vs. one GET, by throughput |
| --- | ---: | ---: | ---: | ---: | ---: |
| 14 MiB/s | 20 ms | 3,108 ms | 3,383 ms | 8,586 ms | 92% |
| 110 MiB/s | 1 ms | 486 ms | 653 ms | 913 ms | 74% |

Starting with an empty block index took 3,423 and 683 ms on local TCP,
respectively. Each local read used one connection and six GETs, with 96
extra body bytes for the tags. The browser sent no cookies or referrer.
With throttling, developer tools sometimes reported an aborted request
*after* delivering the exact declared body. The next GET reused the same
connection. Unthrottled reads didn't show this event.

One instrumented `blob()` read at the higher rate took 661 ms: 10 ms to
start, 20 ms for response headers, 483 ms for bodies, 24 ms to decrypt,
9 ms to copy and hand off, 109 ms between handoffs and the next GET and
6 ms to finish. Switching the worker to a byte stream didn't consistently
close those gaps. Don't fetch unrequested windows to hide them. These
figures measure a controlled browser path, not physical link capacity.

In a visible browser, a real permission prompt could stay open through
completion. Granting access during the second window moved only the last
four to TCP. On Automatic, hover and fit made no local GET. Zoom, copy
and download got the original. A refused permission, a port conflict or
an old runner left WebRTC usable. A bad length, truncated or corrupted
second window, stall or permission change left the first 8 MiB intact.
Losing the peer, restricting the device or switching to Relay Only moved
just the remaining 35,063,411 bytes to the server. An idle port expired
without fetching the prepared window. Canceling or pulling a different
range didn't fetch it either.

With four paused consumers, a fifth read used to wait 20 seconds for a
read permit and fall back to the server. Releasing the permit after
sealing reduced that read to 61 ms over local TCP. Holding all eight
ciphertext permits moved a ninth read to WebRTC in 158 ms. A read after
release took 58 ms over local TCP.

Suppressing the second WebRTC request while leaving the peer connected
used to cost three 10-second waits: preparation, an ordinary channel and
an immediate offer of the same peer. With one wait the full read took
10.15 seconds instead of 30.08. The server sent only the remaining
35,063,411 bytes. In a separate run a new peer took over at byte
31,670,272, exactly where the relay stopped. Both final digests matched.

An older page offered the same stalled peer to a new worker. Treating
its first report as a baseline instead of a change cut the read from
20.06 seconds to 10.20. When the relay also failed, the worker reported
failure after 10 seconds instead of 20. A real reconnection still took
over at the relay's exact offset, byte 19,529,728.

After a BMP that couldn't use local TCP, the next PNG on the same peer
used TCP for all six windows. Restoring permission also restored TCP on
the next read. After a pause outlasted a ticket but not the worker's
pull deadline, three pulls still made only three GETs. All digests
matched. Removing the first of two identical copies cost one failed
open instead of three. The runner sealed each of the remaining copy's
three windows once, down from five operations in total.

## Prior art

[LocalSend](https://github.com/localsend/localsend/blob/main/packages/core/src/http/server/web.rs)
checks the accepted session and client address before serving a selected
file. Here the existing peer grants each window, never a file list.
[Firefox Send](https://github.com/mozilla/send/blob/master/app/fileReceiver.js)
separates the downloaded ciphertext from the key the receiver uses. Here
the key travels over WebRTC, not in a shared link. Follow the browser's
[local network permission](https://developer.chrome.com/blog/local-network-access)
and use the [data channel subprotocol](https://www.w3.org/TR/webrtc/#dom-rtcdatachannelinit-protocol)
for opt-in.

## Alternatives

- Carry WebRTC over TCP. It still took 5.8–7.6 seconds. Batching writes
  didn't remove the data channel's own packet processing.
- Use WebTransport. In the same direction QUIC still lost packets and
  fell short of TCP. It didn't remove the local permission decision.
- Listen permanently or serve unencrypted files. Neither is necessary.

## Open questions

None.
