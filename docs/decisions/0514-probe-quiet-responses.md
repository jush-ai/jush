---
status: accepted
---

# A quiet model request checks its WebSocket before giving up

Extends 0487 (A Responses entry sends only what is new, through a device too).

## Problem

Alex asks for a report. A relay loses its connection to the model but keeps
accepting bytes from Jush. A new conversation answers. The old one waits
indefinitely: TCP still has a peer and the agent has no failure to retry.
A model thinking before its first word can look just as quiet.

## Decision

Check the connection, not the time the model takes. A request that can still
reach its WebSocket peer can keep thinking. A lost connection goes through
exactly the recovery a disconnect has today.

```text
request sent or input received
          | 60 s quiet        30 s quiet        30 s quiet
          +--------------> Ping ----------> Ping ----------> lost
          ^                 |                |
          +---- input or matching Pong ------+
```

- The Responses socket's pump owns the check, for a turn of any agent and
  for a compaction, directly or through a device. Only a request in flight
  probes. A socket between requests still answers the peer's pings.
- The two pings of a check carry the same fresh tag. Either reply counts,
  not a late pong from another check. Data and a peer ping also end the
  check. A probe neither becomes model output nor extends an entry's own
  deadline for its first event. In particular, an API gateway that accepts
  a WebSocket but never takes a request can still fall back to HTTP.
- `ProviderHttp::websocket` returns a `Socket` with the stream and a notice
  of progress in each direction, below framing. A large message that is
  still arriving is not silence. A ping cannot overtake a partly written
  frame. Fail the send instead if no byte leaves for the same two minutes,
  without a limit on the total upload time. A control write also has a
  deadline.
- A lost socket ends the pump with the ordinary transport failure. The
  existing request guard discards the socket and its continuation. A lost
  increment can go whole on another socket. A fresh socket with no first
  event can give way to server-sent events. Once an answer starts, only
  the agent can retry, and only what it can unwind. Never repeat delivered
  text or executed tools. Cancellation still wins.
- Record the check, its answer or the loss under the **current request's**
  log span, even on a reused socket. The provider and agent report the
  replacement, fallback or retry and the call's outcome. No content or
  ping payload goes in the log.
- No HTTP stream timeout, new setting, stored state, page change or runner
  protocol change. A gateway that answers WebSocket pings itself proves
  only the path to that gateway.

## Spike

A loopback relay closed its upstream connection after the first response
item and kept reading from the unmodified client. TCP stayed established.
The client sent no probe and still waited after 123 seconds. A concurrent
request on another socket finished in under a second.

With the check, the relay saw pings at 60 and 90 seconds and the client
closed the connection at 120 seconds. A turn, a subagent and a summary each
retried within another second. A command that had appended a line before
the loss left exactly one line. A reply that had already shown text stopped
without replaying it. On a controlled clock a peer that kept answering
pings could think for 21 minutes and finish on the same connection.

## Prior art

- [Python websockets](https://github.com/python-websockets/websockets/blob/15.0.1/src/websockets/asyncio/connection.py#L685-L770)
  matches ping payloads and fails a connection on a missing pong.
- [OkHttp](https://github.com/square/okhttp/blob/parent-4.12.0/okhttp/src/main/kotlin/okhttp3/internal/ws/RealWebSocket.kt#L514-L538)
  sends a periodic ping and fails the socket if the last one is unanswered.

Instead of a periodic job per open socket, Jush checks a quiet request twice
so that one late reply need not cost the model's work.

## Alternatives

- A deadline on the first word or the whole answer cuts off long reasoning.
- TCP keepalive misses a relay that still acknowledges bytes.
- Replaying the turn in the transport could repeat a tool's side effects.

## Open questions

None. A policy for a silent HTTP stream is a separate decision.
