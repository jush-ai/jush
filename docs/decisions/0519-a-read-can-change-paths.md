---
status: accepted
---

# A read can change paths without repeating a write

Extends 0517 (A file follows its device wherever the page opens it) and
0518 (A device can serve a copy of an attachment).

## Problem

Alex starts a download while the laptop is connecting. Even after the
local connection opens, every byte takes the long way around. Starting
on the local connection has the opposite problem: losing it after the
first byte ends the download. Retrying everything is dangerous. If the
runner removes a file but the acknowledgment is lost, a second remove
can delete a replacement.

## Decision

Keep one response and one position, the first byte not yet handed to the
browser. Try the private cache first. Start on the selected path without
waiting for a peer. A read on the relay can move to a healthy peer and
a failed direct read can continue on the relay. Never change the URL the
user opened, their download name, a range's bounds, or the device.

```text
             same request, one consumer
  relay  0 -----> n                       m -----> end
                  |                       ^
  peer            n --------------------> m
                  verify before appending
```

The service worker owns the position and the choice of response. Only
its originating page can offer a direct path. The page checks the live
binding on each opening and closes a channel that loses it. New requests
on the relay still go through admission. A paused consumer does not ask
for more windows. A direct file channel uses the runner's existing byte
grants so that a paused movie cannot fill the page's inbox. Bound waits
for a port reply, a channel opening, data, queue space, and the answer
with no progress. Don't put a deadline on the transfer. Cancel abandoned
work. Don't retry the same failure at the same position without end.

- Probe the HTTP cache only where a miss stays off the network. WebKit
  can send the request even in cache-only mode. There, use the page's
  checked copies, then the peer, and leave HTTP caching to ordinary relay
  reads. Never count a speculative network response as a cache hit.
- An original attachment already has an immutable name, its SHA-256.
  A new window must be of that object, with the same total and exactly
  the requested range. Don't splice two encodings of a preview.
- A file's size and modification time make a weak ETag. Keep that ETag
  for revalidation, not as proof that two parts go together. The runner
  returns a stamp of the opened file (runner epoch, file identity and
  change metadata) on both paths. The relay also names the device and
  the size even when the body has no `Content-Length`. A different
  binding, stamp, version, size, or epoch rules out a continuation.
- The worker hashes the bytes it hands on in 1 MiB blocks, starting at
  the requested offset. Only a move needs a proof. A `ReadProof` names
  the stamp and the original interval. Its first check is the SHA-256 of
  the block digests of the delivered prefix, including a partial block.
  The runner verifies it in the same pass that identifies the interval
  and indexes its blocks. Later requests pin that SHA-256 of the entire
  interval. Check the actual bytes of each window against the index
  before releasing them. Reuse the attachment index and its memory limit;
  a miss requires another pass. No scan before an ordinary read, no
  extra copy on disk, no persisted transfer state. A range doesn't need
  the rest of the file. Stop a proof scan with `fs_cancelRead` if its
  caller leaves before the reply. Release a blocked file channel on the
  runner after a minute without progress, even if the page never closes it.
- Carry the proof on `read` and `fs_readFile`, on the latter through a
  private, uncached range request. Never accept a whole response for a
  continuation, an unconfirmed proof, a short or oversized window, or
  an unexpected encoding. An old endpoint or a file without a usable
  stamp can still serve an ordinary read, not splice one. Keep the wire
  version check. A worker without a controlling page uses the network.
  On both the initial request and any continuation, keep the range and
  refuse redirects. A new URL could name different bytes of the same size.
- A read may start over before it has given out bytes. A write may switch
  only before the message that can commit it, or after an explicit
  refusal to start. For create and delete that message is the header;
  for upload it is `{ end: true }`. Report a lost answer as a failure,
  not as permission to repeat the action.
- The browser itself can repeat a relay request. Before a device file
  write on the relay, get a single-use ticket from `POST /api/device-writes`.
  Send it in `X-Jush-Write`. The backend removes it from the caller's
  session in one step before admitting the operation. A missing, spent,
  expired, or unknown ticket never reaches a device. The ticket grants
  no access. Keep only outstanding tickets, in memory, within a budget
  per session. Drop them at session expiry or on restart. Spend at the
  headers, not the last byte. No deadline on an upload that keeps moving.
  This adds one round trip to a relay write, none to reads or direct
  writes. An old page must reload before it writes files on the relay.
- Count the bytes actually handed on by path, not the advertised size
  or the connection's badge. Group results by operation, outcome, and
  reason for using the relay. Include times to the first bytes and to
  completion. Log totals, not chunks, URLs, file names, or digests.

## Spike

A worker fetched a new address with `only-if-cached` and `same-origin`.
Chromium and Firefox failed the miss locally. WebKit sent a GET and
returned its answer as a hit in both a fresh and a persistent profile.
Its `Request.cache` still reported `only-if-cached`.

Cutting an eight-byte response after two bytes used to end the read with
no second request. Dropping the answer after each of three writes made
all three run again. A same-size edit with the modification time restored
kept the ETag. Hashing 96 MiB in the existing JavaScript implementation
cost 437 ms. Web Crypto over 1 MiB blocks took 41 ms and produced 3 KiB
of digests. A browser discarded a replacement `Range` on a `no-cors`
media fetch, even the original range when only the abort signal changed.
An explicit same-origin fetch kept it. A redirected eight-byte read
combined the first two bytes of the other object with six of the original.
Closing a reused HTTP/1.1 connection after the server read the request but
before it answered delivered each of DELETE, POST, and PUT twice, even
with just one call to Fetch.

## Prior art

[aria2](https://github.com/aria2/aria2/blob/master/src/HttpResponse.cc)
and [curl](https://github.com/curl/curl/blob/master/lib/http.c) check the
resumed range. [rclone](https://github.com/rclone/rclone/blob/master/fs/chunkedreader/sequential.go)
opens the next range as the reader advances. As in
[RFC 9110, section 15.3.7.3](https://www.rfc-editor.org/rfc/rfc9110#section-15.3.7.3),
combine parts only under a strong identity. Here one path is not HTTP,
so both return the same content proof. Like
[Go's HTTP transport](https://github.com/golang/go/blob/master/src/net/http/transport.go),
distinguish a request not sent from a lost answer. Use the operation's
commit point, not the HTTP method of a possible retry.
[Chromium](https://github.com/chromium/chromium/blob/main/net/http/http_network_transaction.cc)
can resend on a reused connection with no response. Like
[Keycloak](https://github.com/keycloak/keycloak/blob/main/model/infinispan/src/main/java/org/keycloak/models/sessions/infinispan/InfinispanSingleUseObjectProvider.java),
let one caller claim a single-use object. Here one backend owns all
outstanding tickets. Removing one under a lock decides the claim.

## Alternatives

Racing two whole downloads consumes both links. Waiting for a peer or
hashing a large file first delays even a read that never moves. Reopening
a path on the strength of a timestamp can join two different files.

## Open questions

None.
