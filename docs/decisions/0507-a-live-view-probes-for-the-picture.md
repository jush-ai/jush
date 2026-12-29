---
status: accepted
---

# A live view probes for the picture, not for unused capacity

Supersedes: 0108 (A live view shows its source sharp), when to start a
periodic search and what replaces it.

## Problem

Alex watches a clock tick once a second. On a fast path the device can send
240 Mbps. Every five seconds it sends 450 KB of padding to find out if it
still can. The page acknowledges that padding and discards it. In the same
five seconds it receives about 25 KB of pictures.

## Decision

Keep the pictures, their refinement, the frame rate and resolution ladder,
the feedback and both transports. The device changes one decision in the
rate control of each viewer: whether a periodic probe searches for more
capacity or just checks for a drop.

- Keep the first pair of probes, the search that follows a successful
  probe, and the probe back after a large drop. A new stream after a long
  pause still starts over.
- A periodic probe still needs a picture, a sender that has had spare
  capacity for five seconds and no other probe in progress. Do not search
  higher within the probe's uncertainty of the codec's maximum. There is
  no higher rate the encoder can use.
- While the picture is below its full frame rate or resolution, keep trying
  to restore it. At full size and speed, search higher only when the recent
  pictures themselves cost at least one such burst.
- Otherwise check for a drop at the current estimate. Limit the burst to
  the cost of the first startup probe (28,125 bytes). A slow sender or a
  path that carries the check says nothing about the upper limit. A check
  can never raise the estimate or start a sequence of larger checks.
- A large drop relative to the actual send rate, at most the target, must
  repeat on a second check one result window later. Send the confirmation
  for the full 15 ms at twice the suspected rate, at most the estimate.
  A relay can batch two short bursts alike. One busy layout can also delay
  part of a check. Wait for feedback or its timeout before searching, and
  expire old measurements before taking in feedback.
- A quiet screen can defer a search until motion, even if motion uses up
  the spare capacity. A check at the ceiling passed up no search. A lower
  estimate cancels that opportunity. If a stall interrupted the search or
  made the estimate fall, only the delay controller's recovery signal can
  restore the opportunity, within the same five-second window as a probe
  back. A confirmed drop clears it. A rejected suspicion does not.
- `Rate::sent` gives `Probes::picture` the chunk's size and whether the
  picture is reduced. Count only picture bytes, never padding. Decay the
  count over the sender's half-second budget window, so a previous scroll
  does not keep buying probes for a clock. Compare it with the bytes of the
  proposed 15 ms burst. This takes a count and the last picture time per
  viewer, not a queue of chunks or a second bandwidth estimate.

Nothing changes on the wire, in storage, or for another viewer of the same
capture. An older device still probes as before. An older page needs no
change.

## Spike

A clock in a 2,454 × 1,654 live view took 127 KB of pictures and 2.25 MB
of padding in 25 seconds over a relay. A separate direct video channel took
130 KB and 2.25 MB in 26 seconds. A hidden view sent neither. On a simulated
fast path, even a 233 Mbps estimate led to probing at 240 Mbps every five
seconds. On a path that started slow, removing all periodic probes would
leave a quiet picture at reduced size after the path recovered.

**Why check at all?** In a simulation the path fell from 1 Gbps to 1 Mbps
while the view was quiet. Removing all periodic probes left a queue of up
to 12.2 seconds on the next scroll, against 3.6 seconds with the old search.
Growing the window with recently acknowledged pictures alone still let it
reopen too early. A check capped at 10 Mbps missed a drop to 12 Mbps on a
relay. At 60 Mbps it missed a simulated drop to 45 Mbps. With 128 KB frames
on that path the queue reached 266 ms. Checking at the estimate for at most
the smaller startup burst brought it down to 52 ms.

**Why wait for feedback?** A large picture could start a search before its
check came back. At a 100 Mbps estimate this sent another 375 KB and
discarded the check's result. A confirmation 1.5 seconds late could still
change a 5 Mbps estimate to 0.95 Mbps if no other feedback arrived first.
Expiring measurements first keeps the estimate at 5 Mbps either way.

**Why distinguish demand from a lower estimate?** When the path slowed
during motion, treating every check as an opportunity to search sent
450 KB into a growing queue. Deferring only a search a quiet picture could
have used kept the worst queue at 1.08 seconds, as before, instead of 2.28.

In a simulation a path recovered while the picture was quiet. A 200 ms
layout that coincided with a check or with the first scroll could leave
the estimate too low for the next 15 seconds. Keeping the deferred search
independent of the check and listening for recovery restored the rate
needed for 128 KB frames at 60 fps within 1.64 seconds across six starting
rates, three layout loads and 40 scroll timings. Without a stall it took
at most 60 ms.

Repeating the clock run took 243 KB of padding on the relay and 319 KB
on the direct channel, including confirmations. Pictures took 124 and
132 KB. On each path, the 95th percentile of the interval between frames
stayed at 49 ms. A further minute on the direct channel took 305 KB of
pictures and 611 KB of padding. The page can still receive chunks together
and prompt a second check.

With 60 ms of added delay the relay delivered 187 full-size frames in
seven seconds of scrolling at 12 Mbps and 199 in eight at 45 Mbps. After
a drop to 3.5 Mbps the picture shrank and, as before, returned to full size
once the path recovered and the scroll ended. Both a still picture after
its refinement and a hidden view stopped sending pictures and padding.

## Prior art

WebRTC's [probe controller](https://webrtc.googlesource.com/src/+/refs/heads/main/modules/congestion_controller/goog_cc/probe_controller.cc)
probes periodically in the application-limited region. It can skip probes
near the maximum and bound probing by the media allocation. Jush has one
screen, not a set of video tracks with negotiated allocations. Its ladder
says whether a picture still needs more capacity. Above that, use what the
pictures actually cost, not the codec level as a standing request.

## Alternatives

- **Wait longer between all probes.** This also delays recovery when text
  is small or a scroll is slow.
- **Count frames.** A small change can produce a second of refinement
  frames. Counting those frames makes a clock look like motion. Removing
  them instead would leave the text soft.
- **Change the encoder's ceiling.** A larger or busier screen can use the
  rate a quiet one leaves idle.

## Open questions

None.
