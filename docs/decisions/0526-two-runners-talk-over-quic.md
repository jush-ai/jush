---
status: accepted
---

# Two runners talk directly over QUIC

Supersedes: 0114 (A pipe between two devices moves to their direct channel),
the WebRTC data channels and the 256 KiB window between two runners; 0247
(Two devices talk directly only when it is no worse than the relay), the
probe channel.

## Problem

Alex has a PC at home and a build box on another continent, 270 ms away. An
agent copies 18 MB from one to the other. The two runners reach each other
directly, yet the copy goes through the backend's server, for two reasons:

- **The direct path is misjudged.** The measurement starts when the peer
  connects, but its probe channel opens about 0.8 s later. The probes sent
  before are never answered and count as lost: 9 of 20, on a path that loses
  nothing. The farther the other device, the more are missed.
- **The direct path is slow.** Judged correctly, it takes 46 to 60 s where
  the relay takes 17 s. The misjudgment hides this, so it can't be fixed
  alone.

Between two networks there may be no direct path to judge at all. A runner
hears of the STUN servers only with its list of port forwards, so one that has
no forward never learns its public address when it offers a peer.

SCTP, which carries WebRTC's data channels, is slow on a long path that loses
even one packet in a thousand:

- Each loss halves its window, which then grows by about 1.2 KB per round
  trip.
- A second loss in one window often waits for a timeout of 1 s or more.
- Its 1 MiB receive window fills while a lost packet is sent again, and the
  sender stops.
- The socket's default receive buffer, 64 KB on Windows and 208 KB on Linux,
  overflows when a window arrives at once, which causes losses of its own.

## Decision

Two runners find each other as today, with ICE and the backend's
introduction, and then talk over QUIC with BBR congestion control. A page and
a runner keep WebRTC, the only peer-to-peer transport a browser has.

The user sees nothing new: the same forwards and pipes, the same *Direct* and
*Relay*, the same reasons. A direct path that is judged good is now also fast.

```text
page   <-- ICE, DTLS, SCTP data channels -->  runner   (unchanged)
runner <-- ICE, QUIC streams ------------->   runner
```

### The connection

- The runner that dials is QUIC's client, the one that answers its server.
- `str0m::ice::IceAgent` runs alone, without DTLS or SCTP, on the pair's
  sockets. A datagram whose first byte is below 4 is STUN and goes to ICE; the
  rest goes to QUIC (RFC 9443).
- QUIC sees one constant address for the other runner. The socket sends to
  the pair of addresses ICE nominated, so a new nomination isn't a new QUIC
  path.
- The backend names the STUN servers to both runners as it introduces them, to
  the one that offered with the other's answer, and no longer with the forwards.
- A peer counts as connected once QUIC's handshake is complete. Everything
  can be sent from then on, which removes the misjudgment's cause.
- [`noq`](https://github.com/n0-computer/noq), iroh's QUIC, provides the
  transport, with its `Bbr3Config` and the workspace's `aws-lc-rs`.
- The pair's sockets ask for 7 MiB buffers. A system that grants less still
  works, since BBR paces what it sends.
- QUIC doesn't grease its fixed bit, which RFC 9443 needs to tell it from STUN.
- Datagrams stay at 1,200 bytes, as WebRTC's do. A proxy on the way can end the
  whole flow at a larger one.
- While a peer is connected, Windows is asked for timers of 1 ms. BBR spreads
  what it sends over time, and Windows otherwise wakes it every 15.6 ms.
- `noq-proto` is vendored with one fix to its BBR: a few seconds of small
  messages could leave a connection at a fraction of its speed.

### Trust

The backend's introduction stays the only check. Each runner makes a key for
each peer and sends its digest with its offer or answer. Both sides require
the other's key to match (TLS raw public keys, RFC 7250), as the DTLS
fingerprints do today.

```rust
// crates/runner-protocol/src/pairs.rs

/// What a runner offers another, or answers it with, through the backend.
pub struct PairEnd {
    pub ice_ufrag: String,
    pub ice_password: String,
    /// The SHA-256 digest of the key this runner proves in the handshake.
    pub key: String,
    pub candidates: Vec<String>,
}
```

`direct_dial`, its answer, and the offer and answer between two runners carry
a `PairEnd` in place of an SDP. The runner protocol's version goes up. The
backend refuses a runner of another version, so two connected runners always
speak the same transport, and there is no fallback to keep.

### What a stream carries

Each forwarded connection, pipe and verdict is one bidirectional stream. It
starts with its `PairHeader`, length-prefixed, and then holds plain bytes:

| Today, on a data channel | On a stream |
| --- | --- |
| `{ end: true }` | The stream's end |
| Closing the channel at once | Resetting the stream |
| Grants that limit a forward | QUIC's flow control |
| Grants that confirm a pipe's bytes | The total taken, on the way back |

A stream's window is 8 MiB, which carries 30 MB/s over 270 ms. A pipe's
source keeps at most that much unconfirmed, to send again on the relay if the
direct path fails, and sends at most 256 KiB before the sink took the first
byte. The connection has no window of its own, so a program that stops reading
holds up only its own stream.

A stream that a side drops before its end is reset, never ended, so the other
side can't take a part for the whole. A connection that finds no room for
another stream goes through the relay at once, as one past the 64 does.

### The measurement

It stays, with the same 20 probes and the same limits: the relay can still be
the better path, for example when a VPN carries UDP far around. The probes go
as QUIC datagrams, which are never sent again, so a loss still shows as one.

A pipe records how many bytes each path carried (`pipe.carried`), and a
closing peer its loss and round trip, so a slow direct path shows in the log.

## Spike

Every run sent 17.6 MB over a simulated 270 ms round trip.

**Transport alone**, seconds until everything arrived. SCTP ran in simulated
time with the runner's settings; QUIC ran as `noq`'s own tool:

| Loss | SCTP today | QUIC, CUBIC | QUIC, BBR |
| --- | --- | --- | --- |
| 0% | 7.3 | 3.6 | 3.1–3.2 |
| 0.1% | 23–67 | 3.7, 12.9 | 3.2–3.4 |
| 0.7% | 103–207 | Over 100 | 3.4–3.7 |
| 5% | Not run | Not run | 3.7–4.3 |
| 10% | Not run | Not run | 4.6–5.3 |
| 0.7%, 50 Mbit/s link | Not run | Over 100 | 5.4–5.6 |

QUIC alone isn't enough: with CUBIC, its default, it fails as SCTP does.

**The relay**, in the whole product, including about 9 s that every run
spends outside the transfer: 17 s without loss, 25 s with 0.05% on each of
its two hops, and 31 and 56 s with 0.35% on each.

**Fairness.** An ordinary TCP transfer shared a 50 Mbit/s link with a rival,
over a 50 ms round trip, and got 37 to 39 Mbit/s beside BBR, 17 to 36 beside
another TCP transfer, and 3 to 14 beside QUIC with CUBIC.

**Buffers.** Windows granted an ordinary program 7 MiB, and macOS allows up to
8 MiB. The Linux machines checked allow from 208 KB to 16 MiB.

**Real machines.** A small program with ICE alone and `noq` on the same sockets
connected Windows, macOS and Linux, on one network and across two, and refused
a wrong key. It showed four things the simulated network hid:

| What | Before | After |
| --- | --- | --- |
| Greased QUIC taken for STUN | 3% of datagrams lost | None |
| Datagrams above 1,420 bytes, through a proxy | Cut off after 2 s | Stays connected |
| Windows timers of 15.6 ms, over Wi-Fi | 3 MB/s | 13–20 MB/s |
| BBR after 5 s of small messages | 33 s for 18 MB | 0.85 s |

**The product**, built to this design:

- Over the simulated path it took 15 to 16 s in place of the relay's times
  above, with no loss and with 0.7%, including the same 9 s.
- Release runners on Windows, macOS and Linux connected in 1.3 s across two
  networks, and in 0.8 s on one. Between Windows and macOS over Wi-Fi, a
  forward carried about 20 MB/s each way.
- Cut midway, a pipe went on through the relay with every byte once.
- The Linux runner grew from 42.0 to 43.3 MB.

**Cost.** BBR overshoots once as it starts: about 8 MB more than the data on a
link that lets a burst through and then drops. Over 100 MB it sent 1.11 times
the data, where CUBIC sent 1.08. A peer that stays connected pays it once.

## Prior art

- [iroh](https://github.com/n0-computer/iroh) punches through NATs, falls
  back to relays, and runs QUIC on the path it found, behind a constant
  address, with raw public keys. This design does the same, but keeps
  str0m's ICE and the backend's relay, and chooses BBR where iroh keeps
  CUBIC.
- [Tailscale](https://github.com/tailscale/tailscale/blob/main/wgengine/magicsock/magicsock.go)
  asks for 7 MiB socket buffers, the most macOS grants by default.
- [Pion](https://github.com/pion/sctp) stays on SCTP and adds RACK, which
  finds a loss sooner. Its window still halves at each loss.

## Alternatives

- **Tune SCTP.** Larger windows and buffers and a window that never shrinks
  brought the product to 23 s at 0.7% loss, but such a window pushes other
  traffic aside. Doing it properly means porting RACK, BBR and pacing, over
  2,000 lines, into a vendored library and maintaining them.
- **Fix only the measurement.** Copies would move to a path that is slower
  than the relay.
- **Remove the direct path between runners.** The simplest, but two devices
  on one network would send everything through a server far away.
- **`quinn`.** It marks its BBR, an older version, as experimental. `noq`
  started as its fork and has BBR version 3.

## Open questions

None.
