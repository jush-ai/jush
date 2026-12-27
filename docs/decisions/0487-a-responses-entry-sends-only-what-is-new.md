---
status: proposed
---

# A Responses entry sends only what is new, through a device too

Supersedes: 0269 (A subscription connects through a device), the part that
sends Codex's turns through a device as server-sent events alone. Extends 0400
(Codex reuses its WebSocket and keeps its turn routing state).

## Problem

Alex's Jush server is in a data center, and Alex's ChatGPT subscription
connects through `build-01`. A session holds 25 screenshots. The model reads a
file of 2 KB, and the next request carries the whole conversation again: 1.2 MB
from the server to `build-01`, and the same 1.2 MB from `build-01` to the
vendor. A day of 70,000 such requests is 85 GB in and 85 GB out of a small
machine. Without the device, the same session keeps a WebSocket and sends the
2 KB.

An entry with an API key has it worse, with or without a device: Jush never
opens a WebSocket for it. Alex's gateway at `http://192.168.1.50:8080/v1`
stops reading a request after 60 seconds. A conversation with 18 MB of
pictures does not arrive in time over a slow link, each retry sends the 18 MB
again, and since nothing takes the pictures out, the conversation never
answers again.

## Decision

Every request over the Responses API goes over a WebSocket kept for the
session, which carries only what is new, whether it leaves from the server or
from a device.

```text
server                              device            vendor
+----------------------+   pipes    +--------+  TCP  +-----------+
| session              |            | runner |       |           |
|   kept WebSocket ----+--- TLS ----+--------+-------+-> socket  |
|   continuation       |   end to end, unread         |           |
+----------------------+                              +-----------+
  request 1: the whole context          18 MB
  request 2: previous_response_id + new  2 KB
```

- **Who.** Codex, and an `openai` entry whose API is Responses: OpenAI and a
  compatible endpoint. Not xAI, whose socket forgets what it answered (see
  Spike); 0488 (A picture is uploaded once, and named by its file ID after)
  serves it. Chat Completions has no such mode.
- **An endpoint that cannot do it** refuses the handshake, says nothing of a
  request for 60 seconds, refuses on the socket what it then takes over HTTP,
  or cuts two answers in a row off. The request then goes whole as server-sent
  events, and the entry's requests go that way for the next ten minutes, as
  Codex's do today after a failed handshake.
- **What the user sees** is nothing new: no setting, no message. A request
  after the first starts sooner.
- **When the whole context is sent again**: the first request of a session, and
  one after a lost socket, a change of account, or a change of the history, such
  as a compaction. A step of several calls at once no longer is such a case, as
  it is for Codex today: only the calls' results go.
- **A device that becomes restricted** loses the connections made through it.
- **The log says what a request weighed**: `provider_call.ended` has
  `body_bytes`, what left Jush for the vendor.

The design to build from:

- The kept socket, its pump, the continuation and its match against the
  replayed items move from `provider-codex` into
  `jush_provider_common::responses_socket`, which both providers use. What is
  Codex's alone stays there: its headers, `x-codex-turn-state` and its quota.
- `ProviderHttp::websocket(url, headers, conversation)` opens a WebSocket with
  the entry's own headers over a byte stream to the URL's host and port, from
  the server, by the proxy its environment names if any, or through the entry's
  device; TLS and the WebSocket end on the server, so the device sees
  ciphertext. `ProviderHttp::goes_through_device` goes, which only the refusal
  of a WebSocket asked.
- `jush-shared-tcp` makes the connections of the server and the runner alike,
  so that a peer that is gone is noticed within a minute.
- `DeviceRoute` gains `connect(owner, DeviceAddress)`. The runner
  protocol gains `connect { id, host, port, input, output }`, answered by
  `connected { id }` or `connect_failed { id, message }`. The runner resolves
  and dials the address with the timeout of `http_request`, and relays both
  pipes as a port forward's connection does (`crates/runner/src/forward.rs`).
  A restricted device refuses it as it refuses `http_request`.
- Nothing is stored, and no page changes. Runners follow the server's release.

## Spike

- **What requests weigh today**, on a running server: 86,651 Codex requests
  through a device took 107 GB in and 104 GB out of it, 1.23 MB each at a mean
  of 130,000 tokens.
- **The upload is what times out.** On a gateway with a 60-second limit, a
  conversation with 18.4 MB of pictures failed 19 of 19 requests, one with
  11.9 MB 24 of 39, and one without pictures 13 of 67. The runner handed each
  body on within a second.
- **xAI does not do what it documents.** With `store: false`, a second request
  on the same socket that names the first one's response fails with `Response
  with id=… not found`: for a text, for a picture and with encrypted reasoning
  asked for, at `api.x.ai` and at `api.grok.com`. With `store: true` it passes.
  The refusal carries no `type` and no code, so the socket's reader takes a
  message without a type as an error.
- **What a conversation sends**, at an endpoint built for the trial that keeps
  each socket's last response: a message with a picture and three commands
  weighed 755 KB, then 7.9, 6.8 and 6.8 KB, directly and through a paired
  device. After a lost socket the whole context goes again, and holds what the
  endpoint had put together from the increments, item for item.
- **At Codex itself**, directly and through a paired device alike: a message
  with a picture weighed 312 KB, and each step after it about 2 KB plus what the
  step added, a step of three calls at once included. The model still answered
  what the first picture showed. A lost socket, a change of model and a device
  whose runner started again each cost one whole request, 420 KB, and a
  compaction one of what it left; the next step sent an increment again. An
  answer whose socket is lost after its first words ends as a failure, as
  before.
- **Not tried**: an increment at OpenAI, whose key has no credit, and at a
  compatible gateway. One that cannot do it costs a failed attempt every ten
  minutes, and works as it does today.

## Prior art

- OpenAI's [WebSocket mode](https://developers.openai.com/api/docs/guides/websocket-mode)
  and [xAI's](https://docs.grok.com/developers/advanced-api-usage/websocket-mode)
  document `previous_response_id` with `store: false`: the state lives in the
  socket's memory, so nothing is kept at the vendor. xAI's does not work.
- Codex's own CLI keeps such a socket and falls back to server-sent events.

## Alternatives

- The runner opens the WebSocket itself and relays its messages: a second
  WebSocket client to keep in step with the first, and the device reads the
  conversation.
- Only the way from the server to the device sends increments, and the runner
  puts the request back together: right for every API, but the slow way in the
  problem above is the one after the device.
- `store: true` with `previous_response_id` over HTTP: the vendor keeps the
  conversation for weeks.

## Open questions

None.
